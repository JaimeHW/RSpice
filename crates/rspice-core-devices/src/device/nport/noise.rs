//! An N-port's noise, as the correlation of sources on its branch rows.
//!
//! In the scattering form the noisy network is `b = S·a + c`, and on branch
//! row `k` the noise wave `c_k` appears as a voltage source `e_k = 2√R_k·c_k`
//! (one-sided, V²/Hz). Two models give `⟨c·cᴴ⟩`:
//!
//! - **Thermal** (Bosma's theorem): a passive network at temperature `T`
//!   radiates `k·T·(I - S·Sᴴ)`, the N-port form of `4kT·Re Y`. Where the
//!   data are a little over 1 the negative part is dropped.
//! - **Noise parameters** (Hillbrand and Russer 1976): a two-port's `Fmin`,
//!   `Γopt` and `Rn` give the correlation of an input noise voltage and
//!   current at `T0 = 290 K`, which the network's own `S` carries to its
//!   ports' noise waves.

use num_complex::Complex64;
use rspice_core_base::numerics::compensated_add;
use rspice_core_base::numerics::vector_fitting::clip_singular_values;

use super::{reference_mean, voltage_wave};

/// Boltzmann's constant, J/K.
pub(super) const BOLTZMANN: f64 = 1.380_649e-23;
/// The noise parameters' reference temperature, K.
const T0: f64 = 290.0;

/// A two-port's noise parameters at one frequency.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TwoPortNoise {
    pub frequency_hz: f64,
    /// The minimum noise factor, linear.
    pub fmin: f64,
    /// The source reflection that gives it, referred to `reference_ohms`.
    pub gamma_opt: Complex64,
    /// The equivalent noise resistance, ohms.
    pub rn_ohms: f64,
    pub reference_ohms: f64,
}

/// The branch-row noise correlation (V²/Hz, by rows) of a passive network
/// with scattering matrix `s` at `temperature_k`.
pub fn thermal(s: &[Complex64], reference_ohms: &[f64], temperature_k: f64) -> Vec<Complex64> {
    thermal_sample(s, reference_ohms, temperature_k, false, |_| false)
}

/// Recover the residual I - S·Sᴴ when a small loss or nearly orthogonal
/// rows require retaining the rounding errors of the products too.
fn wave_residual(
    left: &[Complex64],
    right: &[Complex64],
    diagonal: bool,
    unit: impl Fn(usize) -> bool,
) -> Complex64 {
    fn add_product(sum: &mut f64, correction: &mut f64, a: f64, b: f64) {
        if a != 0.0 && b != 0.0 {
            let product = a * b;
            compensated_add(sum, correction, product);
            *correction += a.mul_add(b, -product);
        }
    }
    let mut sum = if diagonal {
        Complex64::ONE
    } else {
        Complex64::ZERO
    };
    let mut correction = Complex64::ZERO;
    for (k, (&x, &y)) in left.iter().zip(right).enumerate() {
        if x == Complex64::ZERO || y == Complex64::ZERO {
            continue;
        }
        if diagonal && unit(k) {
            // An exact polar unit wave contributes one, even when its
            // rounded Cartesian components imply a small resistance.
            compensated_add(&mut sum.re, &mut correction.re, -1.0);
            continue;
        }
        add_product(&mut sum.re, &mut correction.re, -x.re, y.re);
        add_product(&mut sum.re, &mut correction.re, -x.im, y.im);
        if !diagonal {
            add_product(&mut sum.im, &mut correction.im, x.re, y.im);
            add_product(&mut sum.im, &mut correction.im, -x.im, y.re);
        }
    }
    sum + correction
}

pub(super) fn thermal_sample(
    s: &[Complex64],
    reference_ohms: &[f64],
    temperature_k: f64,
    enforced: bool,
    unit: impl Fn(usize) -> bool,
) -> Vec<Complex64> {
    let n = reference_ohms.len();
    let clipped;
    let passive = if enforced {
        s
    } else {
        clipped = clip_singular_values(s, n, 1.0);
        &clipped
    };
    let kt = BOLTZMANN * temperature_k.max(0.0);
    let mut out = vec![Complex64::new(0.0, 0.0); n * n];
    let threshold = 4.0 * n as f64 * f64::EPSILON.sqrt();
    for i in 0..n {
        let start = i * n;
        let left = &passive[start..start + n];
        for j in i..n {
            let right = &passive[j * n..(j + 1) * n];
            let mut product = Complex64::ZERO;
            let mut overlap = false;
            for (&x, &y) in left.iter().zip(right) {
                if x != Complex64::ZERO && y != Complex64::ZERO {
                    product += x * y.conj();
                    overlap = true;
                }
            }
            if !overlap && i != j {
                continue;
            }
            let identity = if i == j { 1.0 } else { 0.0 };
            let mut residual = Complex64::new(identity, 0.0) - product;
            if residual.re.abs() < threshold && residual.im.abs() < threshold {
                residual = wave_residual(left, right, i == j, |k| {
                    unit(start + k) && s[start + k] == passive[start + k]
                });
            }
            let waves = residual * kt;
            let value = waves * 4.0 * reference_mean(reference_ohms[i], reference_ohms[j]);
            out[i * n + j] = value;
            if i != j {
                out[j * n + i] = value.conj();
            }
        }
    }
    out
}

