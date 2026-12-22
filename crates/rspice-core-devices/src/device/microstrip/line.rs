//! A single strip.

use super::{C0, Dispersion, MU0, Medium, StaticFormulas, Substrate, Wave, Z0, cubic, quadr, sqr};
use std::f64::consts::{E, FRAC_1_PI, FRAC_2_PI, FRAC_PI_2, LN_2, PI};

/// One strip on a substrate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Microstrip {
    substrate: Substrate,
    width: f64,
    dispersion: Dispersion,
    low: Medium,
    /// The width of a strip without thickness that is the same line.
    effective_width: f64,
}

impl Microstrip {
    pub fn new(
        substrate: Substrate,
        width: f64,
        formulas: StaticFormulas,
        dispersion: Dispersion,
    ) -> Self {
        let (low, effective_width) = low_frequency(&substrate, width, formulas);
        Self {
            substrate,
            width,
            dispersion,
            low,
            effective_width,
        }
    }

    /// The characteristic impedance at low frequency, in ohms.
    pub fn low_impedance(&self) -> f64 {
        self.low.impedance
    }

    /// The frequency its formulas reach.
    pub fn highest_frequency_hz(&self) -> f64 {
        self.substrate.highest_frequency_hz()
    }

    pub fn wave(&self, frequency: f64) -> Wave {
        let substrate = &self.substrate;
        let low = self.low;
        let attenuation = attenuation(
            substrate,
            self.width,
            [low.impedance; 2],
            low.permittivity,
            frequency,
        );
        disperse(substrate, self.width, low, frequency, self.dispersion)
            .wave(attenuation, frequency)
    }

    pub(super) fn substrate(&self) -> &Substrate {
        &self.substrate
    }

    pub(super) fn width(&self) -> f64 {
        self.width
    }

    /// The line at `frequency` that a strip as wide as the effective width
    /// makes, which the open-end formulas read.
    pub(super) fn at_effective_width(&self, frequency: f64) -> Medium {
        disperse(
            &self.substrate,
            self.effective_width,
            self.low,
            frequency,
            self.dispersion,
        )
    }
}

/// Hammerstad and Jensen's exponents for a strip `u` heights wide.
pub(super) fn hammerstad_ab(u: f64, er: f64) -> (f64, f64) {
    let a = 1.0
        + ((quadr(u) + sqr(u / 52.0)) / (quadr(u) + 0.432)).ln() / 49.0
        + (1.0 + cubic(u / 18.1)).ln() / 18.7;
    let b = 0.564 * ((er - 0.9) / (er + 3.0)).powf(0.053);
    (a, b)
}

pub(super) fn hammerstad_er(u: f64, er: f64, a: f64, b: f64) -> f64 {
    (er + 1.0) / 2.0 + (er - 1.0) / 2.0 * (1.0 + 10.0 / u).powf(-a * b)
}

/// The impedance of the strip in air.
pub(super) fn hammerstad_zl(u: f64) -> f64 {
    let fu = 6.0 + (2.0 * PI - 6.0) * (-(30.666 / u).powf(0.7528)).exp();
    Z0 / (2.0 * PI) * (fu / u + (1.0 + sqr(2.0 / u)).sqrt()).ln()
}

pub(super) fn getsinger(h: f64, er: f64, low: Medium, frequency: f64) -> Medium {
    let g = 0.6 + 0.009 * low.impedance;
    let f = frequency * 2.0 * MU0 * h / low.impedance;
    let permittivity = er - (er - low.permittivity) / (1.0 + g * sqr(f));
    let d = (er - permittivity) * (permittivity - low.permittivity)
        / permittivity
        / (er - low.permittivity);
    Medium {
        impedance: low.impedance * (permittivity / low.permittivity).sqrt() / (1.0 + d),
        permittivity,
    }
}

