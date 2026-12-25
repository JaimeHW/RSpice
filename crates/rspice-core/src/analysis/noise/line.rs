//! One-sided thermal noise of a passive reciprocal uniform line.
//!
//! For port currents entering the line, the Norton covariance is
//! 4 k T Herm(Y). Transform both currents to the two *actual* MNA
//! branch rows before applying their adjoints. This respects current probes
//! and avoids a singular nodal Y at through connections and resonances.

use crate::device::TransmissionLine;
use crate::{Complex64, Value};

/// Two branch-current equations driven by two independent noise factors.
#[derive(Clone, Copy, Debug)]
pub struct LineNoise {
    pub(crate) rows: [usize; 2],
    law: Law,
}

#[derive(Clone, Copy, Debug)]
enum Law {
    /// Unscaled RG ABCD rows, or a pair of independent wave sources.
    Constant([[Value; 2]; 2]),
    /// Exact RLGC wave equations with a separate, nonsingular DC basis.
    Distributed {
        totals: (Value, Value, Value, Value),
        dc: [[Value; 2]; 2],
    },
}

impl LineNoise {
    /// Zero-based rows. The delay-only periodic wave rows use voltage
    /// units, whereas the AC wave rows use current units.
    pub(crate) fn new(line: &TransmissionLine, rows: [usize; 2], periodic: bool) -> Option<Self> {
        if line.is_zero_length_pass_through() {
            return None;
        }
        let law = if let Some(rg) = line.ltra_rg_two_port() {
            // For Y = [A,-1;-1,A]/B and A²-BC=1, the scaled ABCD rows
            // have diagonal covariance [C/A, B/A]. The native RG rows
            // are [B*row1+row2, A*row1], hence their correlated factors.
            let a = rg.cosh_theta();
            let b = rg.transfer_impedance();
            let ic = (rg.transfer_admittance() / a).sqrt();
            Law::Constant([[(b / a).sqrt(), 0.0], [b * ic, a * ic]])
        } else if let Some(totals) = line
            .txl_line_totals()
            .or_else(|| line.ltra_ac_total_rlc().map(|(l, c, r)| (r, l, 0.0, c)))
        {
            if totals.0 == 0.0 && totals.2 == 0.0 {
                return None;
            }
            let dc = line.dc_two_port();
            // The periodic LTRA DC rows enforce current continuity and
            // the total series resistance (G = 0).
            let dc = if periodic {
                [[0.0; 2], [0.0, totals.0.sqrt()]]
            } else {
                [
                    [dc.scaled_transfer_admittance().sqrt(), 0.0],
                    [0.0, dc.scaled_transfer_impedance().sqrt()],
                ]
            };
            Law::Distributed { totals, dc }
        } else {
            let a = line.attenuation();
            if a == 1.0 {
                return None;
            }
            let z = line.impedance();
            let amplitude = ((1.0 - a) * (1.0 + a) * if periodic { z } else { z.recip() }).sqrt();
            Law::Constant([[amplitude, 0.0], [0.0, amplitude]])
        };
        Some(Self { rows, law })
    }

    /// Each inner pair is one independent train's real weights on the
    /// two branch rows. The branch covariance is real and even, so negative
    /// frequencies give the conjugate factors without any extra phase.
    pub(crate) fn factors(
        self,
        hz: Value,
        temperature: Value,
    ) -> Result<[[Value; 2]; 2], &'static str> {
        let mut factors = match self.law {
            Law::Constant(factors) => factors,
            Law::Distributed { totals, dc } => {
                if hz == 0.0 {
                    dc
                } else {
                    wave_factors(hz.abs() * std::f64::consts::TAU, totals)
                }
            }
        };
        let scale = (4.0 * super::PhysicalConstants::CODATA_2018.boltzmann * temperature).sqrt();
        for weight in factors.iter_mut().flatten() {
            *weight *= scale;
            if !weight.is_finite() {
                return Err("non-finite or non-passive transmission-line thermal covariance");
            }
        }
        Ok(factors)
    }
}

fn wave_factors(omega: Value, (r, l, g, c): (Value, Value, Value, Value)) -> [[Value; 2]; 2] {
    let z = Complex64::new(r, omega * l);
    let y = Complex64::new(g, omega * c);
    let y0 = (y / z).sqrt();
    let gamma = (z * y).sqrt();
    let (x, phase) = (gamma.re, gamma.im);
    // Branch current coefficients are -[1,q;q,1], q = exp(-gamma).
    // In the unit common/differential basis, the Norton eigenvalues
    // Re[Y0 (1∓q)/(1±q)] are multiplied by |1±q|². Expand the product
    // instead of dividing by a vanishing wave denominator.
    let (common, differential) = if x < 0.1 && phase < 0.1 {
        // Avoid cancelling leading terms for short RC/LC lines. Use
        // Re(Y0 gamma)=G, Re(Y0 conj(gamma))=R |Y0|².
        let remainder = |v: Value, sign: Value| {
            let v2 = sign * v * v;
            v * v2 * (1.0 / 6.0 + v2 * (1.0 / 120.0 + v2 * (1.0 / 5040.0 + v2 / 362880.0)))
        };
        let a = y0.re * remainder(x, 1.0);
        let b = y0.im * remainder(phase, -1.0);
        let scale = 2.0 * (-x).exp();
        (scale * (g + a - b), scale * (r * y0.norm_sqr() + a + b))
    } else {
        let a = -(-2.0 * x).exp_m1() * y0.re;
        let b = -2.0 * (-x).exp() * phase.sin() * y0.im;
        (a + b, a - b)
    };
    let common = (0.5 * common).sqrt();
    let differential = (0.5 * differential).sqrt();
    [[common, common], [differential, -differential]]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distributed_wave_factors_reconstruct_norton_covariance() {
        for totals in [
            (50.0, 0.0, 0.0, 1e-9),
            (5.0, 1e-6, 0.0, 1e-9),
            (1.0, 1e-6, 0.02, 1e-9),
        ] {
            let (r, l, g, c) = totals;
            for omega in [1e4, 1e7, 1e8, 1e9] {
                let z = Complex64::new(r, omega * l);
                let y = Complex64::new(g, omega * c);
                let gamma = (z * y).sqrt();
                let y0 = (y / z).sqrt();
                let q = (-gamma).exp();
                let diagonal = (y0 / gamma.tanh()).re;
                let cross = (-y0 / gamma.sinh()).re;
                let mut actual = [0.0; 2];
                for [u, v] in wave_factors(omega, totals) {
                    let a = (u - q * v) / (1.0 - q * q);
                    let b = (v - q * u) / (1.0 - q * q);
                    actual[0] += a.norm_sqr();
                    actual[1] += (a * b.conj()).re;
                }
                assert!((actual[0] - diagonal).abs() < 1e-10 * diagonal);
                assert!((actual[1] - cross).abs() < 1e-10 * diagonal);
            }
        }
    }

    #[test]
    fn low_frequency_rc_keeps_the_small_common_mode() {
        let factors = wave_factors(1e-12, (1.0, 0.0, 0.0, 1.0));
        // Ycommon ~ jωC/2 + R(ωC)^2/24, |1+q|² ~ 4.
        assert!((factors[0][0].powi(2) / (1e-24 / 12.0) - 1.0).abs() < 1e-5);
    }
}