/// Hermitian input noise covariance divided by 4 k T0, with the same
/// physical voltage/current coordinates for every Touchstone reference.
/// Store only the independent entries. A convex combination is again PSD.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InputCovariance {
    frequency_hz: f64,
    vv: f64,
    vi: Complex64,
    ii: f64,
}

impl TryFrom<TwoPortNoise> for InputCovariance {
    type Error = &'static str;

    fn try_from(p: TwoPortNoise) -> Result<Self, Self::Error> {
        if !p.frequency_hz.is_finite()
            || p.frequency_hz < 0.0
            || !p.fmin.is_finite()
            || p.fmin < 1.0
            || !p.rn_ohms.is_finite()
            || p.rn_ohms < 0.0
            || !p.reference_ohms.is_finite()
            || p.reference_ohms <= 0.0
            || !p.gamma_opt.norm().is_finite()
            || p.gamma_opt.norm() > 1.0 + 1e-12
        {
            return Err("invalid two-port noise parameters");
        }
        let y = (1.0 - p.gamma_opt) / (1.0 + p.gamma_opt) / p.reference_ohms;
        let vv = p.rn_ohms;
        let vi = (p.fmin - 1.0) * 0.5 - y.conj() * vv;
        let ii = vv * y.norm_sqr();
        // Cauchy-Schwarz in physical units, before the network transform
        // can hide an indefinite direction (e.g. at a transmission zero).
        let bound = vv.sqrt() * ii.sqrt();
        if !vi.norm().is_finite()
            || !ii.is_finite()
            || vi.norm() > bound * (1.0 + 64.0 * f64::EPSILON)
        {
            return Err("two-port input noise covariance is not finite and positive semidefinite");
        }
        Ok(Self {
            frequency_hz: p.frequency_hz,
            vv,
            vi,
            ii,
        })
    }
}

impl InputCovariance {
    /// Interpolate the physical covariance, holding the nearest end outside.
    pub(super) fn at(table: &[Self], frequency_hz: f64) -> Option<Self> {
        let hi = table.partition_point(|p| p.frequency_hz <= frequency_hz);
        if hi == 0 {
            return table.first().copied();
        }
        let a = table[hi - 1];
        if hi == table.len() || frequency_hz == a.frequency_hz {
            return Some(a);
        }
        let b = table[hi];
        let t = (frequency_hz - a.frequency_hz) / (b.frequency_hz - a.frequency_hz);
        Some(Self {
            frequency_hz,
            vv: (1.0 - t) * a.vv + t * b.vv,
            vi: (1.0 - t) * a.vi + t * b.vi,
            ii: (1.0 - t) * a.ii + t * b.ii,
        })
    }

    /// Apply the *evaluated* network once. The branch mapping is the
    /// noise-wave transform with each row scaled by 2 sqrt(R_k).
    pub(super) fn branch_rows(self, s: &[Complex64], reference_ohms: &[f64]) -> Vec<Complex64> {
        let r1 = reference_ohms[0];
        let input = [1.0 - s[0], -(1.0 + s[0]) * r1];
        let output = [
            voltage_wave(-s[2], reference_ohms[1], r1),
            -s[2] * reference_mean(reference_ohms[1], r1),
        ];
        let covariance = |a: [Complex64; 2], b: [Complex64; 2]| {
            ((a[0] * self.vv + a[1] * self.vi.conj()) * b[0].conj()
                + (a[0] * self.vi + a[1] * self.ii) * b[1].conj())
                * (4.0 * BOLTZMANN * T0)
        };
        let cross = covariance(input, output);
        vec![
            covariance(input, input),
            cross,
            cross.conj(),
            covariance(output, output),
        ]
    }
}