/// Kirschning and Jansen's effective permittivity for a strip `u` heights
/// wide, at `fnorm` GHz·mm.
pub(super) fn kirschning_er(u: f64, fnorm: f64, er: f64, er_eff: f64) -> f64 {
    let p1 = 0.27488 + (0.6315 + 0.525 / (1.0 + 0.0157 * fnorm).powf(20.0)) * u
        - 0.065683 * (-8.7513 * u).exp();
    let p2 = 0.33622 * (1.0 - (-0.03442 * er).exp());
    let p3 = 0.0363 * (-4.6 * u).exp() * (1.0 - (-(fnorm / 38.7).powf(4.97)).exp());
    let p4 = 1.0 + 2.751 * (1.0 - (-(er / 15.916).powf(8.0)).exp());
    let p = p1 * p2 * ((0.1844 + p3 * p4) * fnorm).powf(1.5763);
    er - (er - er_eff) / (1.0 + p)
}

/// Kirschning and Jansen's impedance for the same strip, and the exponent it
/// is made with.
pub(super) fn kirschning_zl(
    u: f64,
    fnorm: f64,
    er: f64,
    low: Medium,
    permittivity: f64,
) -> (f64, f64) {
    let er_eff = low.permittivity;
    let r1 = 0.03891 * er.powf(1.4);
    let r2 = 0.267 * u.powf(7.0);
    let r3 = 4.766 * (-3.228 * u.powf(0.641)).exp();
    let r4 = 0.016 + (0.0514 * er).powf(4.524);
    let r5 = (fnorm / 28.843).powf(12.0);
    let r6 = 22.20 * u.powf(1.92);
    let r7 = 1.206 - 0.3144 * (-r1).exp() * (1.0 - (-r2).exp());
    let r8 = 1.0
        + 1.275 * (1.0 - (-0.004625 * r3 * er.powf(1.674) * (fnorm / 18.365).powf(2.745)).exp());
    let er_minus_one6 = (er - 1.0).powf(6.0);
    let r9 = 5.086 * r4 * r5 / (0.3838 + 0.386 * r4) * (-r6).exp() / (1.0 + 1.2992 * r5)
        * er_minus_one6
        / (1.0 + 10.0 * er_minus_one6);
    let r10 = 0.00044 * er.powf(2.136) + 0.0184;
    let r11 = (fnorm / 19.47).powf(6.0) / (1.0 + 0.0962 * (fnorm / 19.47).powf(6.0));
    let r12 = 1.0 / (1.0 + 0.00245 * sqr(u));
    let r13 = 0.9408 * permittivity.powf(r8) - 0.9603;
    let r14 = (0.9408 - r9) * er_eff.powf(r8) - 0.9603;
    let r15 = 0.707 * r10 * (fnorm / 12.3).powf(1.097);
    let r16 = 1.0 + 0.0503 * sqr(er) * r11 * (1.0 - (-(u / 15.0).powf(6.0)).exp());
    let r17 = r7 * (1.0 - 1.1241 * r12 / r16 * (-0.026 * fnorm.powf(1.15656) - r15).exp());
    (r17, low.impedance * (r13 / r14).powf(r17))
}

/// A strip `w` wide at low frequency, and its effective width.
fn low_frequency(substrate: &Substrate, w: f64, formulas: StaticFormulas) -> (Medium, f64) {
    let (h, t, er) = (
        substrate.height,
        substrate.metal_thickness,
        substrate.permittivity,
    );
    match formulas {
        StaticFormulas::Wheeler => wheeler(w, h, t, er),
        StaticFormulas::Schneider => schneider(w, h, t, er),
        StaticFormulas::HammerstadJensen | StaticFormulas::KirschningJansen => {
            hammerstad(w, h, t, er)
        }
    }
}

fn hammerstad(w: f64, h: f64, t: f64, er: f64) -> (Medium, f64) {
    let u = w / h;
    let t_norm = t / h;
    let du1 = if t_norm != 0.0 {
        let coth = 1.0 / (6.517 * u).sqrt().tanh();
        t_norm / PI * (1.0 + 4.0 * E / t_norm / sqr(coth)).ln()
    } else {
        0.0
    };
    let sech = 1.0 / (er - 1.0).sqrt().cosh();
    let u1 = u + du1;
    let ur = u + du1 * (1.0 + sech) / 2.0;

    let zr = hammerstad_zl(ur);
    let z1 = hammerstad_zl(u1);
    let (a, b) = hammerstad_ab(ur, er);
    let e = hammerstad_er(ur, er, a, b);
    let medium = Medium {
        impedance: zr / e.sqrt(),
        permittivity: e * sqr(z1 / zr),
    };
    (medium, ur * h)
}

