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
use rspice_core_base::numerics::vector_fitting::clip_singular_values;

/// Boltzmann's constant, J/K.
const BOLTZMANN: f64 = 1.380_649e-23;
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
    let n = reference_ohms.len();
    let passive = clip_singular_values(s, n, 1.0);
    thermal_passive(&passive, reference_ohms, temperature_k)
}

/// Use exactly the signal matrix when the N-port has already enforced passivity.
pub(super) fn thermal_passive(
    passive: &[Complex64],
    reference_ohms: &[f64],
    temperature_k: f64,
) -> Vec<Complex64> {
    let n = reference_ohms.len();
    let kt = BOLTZMANN * temperature_k.max(0.0);
    let mut out = vec![Complex64::new(0.0, 0.0); n * n];
    for i in 0..n {
        for j in 0..n {
            let product: Complex64 = (0..n)
                .map(|k| passive[i * n + k] * passive[j * n + k].conj())
                .sum();
            let identity = if i == j { 1.0 } else { 0.0 };
            let waves = (Complex64::new(identity, 0.0) - product) * kt;
            out[i * n + j] = waves * 4.0 * (reference_ohms[i] * reference_ohms[j]).sqrt();
        }
    }
    out
}

/// The branch-row noise correlation (V²/Hz, by rows) of a two-port with
/// scattering matrix `s` and noise parameters `noise`, both at one frequency.
pub fn from_parameters(
    s: &[Complex64],
    reference_ohms: &[f64],
    noise: &TwoPortNoise,
) -> Vec<Complex64> {
    let zero = Complex64::new(0.0, 0.0);
    let one = Complex64::new(1.0, 0.0);
    let four_kt0 = 4.0 * BOLTZMANN * T0;
    let y_opt = (one - noise.gamma_opt) / (one + noise.gamma_opt) / noise.reference_ohms;
    let rn = noise.rn_ohms;
    let cross = Complex64::new((noise.fmin - 1.0) / 2.0, 0.0) - y_opt.conj() * rn;
    // ⟨[v; i]·[v; i]ᴴ⟩ of the input noise voltage and current.
    let chain = [
        [Complex64::new(rn, 0.0) * four_kt0, cross * four_kt0],
        [
            cross.conj() * four_kt0,
            Complex64::new(rn * y_opt.norm_sqr(), 0.0) * four_kt0,
        ],
    ];
    // The input sources seen as port noise waves: with the noiseless network
    // behind them, c = M·[v; i].
    let r1 = reference_ohms[0];
    let scale = 1.0 / (2.0 * r1.sqrt());
    let (s11, s21) = (s[0], s[2]);
    let m = [
        [(one - s11) * scale, -(one + s11) * r1 * scale],
        [-s21 * scale, -s21 * r1 * scale],
    ];
    let mut waves = [[zero; 2]; 2];
    for (i, row) in waves.iter_mut().enumerate() {
        for (j, value) in row.iter_mut().enumerate() {
            *value = (0..2)
                .flat_map(|a| (0..2).map(move |b| (a, b)))
                .map(|(a, b)| m[i][a] * chain[a][b] * m[j][b].conj())
                .sum();
        }
    }
    let mut out = vec![zero; 4];
    for i in 0..2 {
        for j in 0..2 {
            out[i * 2 + j] = waves[i][j] * 4.0 * (reference_ohms[i] * reference_ohms[j]).sqrt();
        }
    }
    out
}

/// The parameters at `frequency_hz` from a table ascending in frequency:
/// interpolated linearly inside it, its nearest end outside.
pub fn parameters_at(table: &[TwoPortNoise], frequency_hz: f64) -> Option<TwoPortNoise> {
    let first = table.first()?;
    let last = table.last()?;
    if frequency_hz <= first.frequency_hz {
        return Some(*first);
    }
    if frequency_hz >= last.frequency_hz {
        return Some(*last);
    }
    let at = table
        .partition_point(|p| p.frequency_hz <= frequency_hz)
        .max(1)
        - 1;
    let (a, b) = (&table[at], &table[at + 1]);
    let t = (frequency_hz - a.frequency_hz) / (b.frequency_hz - a.frequency_hz);
    let lerp = |x: f64, y: f64| x + t * (y - x);
    Some(TwoPortNoise {
        frequency_hz,
        fmin: lerp(a.fmin, b.fmin),
        gamma_opt: a.gamma_opt + (b.gamma_opt - a.gamma_opt) * t,
        rn_ohms: lerp(a.rn_ohms, b.rn_ohms),
        reference_ohms: a.reference_ohms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