/// Pivoted Cholesky, retaining the complete residual A - Σ l lᴴ. A small
/// largest diagonal is only a stopping criterion. A negative diagonal or
/// nonzero off-diagonal left behind can still disprove semidefiniteness.
pub(super) fn factors(
    mut covariance: Vec<Complex64>,
    n: usize,
    roundoff: f64,
) -> Result<Vec<Vec<Complex64>>, &'static str> {
    const INVALID: &str = "invalid N-port noise covariance (expected a finite Hermitian positive semidefinite matrix)";
    if n == 0
        || covariance.len() != n.saturating_mul(n)
        || !roundoff.is_finite()
        || covariance
            .iter()
            .any(|x| !x.re.is_finite() || !x.im.is_finite())
    {
        return Err(INVALID);
    }
    let largest = (0..n).map(|i| covariance[i * n + i].re).fold(0.0, f64::max);
    let relative = 64.0 * n as f64 * f64::EPSILON;
    let tolerance = relative * largest;
    let mut factors: Vec<Vec<Complex64>> = Vec::with_capacity(n);
    for _ in 0..n {
        let diagonal = |i: usize| covariance[i * n + i].re;
        let by_power = |&i: &usize, &j: &usize| diagonal(i).total_cmp(&diagonal(j));
        let mut pivot = (0..n).max_by(by_power).ok_or(INVALID)?;
        if diagonal(pivot) <= 0.0 {
            break;
        }
        if diagonal(pivot) <= tolerance {
            // A quiet, independent port can sit below the roundoff of a
            // louder one. Compare each remaining variance to the power
            // already represented on its own row before dropping it.
            let unresolved = |&i: &usize| {
                diagonal(i) > 0.0
                    && diagonal(i) > relative * factors.iter().map(|l| l[i].norm_sqr()).sum::<f64>()
            };
            let Some(quiet) = (0..n).filter(unresolved).max_by(by_power) else {
                break;
            };
            pivot = quiet;
        }
        let root = diagonal(pivot).sqrt();
        let column: Vec<Complex64> = (0..n).map(|i| covariance[i * n + pivot] / root).collect();
        for i in 0..n {
            for j in 0..n {
                covariance[i * n + j] -= column[i] * column[j].conj();
            }
        }
        factors.push(column);
    }
    // The full residual also checks Hermitian symmetry and reconstruction
    // after early termination, without a second cubic matrix product.
    let bound = tolerance.max(roundoff);
    if covariance
        .iter()
        .any(|x| !x.re.is_finite() || !x.im.is_finite() || x.norm() > bound)
    {
        return Err(INVALID);
    }
    Ok(factors)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parameter(gamma_opt: Complex64, reference_ohms: f64) -> TwoPortNoise {
        TwoPortNoise {
            frequency_hz: 1e9,
            fmin: 1.08,
            gamma_opt,
            rn_ohms: 5.0,
            reference_ohms,
        }
    }

    #[test]
    fn physical_interpolation_preserves_resistance_and_reconstructs_unequal_ports() {
        let a = parameter(Complex64::new(-0.3, 0.4), 25.);
        let b = TwoPortNoise {
            frequency_hz: 2e9,
            ..parameter(Complex64::new(0.25, -0.15), 75.)
        };
        let table = [a, b].map(|p| InputCovariance::try_from(p).unwrap());
        let mid = InputCovariance::at(&table, 1.5e9).unwrap();
        assert_eq!(mid.vv, 5.);
        assert_eq!(mid.vi, (table[0].vi + table[1].vi) * 0.5);
        assert_eq!(mid.ii, (table[0].ii + table[1].ii) * 0.5);
        assert_eq!(InputCovariance::at(&table, 0.).unwrap(), table[0]);
        assert_eq!(InputCovariance::at(&table, 1e10).unwrap(), table[1]);
        let s = [
            Complex64::new(0.2, -0.5),
            Complex64::ZERO,
            Complex64::new(-0.4, 0.6),
            Complex64::ZERO,
        ];
        let r = [30., 90.];
        let matrix = mid.branch_rows(&s, &r);
        let l = factors(matrix.clone(), 2, 0.).unwrap();
        assert_eq!(l.len(), 2);
        // Invert the branch mapping on each independent noise source.
        // The recovered input voltage noise must equal 4 k T0 Rn.
        let rn = l
            .iter()
            .map(|col| {
                let v = (col[0] - (1.0 + s[0]) * (r[0] / r[1]).sqrt() * col[1] / s[2]) * 0.5;
                v.norm_sqr()
            })
            .sum::<f64>()
            / (4.0 * BOLTZMANN * T0);
        assert!((rn - 5.0).abs() < 1e-12, "recovered Rn = {rn}");
        for i in 0..2 {
            for j in 0..2 {
                let rebuilt: Complex64 = l.iter().map(|col| col[i] * col[j].conj()).sum();
                assert!((rebuilt - matrix[i * 2 + j]).norm() < 1e-32);
            }
        }
    }

    #[test]
    fn reject_indefinite_endpoints_independently_of_the_network() {
        let mut p = parameter(Complex64::ZERO, 50.0);
        p.fmin = 1.4;
        assert!(InputCovariance::try_from(p).is_ok(), "rank-one covariance");
        p.fmin += 1e-6;
        assert!(InputCovariance::try_from(p).is_err());
        p.fmin = 1.0;
        p.gamma_opt = Complex64::new(-1.0, 0.0);
        assert!(InputCovariance::try_from(p).is_err());
        p.gamma_opt = Complex64::ZERO;
        p.rn_ohms = f64::NAN;
        assert!(InputCovariance::try_from(p).is_err());
    }

    #[test]
    fn covariance_residual_is_checked_even_on_early_termination() {
        let matrix = |d, b, c| [1.0, b, c, d].map(Complex64::from).to_vec();
        assert_eq!(
            factors(matrix(1.0 + f64::EPSILON, 1., 1.), 2, 0.)
                .unwrap()
                .len(),
            1
        );
        assert!(factors(matrix(-1e-4, 0., 0.), 2, 0.).is_err());
        assert!(factors(matrix(1., 0.3, 0.4), 2, 0.).is_err());
        assert!(factors(matrix(0., f64::NAN, 0.), 2, 0.).is_err());
        let mut residual = vec![Complex64::ZERO; 9];
        residual[0] = Complex64::ONE;
        residual[5] = Complex64::new(0., -0.1);
        residual[7] = residual[5].conj();
        assert!(factors(residual, 3, 0.).is_err());
    }

    #[test]
    fn an_independent_quiet_noise_row_survives_a_larger_roundoff_residual() {
        let mut matrix = vec![Complex64::ZERO; 9];
        let small = 1e-16;
        matrix[0] = (1. + f64::EPSILON).into();
        matrix[1] = Complex64::ONE;
        matrix[3] = Complex64::ONE;
        matrix[4] = Complex64::ONE;
        matrix[2] = Complex64::new(0., small);
        matrix[5] = matrix[2];
        matrix[6] = matrix[2].conj();
        matrix[7] = matrix[5].conj();
        for (multiplicity, rank) in [(1., 1), (2., 2)] {
            matrix[8] = (multiplicity * small * small).into();
            let columns = factors(matrix.clone(), 3, 0.).unwrap();
            assert_eq!(columns.len(), rank);
            let power: f64 = columns.iter().map(|l| l[2].norm_sqr()).sum();
            assert!((power / matrix[8].re - 1.).abs() < 1e-14);
        }
    }

    #[test]
    fn almost_orthogonal_rows_retain_cross_power_and_phase() {
        let a = 0.384_615_384_615_384_5;
        let b = 0.923_076_923_076_923;
        for d in [-a, -0.384_615_384_615_384_25] {
            for phase in [Complex64::ONE, -Complex64::ONE, Complex64::I, -Complex64::I] {
                let s = [a.into(), b.into(), phase * b, phase * d];
                let matrix = thermal(&s, &[25.0, 100.0], 300.0);
                let expected = -phase.conj() * (b * (a + d) * 4.0 * BOLTZMANN * 300.0 * 50.0);
                assert!((matrix[1] - expected).norm() <= 1e-14 * expected.norm());
                assert_eq!(matrix[2], matrix[1].conj());
            }
        }
    }

    #[test]
    fn an_almost_unit_complex_reflection_keeps_its_cartesian_loss() {
        let gamma = Complex64::new(1.0 - 2.0_f64.powi(-53), 7.0 * 2.0_f64.powi(-29));
        let loss = 15.0 * 2.0_f64.powi(-58) - 2.0_f64.powi(-106);
        let expected = 4.0 * BOLTZMANN * 300.0 * 50.0 * loss;
        let covariance = thermal(&[gamma], &[50.0], 300.0);
        assert!((covariance[0].re / expected - 1.0).abs() < 1e-14);
    }

    #[test]
    fn a_matched_load_is_a_resistor() {
        // S = 0 at 50 Ω: e = Johnson noise of 50 Ω, 4kTR.
        let k = thermal(&[Complex64::new(0.0, 0.0)], &[50.0], 300.0);
        assert!((k[0].re - 4.0 * BOLTZMANN * 300.0 * 50.0).abs() < 1e-30);
        // A lossless reflection makes no noise.
        let k = thermal(&[Complex64::new(0.0, 1.0)], &[50.0], 300.0);
        assert!(k[0].norm() < 1e-35);
    }
}