fn wheeler(w: f64, h: f64, t: f64, er: f64) -> (Medium, f64) {
    let d_w1 = if t != 0.0 {
        t / PI * (4.0 * E / (sqr(t / h) + sqr(FRAC_1_PI / (w / t + 1.10))).sqrt()).ln()
    } else {
        0.0
    };
    let wr = w + (1.0 + 1.0 / er) / 2.0 * d_w1;
    let narrow = (er - 1.0) / (er + 1.0) / 2.0 * (FRAC_PI_2.ln() + (2.0 * FRAC_2_PI).ln() / er);

    let impedance = if w / h < 3.3 {
        let c = (4.0 * h / wr + (sqr(4.0 * h / wr) + 2.0).sqrt()).ln();
        (c - narrow) * Z0 / PI / (2.0 * (er + 1.0)).sqrt()
    } else {
        let c = 1.0 + FRAC_PI_2.ln() + (wr / h / 2.0 + 0.94).ln();
        let d = FRAC_1_PI / 2.0 * (1.0 + (sqr(PI) / 16.0).ln()) * (er - 1.0) / sqr(er);
        let x = 2.0 * LN_2 / PI + wr / h / 2.0 + (er + 1.0) / 2.0 / PI / er * c + d;
        Z0 / 2.0 / x / er.sqrt()
    };
    let permittivity = if w / h < 1.3 {
        let a = (8.0 * h / wr).ln() + sqr(wr / h) / 32.0;
        (er + 1.0) / 2.0 * sqr(a / (a - narrow))
    } else {
        let a = (er - 1.0) / 2.0 / PI / er * ((2.1349 * wr / h + 4.0137).ln() - 0.5169 / er);
        let b = wr / h / 2.0 + FRAC_1_PI * (8.5397 * wr / h + 16.0547).ln();
        er * sqr((b - a) / b)
    };
    let medium = Medium {
        impedance,
        permittivity,
    };
    (medium, wr)
}

fn schneider(w: f64, h: f64, t: f64, er: f64) -> (Medium, f64) {
    let mut d_w = 0.0;
    if t != 0.0 && t < w / 2.0 {
        let arg = if w / h < FRAC_1_PI / 2.0 {
            2.0 * PI * w / t
        } else {
            h / t
        };
        d_w = t / PI * (1.0 + (2.0 * arg).ln());
        if t / d_w >= 0.75 {
            d_w = 0.0;
        }
    }
    let effective = w + d_w;
    let u = effective / h;
    let permittivity = (er + 1.0) / 2.0 + (er - 1.0) / 2.0 / (1.0 + 10.0 / u).sqrt();
    let z = if u < 1.0 {
        FRAC_1_PI / 2.0 * (8.0 / u + u / 4.0).ln()
    } else {
        1.0 / (u + 2.42 - 0.44 / u + (1.0 - 1.0 / u).powf(6.0))
    };
    let medium = Medium {
        impedance: Z0 * z / permittivity.sqrt(),
        permittivity,
    };
    (medium, effective)
}

/// The line of low-frequency values `low` at `frequency`, `w` wide.
fn disperse(
    substrate: &Substrate,
    w: f64,
    low: Medium,
    frequency: f64,
    dispersion: Dispersion,
) -> Medium {
    let (h, er) = (substrate.height, substrate.permittivity);
    let (zl_eff, er_eff) = (low.impedance, low.permittivity);
    let medium = match dispersion {
        Dispersion::Getsinger => getsinger(h, er, low, frequency),
        Dispersion::Schneider => {
            let k = (er_eff / er).sqrt();
            let f = sqr(4.0 * h * frequency / C0 * (er - 1.0).sqrt());
            let permittivity = er_eff * sqr((1.0 + f) / (1.0 + k * f));
            Medium {
                impedance: zl_eff * (er_eff / permittivity).sqrt(),
                permittivity,
            }
        }
        Dispersion::Yamashita => {
            let k = (er / er_eff).sqrt();
            let f = 4.0 * h * frequency / C0
                * (er - 1.0).sqrt()
                * (0.5 + sqr(1.0 + 2.0 * (1.0 + w / h).log10()));
            Medium {
                impedance: zl_eff,
                permittivity: er_eff
                    * sqr((1.0 + k * f.powf(1.5) / 4.0) / (1.0 + f.powf(1.5) / 4.0)),
            }
        }
        Dispersion::Kobayashi => {
            let fk = C0 * (er * ((er_eff - 1.0) / (er - er_eff)).sqrt()).atan()
                / (2.0 * PI * h * (er - er_eff).sqrt());
            let fh = fk / (0.75 + (0.75 - 0.332 / er.powf(1.73)) * w / h);
            let no =
                1.0 + 1.0 / (1.0 + (w / h).sqrt()) + 0.32 * cubic(1.0 / (1.0 + (w / h).sqrt()));
            let nc = if w / h < 0.7 {
                1.0 + 1.4 / (1.0 + w / h) * (0.15 - 0.235 * (-0.45 * frequency / fh).exp())
            } else {
                1.0
            };
            let n = (no * nc).min(2.32);
            Medium {
                impedance: zl_eff,
                permittivity: er - (er - er_eff) / (1.0 + (frequency / fh).powf(n)),
            }
        }
        Dispersion::Pramanick => {
            let f = 2.0 * MU0 * h * frequency * (er_eff / er).sqrt() / zl_eff;
            let permittivity = er - (er - er_eff) / (1.0 + sqr(f));
            let w_eff = Z0 * h / zl_eff / er_eff.sqrt();
            let we = w + (w_eff - w) / (1.0 + sqr(f));
            Medium {
                impedance: Z0 * h / we / permittivity.sqrt(),
                permittivity,
            }
        }
        Dispersion::HammerstadJensen => {
            let g = sqr(PI) / 12.0 * (er - 1.0) / er_eff * (2.0 * PI * zl_eff / Z0).sqrt();
            let f = 2.0 * MU0 * h * frequency / zl_eff;
            let permittivity = er - (er - er_eff) / (1.0 + g * sqr(f));
            Medium {
                impedance: zl_eff * (er_eff / permittivity).sqrt() * (permittivity - 1.0)
                    / (er_eff - 1.0),
                permittivity,
            }
        }
        Dispersion::KirschningJansen => {
            let u = w / h;
            let fnorm = frequency * h / 1.0e6;
            let permittivity = kirschning_er(u, fnorm, er, er_eff);
            Medium {
                impedance: kirschning_zl(u, fnorm, er, low, permittivity).1,
                permittivity,
            }
        }
    };
    medium.or(low)
}

/// Hammerstad and Jensen's attenuation, in nepers per metre, of a wave of
/// impedance `impedances[0]` on a strip `w` wide; the second impedance is the
/// other mode's of a pair.
pub(super) fn attenuation(
    substrate: &Substrate,
    w: f64,
    impedances: [f64; 2],
    er_eff: f64,
    frequency: f64,
) -> f64 {
    let er = substrate.permittivity;
    let mut conductor = 0.0;
    if substrate.metal_thickness != 0.0 {
        let rho = substrate.resistivity;
        let skin_resistance = (PI * frequency * MU0 * rho).sqrt();
        let mean = (impedances[0] + impedances[1]) / 2.0;
        let current_distribution = (-1.2 * (mean / Z0).powf(0.7)).exp();
        let roughness = if skin_resistance != 0.0 && rho != 0.0 {
            let skin_depth = rho / skin_resistance;
            1.0 + FRAC_2_PI * (1.4 * sqr(substrate.roughness / skin_depth)).atan()
        } else {
            1.0
        };
        conductor = skin_resistance / (impedances[0] * w) * current_distribution * roughness;
    }
    let mut dielectric = 0.0;
    if frequency != 0.0 && er > 1.0 {
        let wavelength = C0 / frequency;
        dielectric = PI * er / (er - 1.0) * (er_eff - 1.0) / er_eff.sqrt() * substrate.loss_tangent
            / wavelength;
    }
    conductor + dielectric
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Impedance, attenuation and phase per metre by scikit-rf 2.3.0, whose
    /// `MLine` was written apart from the program these formulas came from:
    /// in its `qucs` mode, with 120π ohms for free space and with 0.267 in
    /// Jansen and Kirschning's impedance, as published, for its 0.2671.
    /// Substrate 1 mm thick, loss tangent 0.01, 17 nΩm, roughness 0.5 µm.
    #[test]
    fn a_strip_agrees_with_an_independent_program() {
        use Dispersion::{HammerstadJensen as H, KirschningJansen as K, Kobayashi, Yamashita};
        use StaticFormulas::{HammerstadJensen, Schneider, Wheeler};
        let expected = [
            (
                HammerstadJensen,
                K,
                9.8,
                0.0006,
                3.5e-05,
                1.2e+10,
                [63.6182483869, 3.74402926833, 656.751395524],
            ),
            (
                HammerstadJensen,
                K,
                2.2,
                0.003,
                3.5e-05,
                5.0e+09,
                [50.4494874719, 0.723809073143, 143.955574854],
            ),
            (
                HammerstadJensen,
                Kobayashi,
                9.8,
                0.0006,
                3.5e-05,
                1.2e+10,
                [60.555865197, 3.74402926833, 657.371316839],
            ),
            (
                HammerstadJensen,
                Yamashita,
                4.5,
                0.0019,
                3.5e-05,
                8.0e+09,
                [49.1033023372, 1.64232070382, 315.142919998],
            ),
            (
                HammerstadJensen,
                H,
                4.5,
                0.0019,
                3.5e-05,
                8.0e+09,
                [50.8481833864, 1.64232070382, 313.283551177],
            ),
            (
                HammerstadJensen,
                Dispersion::Schneider,
                4.5,
                0.0019,
                3.5e-05,
                8.0e+09,
                [48.8474300276, 1.64232070382, 308.955882371],
            ),
            (
                Schneider,
                K,
                4.5,
                0.0001,
                1.8e-05,
                2.0e+09,
                [143.931414795, 0.787093298231, 72.0377914018],
            ),
            (
                Schneider,
                K,
                9.8,
                0.002,
                3.5e-05,
                2.0e+09,
                [32.7573610712, 0.696950329811, 113.418289172],
            ),
            (
                Wheeler,
                K,
                9.8,
                0.0003,
                0.0,
                3.0e+09,
                [79.8228450529, 0.72284443072, 156.187652785],
            ),
            (
                Wheeler,
                K,
                4.5,
                0.001,
                0.0,
                3.0e+09,
                [70.4842350808, 0.500375080332, 113.326384246],
            ),
            (
                Wheeler,
                K,
                4.5,
                0.002,
                0.0,
                3.0e+09,
                [48.1875999804, 0.541258372821, 118.359474863],
            ),
            (
                Wheeler,
                K,
                2.2,
                0.005,
                0.0,
                3.0e+09,
                [35.4743896349, 0.395282744616, 88.2528744725],
            ),
        ];
        for (formulas, dispersion, permittivity, width, metal_thickness, frequency, wave) in
            expected
        {
            let substrate = Substrate {
                permittivity,
                height: 1e-3,
                loss_tangent: 0.01,
                metal_thickness,
                resistivity: 1.7e-8,
                roughness: 0.5e-6,
            };
            let got = Microstrip::new(substrate, width, formulas, dispersion).wave(frequency);
            for (got, wanted) in [got.impedance, got.attenuation, got.phase]
                .into_iter()
                .zip(wave)
            {
                assert!(
                    // The table has twelve digits.
                    (got / wanted - 1.0).abs() < 1e-11,
                    "{formulas:?} {dispersion:?} {permittivity} {width}: {got} is not {wanted}"
                );
            }
        }
    }
}
