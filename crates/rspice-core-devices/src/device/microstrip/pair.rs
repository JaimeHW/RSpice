//! Two strips side by side, by their even and odd modes.

use super::line::{
    attenuation, getsinger, hammerstad_ab, hammerstad_er, hammerstad_zl, kirschning_er,
    kirschning_zl,
};
use super::{Dispersion, Medium, StaticFormulas, Substrate, Wave, Z0, cubic, quadr, sqr};
use std::f64::consts::{E, FRAC_1_PI, PI};

/// Two equal strips on a substrate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CoupledMicrostrip {
    substrate: Substrate,
    width: f64,
    gap: f64,
    dispersion: Dispersion,
    /// The even and the odd mode at low frequency.
    low: [Medium; 2],
}

impl CoupledMicrostrip {
    pub fn new(
        substrate: Substrate,
        width: f64,
        gap: f64,
        formulas: StaticFormulas,
        dispersion: Dispersion,
    ) -> Self {
        let (h, t, er) = (
            substrate.height,
            substrate.metal_thickness,
            substrate.permittivity,
        );
        let low = match formulas {
            StaticFormulas::KirschningJansen => kirschning(width, h, gap, t, er),
            _ => hammerstad(width / h, gap / h, er),
        };
        Self {
            substrate,
            width,
            gap,
            dispersion,
            low,
        }
    }

    /// The even and the odd mode's impedance at low frequency, in ohms.
    pub fn low_impedances(&self) -> [f64; 2] {
        self.low.map(|medium| medium.impedance)
    }

    /// The frequency its formulas reach.
    pub fn highest_frequency_hz(&self) -> f64 {
        self.substrate.highest_frequency_hz()
    }

    /// The even and the odd mode's wave.
    pub fn waves(&self, frequency: f64) -> [Wave; 2] {
        let [even, odd] = self.low;
        let at = match self.dispersion {
            Dispersion::Getsinger => self.getsinger(frequency),
            _ => self.kirschning(frequency),
        };
        let loss = |medium: Medium, other: Medium| {
            attenuation(
                &self.substrate,
                self.width,
                [medium.impedance, other.impedance],
                medium.permittivity,
                frequency,
            )
        };
        [
            at[0].or(even).wave(loss(even, odd), frequency),
            at[1].or(odd).wave(loss(odd, even), frequency),
        ]
    }

    /// Getsinger's dispersion of a mode as of a strip carrying all of it.
    fn getsinger(&self, frequency: f64) -> [Medium; 2] {
        let (h, er) = (self.substrate.height, self.substrate.permittivity);
        [(self.low[0], 0.5), (self.low[1], 2.0)].map(|(low, share)| {
            let whole = Medium {
                impedance: low.impedance * share,
                ..low
            };
            let at = getsinger(h, er, whole, frequency);
            Medium {
                impedance: at.impedance / share,
                ..at
            }
        })
    }

    // 0.6366 is a published coefficient, not a rounded 2/π.
    #[allow(clippy::approx_constant)]
    fn kirschning(&self, frequency: f64) -> [Medium; 2] {
        let (h, t, er) = (
            self.substrate.height,
            self.substrate.metal_thickness,
            self.substrate.permittivity,
        );
        let (w, [even, odd]) = (self.width, self.low);
        let (u, g) = (w / h, self.gap / h);
        let (ue, uo) = if t > 0.0 {
            let b = if u < 0.1592 { 2.0 * PI * w } else { h };
            let dw = t * (1.0 + (2.0 * b / t).ln()) / PI;
            let dt = t / (er * g);
            (
                (w + dw * (1.0 - 0.5 * (-0.69 * dw / dt).exp())) / h,
                (w + dw * (1.0 - 0.5 * (-0.69 * dw / dt).exp())) / h + dt / h,
            )
        } else {
            (u, u)
        };

        let fnorm = frequency * h * 1.0e-6;

        let p1 = 0.27488 + (0.6315 + 0.525 / (1.0 + 0.0157 * fnorm).powf(20.0)) * ue
            - 0.065683 * (-8.7513 * ue).exp();
        let p2 = 0.33622 * (1.0 - (-0.03442 * er).exp());
        let p3 = 0.0363 * (-4.6 * ue).exp() * (1.0 - (-(fnorm / 38.7).powf(4.97)).exp());
        let p4 = 1.0 + 2.751 * (1.0 - (-(er / 15.916).powf(8.0)).exp());
        let p5 = 0.334 * (-3.3 * cubic(er / 15.0)).exp() + 0.746;
        let p6 = p5 * (-(fnorm / 18.0).powf(0.368)).exp();
        let p7 =
            1.0 + 4.069 * p6 * g.powf(0.479) * (-1.347 * g.powf(0.595) - 0.17 * g.powf(2.5)).exp();
        let fe = p1 * p2 * ((p3 * p4 + 0.1844 * p7) * fnorm).powf(1.5763);
        let er_even = er - (er - even.permittivity) / (1.0 + fe);

        let p1 = 0.27488 + (0.6315 + 0.525 / (1.0 + 0.0157 * fnorm).powf(20.0)) * uo
            - 0.065683 * (-8.7513 * uo).exp();
        let p3 = 0.0363 * (-4.6 * uo).exp() * (1.0 - (-(fnorm / 38.7).powf(4.97)).exp());
        let p8 = 0.7168 * (1.0 + 1.076 / (1.0 + 0.0576 * (er - 1.0)));
        let p9 = p8
            - 0.7913
                * (1.0 - (-(fnorm / 20.0).powf(1.424)).exp())
                * (2.481 * (er / 8.0).powf(0.946)).atan();
        let p10 = 0.242 * (er - 1.0).powf(0.55);
        let p11 =
            0.6366 * ((-0.3401 * fnorm).exp() - 1.0) * (1.263 * (uo / 3.0).powf(1.629)).atan();
        let p12 = p9 + (1.0 - p9) / (1.0 + 1.183 * uo.powf(1.376));
        let p13 = 1.695 * p10 / (0.414 + 1.605 * p10);
        let p14 = 0.8928 + 0.1072 * (1.0 - (-0.42 * (fnorm / 20.0).powf(3.215)).exp());
        let p15 = (1.0 - 0.8928 * (1.0 + p11) * (-p13 * g.powf(1.092)).exp() * p12 / p14).abs();
        let fo = p1 * p2 * ((p3 * p4 + 0.1844) * fnorm * p15).powf(1.5763);
        let er_odd = er - (er - odd.permittivity) / (1.0 + fo);

        let q11 = 0.893 * (1.0 - 0.3 / (1.0 + 0.7 * (er - 1.0)));
        let mut tn = (fnorm / 20.0).powf(4.91);
        let q12 = 2.121 * tn / (1.0 + q11 * tn) * (-2.87 * g).exp() * g.powf(0.902);
        let q13 = 1.0 + 0.038 * (er / 8.0).powf(5.1);
        tn = quadr(er / 15.0);
        let q14 = 1.0 + 1.203 * tn / (1.0 + tn);
        let q15 = 1.887 * (-1.5 * g.powf(0.84)).exp() * g.powf(q14)
            / (1.0
                + 0.41 * (fnorm / 15.0).powf(3.0) * u.powf(2.0 / q13)
                    / (0.125 + u.powf(1.626 / q13)));
        let q16 = q15 * (1.0 + 9.0 / (1.0 + 0.403 * sqr(er - 1.0)));
        let q17 = 0.394
            * (1.0 - (-1.47 * (u / 7.0).powf(0.672)).exp())
            * (1.0 - (-4.25 * (fnorm / 20.0).powf(1.87)).exp());
        let q18 =
            0.61 * (1.0 - (-2.13 * (u / 8.0).powf(1.593)).exp()) / (1.0 + 6.544 * g.powf(4.17));
        let q19 = 0.21 * quadr(g)
            / (1.0 + 0.18 * g.powf(4.9))
            / (1.0 + 0.1 * sqr(u))
            / (1.0 + (fnorm / 24.0).powf(3.0));
        let q20 = q19 * (0.09 + 1.0 / (1.0 + 0.1 * (er - 1.0).powf(2.7)));
        tn = u.powf(2.5);
        let q21 =
            (1.0 - 42.54 * g.powf(0.133) * (-0.812 * g).exp() * tn / (1.0 + 0.033 * tn)).abs();

        // Both impedances disperse from those of a single strip as wide.
        let single = {
            let (a, b) = hammerstad_ab(u, er);
            let permittivity = hammerstad_er(u, er, a, b);
            Medium {
                impedance: hammerstad_zl(u) / permittivity.sqrt(),
                permittivity,
            }
        };
        let er_eff_freq = kirschning_er(u, fnorm, er, single.permittivity);
        let (q0, zl_freq) = kirschning_zl(u, fnorm, er, single, er_eff_freq);
        let re = (fnorm / 28.843).powf(12.0);
        let qe = 0.016 + (0.0514 * er * q21).powf(4.524);
        let pe = 4.766 * (-3.228 * u.powf(0.641)).exp();
        tn = (er - 1.0).powf(6.0);
        let de = 5.086 * qe * re / (0.3838 + 0.386 * qe) * (-22.2 * u.powf(1.92)).exp()
            / (1.0 + 1.2992 * re)
            * tn
            / (1.0 + 10.0 * tn);
        let ce = 1.0
            + 1.275
                * (1.0 - (-0.004625 * pe * er.powf(1.674) * (fnorm / 18.365).powf(2.745)).exp())
            - q12
            + q16
            - q17
            + q18
            + q20;
        let ze = even.impedance
            * ((0.9408 * er_eff_freq.powf(ce) - 0.9603)
                / ((0.9408 - de) * single.permittivity.powf(ce) - 0.9603))
                .powf(q0);

        let q29 = 15.16 / (1.0 + 0.196 * sqr(er - 1.0));
        tn = sqr(er - 1.0);
        let q25 = 0.3 * sqr(fnorm) / (10.0 + sqr(fnorm)) * (1.0 + 2.333 * tn / (5.0 + tn));
        tn = ((er - 1.0) / 13.0).powf(12.0);
        let q26 = 30.0 - 22.2 * tn / (1.0 + 3.0 * tn) - q29;
        tn = (er - 1.0).powf(1.5);
        let q27 = 0.4 * g.powf(0.84) * (1.0 + 2.5 * tn / (5.0 + tn));
        tn = (er - 1.0).powf(3.0);
        let q28 = 0.149 * tn / (94.5 + 0.038 * tn);
        let q22 = 0.925 * (fnorm / q26).powf(1.536) / (1.0 + 0.3 * (fnorm / 30.0).powf(1.536));
        let q23 = 1.0
            + 0.005 * fnorm * q27
                / (1.0 + 0.812 * (fnorm / 15.0).powf(1.9))
                / (1.0 + 0.025 * sqr(u));
        tn = u.powf(0.894);
        let q24 = 2.506 * q28 * tn / (3.575 + tn) * (((1.0 + 1.3 * u) * fnorm / 99.25).powf(4.29));
        let zo = zl_freq
            + (odd.impedance * (er_odd / odd.permittivity).powf(q22) - zl_freq * q23)
                / (1.0 + q24 + (0.46 * g).powf(2.2) * q25);
        [
            Medium {
                impedance: ze,
                permittivity: er_even,
            },
            Medium {
                impedance: zo,
                permittivity: er_odd,
            },
        ]
    }
}

fn hammerstad(u: f64, g: f64, er: f64) -> [Medium; 2] {
    let m = 0.2175
        + (4.113 + (20.36 / g).powf(6.0)).powf(-0.251)
        + (g.powf(10.0) / (1.0 + (g / 13.8).powf(10.0))).ln() / 323.0;
    let alpha = 0.5 * (-g).exp();
    let psi = 1.0 + g / 1.45 + g.powf(2.09) / 3.95;
    let phi = 0.8645 * u.powf(0.172);
    let pe = phi / (psi * (alpha * u.powf(m) + (1.0 - alpha) * u.powf(-m)));

    let n = (1.0 / 17.7 + (-6.424 - 0.76 * g.ln() - (g / 0.23).powf(5.0)).exp())
        * ((10.0 + 68.3 * sqr(g)) / (1.0 + 32.5 * g.powf(3.093))).ln();
    let beta = 0.2306
        + (g.powf(10.0) / (1.0 + (g / 3.73).powf(10.0))).ln() / 301.8
        + (1.0 + 0.646 * g.powf(1.175)).ln() / 5.3;
    let theta = 1.729 + 1.175 * (1.0 + 0.627 / (g + 0.327 * g.powf(2.17))).ln();
    let po = pe - theta / psi * (beta * u.powf(-n) * u.ln()).exp();

    let r = 1.0 + 0.15 * (1.0 - (1.0 - sqr(er - 1.0) / 8.2).exp() / (1.0 + g.powf(-6.0)));
    let fo1 =
        1.0 - (-0.179 * g.powf(0.15) - 0.328 * g.powf(r) / (E + (g / 7.0).powf(2.8)).ln()).exp();
    let q = (-1.366 - g).exp();
    let p = (-0.745 * g.powf(0.295)).exp() / g.powf(0.68).cosh();
    let fo = fo1 * (p * u.ln() + q * (PI * u.log10()).sin()).exp();

    let mu = g * (-g).exp() + u * (20.0 + sqr(g)) / (10.0 + sqr(g));
    let (a_mu, b_mu) = hammerstad_ab(mu, er);
    let fe = (1.0 + 10.0 / mu).powf(-a_mu * b_mu);
    let (a_u, b_u) = hammerstad_ab(u, er);
    let fo = fo * (1.0 + 10.0 / u).powf(-a_u * b_u);

    let er_even = (er + 1.0) / 2.0 + (er - 1.0) / 2.0 * fe;
    let er_odd = (er + 1.0) / 2.0 + (er - 1.0) / 2.0 * fo;

    // The strips act on each other in air, and each mode's permittivity then
    // makes its impedance on the substrate.
    let in_air = hammerstad_zl(u);
    [(pe, er_even), (po, er_odd)].map(|(phi, permittivity)| Medium {
        impedance: in_air / (1.0 - in_air * phi / Z0) / permittivity.sqrt(),
        permittivity,
    })
}

fn kirschning(w: f64, h: f64, s: f64, t: f64, er: f64) -> [Medium; 2] {
    let (u, g) = (w / h, s / h);
    let mut ue = u;
    let mut uo = u;
    if t != 0.0 && s > 10.0 * (2.0 * t) {
        let mut dw = 0.0;
        if u >= FRAC_1_PI / 2.0 && FRAC_1_PI / 2.0 > 2.0 * t / h {
            dw = t * (1.0 + (2.0 * h / t).ln()) / PI;
        } else if w > 2.0 * t {
            dw = t * (1.0 + (4.0 * PI * w / t).ln()) / PI;
        }
        let dt = 2.0 * t * h / s / er;
        let we = w + dw * (1.0 - 0.5 * (-0.69 * dw / dt).exp());
        let wo = we + dt;
        ue = we / h;
        uo = wo / h;
    }

    let v = ue * (20.0 + sqr(g)) / (10.0 + sqr(g)) + g * (-g).exp();
    let (ae, be) = hammerstad_ab(v, er);
    let er_even = hammerstad_er(v, er, ae, be);

    let (a, b) = hammerstad_ab(uo, er);
    let er_eff = hammerstad_er(uo, er, a, b);
    let d = 0.593 + 0.694 * (-0.562 * uo).exp();
    let bo = 0.747 * er / (0.15 + er);
    let co = bo - (bo - 0.207) * (-0.414 * uo).exp();
    let ao = 0.7287 * (er_eff - (er + 1.0) / 2.0) * (1.0 - (-0.179 * uo).exp());
    let er_odd = ((er + 1.0) / 2.0 + ao - er_eff) * (-co * g.powf(d)).exp() + er_eff;

    let zl1 = hammerstad_zl(u) / er_eff.sqrt();

    let q1 = 0.8695 * ue.powf(0.194);
    let q2 = 1.0 + 0.7519 * g + 0.189 * g.powf(2.31);
    let q3 = 0.1975
        + (16.6 + (8.4 / g).powf(6.0)).powf(-0.387)
        + (g.powf(10.0) / (1.0 + (g / 3.4).powf(10.0))).ln() / 241.0;
    let q4 = q1 / q2 * 2.0 / ((-g).exp() * ue.powf(q3) + (2.0 - (-g).exp()) * ue.powf(-q3));
    let ze = (er_eff / er_even).sqrt() * zl1 / (1.0 - zl1 * er_eff.sqrt() * q4 / Z0);

    let q5 = 1.794 + 1.14 * (1.0 + 0.638 / (g + 0.517 * g.powf(2.43))).ln();
    let q6 = 0.2305
        + (g.powf(10.0) / (1.0 + (g / 5.8).powf(10.0))).ln() / 281.3
        + (1.0 + 0.598 * g.powf(1.154)).ln() / 5.1;
    let q7 = (10.0 + 190.0 * sqr(g)) / (1.0 + 82.3 * cubic(g));
    let q8 = (-6.5 - 0.95 * g.ln() - (g / 0.15).powf(5.0)).exp();
    let q9 = q7.ln() * (q8 + 1.0 / 16.5);
    let q10 = (q2 * q4 - q5 * (uo.ln() * q6 * uo.powf(-q9)).exp()) / q2;
    let zo = (er_eff / er_odd).sqrt() * zl1 / (1.0 - zl1 * er_eff.sqrt() * q10 / Z0);
    [
        Medium {
            impedance: ze,
            permittivity: er_even,
        },
        Medium {
            impedance: zo,
            permittivity: er_odd,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::microstrip::{C0, Microstrip};

    /// Strips without thickness, `width` and `gap` heights of 1 mm.
    fn pair(permittivity: f64, width: f64, gap: f64) -> CoupledMicrostrip {
        pair_by(StaticFormulas::KirschningJansen, permittivity, width, gap)
    }

    fn pair_by(
        formulas: StaticFormulas,
        permittivity: f64,
        width: f64,
        gap: f64,
    ) -> CoupledMicrostrip {
        CoupledMicrostrip::new(
            substrate(permittivity),
            1e-3 * width,
            1e-3 * gap,
            formulas,
            Dispersion::KirschningJansen,
        )
    }

    fn substrate(permittivity: f64) -> Substrate {
        Substrate {
            permittivity,
            height: 1e-3,
            loss_tangent: 0.0,
            metal_thickness: 0.0,
            resistivity: 0.0,
            roughness: 0.0,
        }
    }

    /// The effective permittivity of a wave at `frequency`.
    fn permittivity(wave: Wave, frequency: f64) -> f64 {
        sqr(wave.phase * C0 / (2.0 * PI * frequency))
    }

    /// The even mode's impedance and effective permittivity at low frequency,
    /// and the odd mode's, against the field between the strips: the charge on
    /// them by the method of moments, with the images of a line charge on a
    /// grounded substrate, on 320 segments a strip, whose values are within
    /// 1e-4 of those on 160.
    #[test]
    fn a_pair_at_low_frequency_is_what_its_field_makes_it() {
        let expected = [
            ([9.8, 1.0, 0.2], [63.525, 7.0930, 30.868, 5.6067]),
            ([9.8, 1.0, 1.0], [55.603, 7.1442, 42.506, 5.8673]),
            ([9.8, 3.0, 0.3], [29.535, 7.9988, 20.010, 6.2892]),
            ([4.5, 1.9, 0.3], [59.698, 3.6445, 36.033, 2.9695]),
            ([3.66, 1.77, 0.49], [67.037, 3.0007, 44.166, 2.5115]),
            ([2.2, 0.5, 0.5], [160.976, 1.7977, 90.129, 1.6208]),
        ];
        for ([er, width, gap], wanted) in expected {
            for formulas in [
                StaticFormulas::HammerstadJensen,
                StaticFormulas::KirschningJansen,
            ] {
                let low = pair_by(formulas, er, width, gap).low;
                let got = low.map(|medium| [medium.impedance, medium.permittivity]);
                for (got, wanted) in got.into_iter().flatten().zip(wanted) {
                    // The formulas are good to about a hundredth.
                    assert!(
                        (got / wanted - 1.0).abs() < 0.01,
                        "{formulas:?} {er} {width} {gap}: {got} is not {wanted}"
                    );
                }
            }
        }
    }

    /// A mode's impedance is `1/(c·√(C·C₀))` and its permittivity `C/C₀`, `C`
    /// its capacitance on the substrate and `C₀` in air, so the impedance
    /// times the root of the permittivity is the impedance in air, whatever
    /// the substrate.
    #[test]
    fn a_pair_without_its_substrate_is_the_same_on_every_one() {
        for formulas in [
            StaticFormulas::HammerstadJensen,
            StaticFormulas::KirschningJansen,
        ] {
            for (width, gap) in [(0.3, 0.1), (1.0, 0.2), (1.9, 1.0), (6.0, 3.0)] {
                let in_air = |er: f64| {
                    let low = pair_by(formulas, er, width, gap).low;
                    low.map(|medium| medium.impedance * medium.permittivity.sqrt())
                };
                let air = in_air(1.0);
                for er in [2.2, 4.5, 9.8] {
                    for (got, wanted) in in_air(er).into_iter().zip(air) {
                        // Rounding of a few dozen operations.
                        assert!(
                            (got / wanted - 1.0).abs() < 1e-13,
                            "{formulas:?} {er} {width} {gap}: {got} is not {wanted}"
                        );
                    }
                }
            }
        }
    }

    /// Kirschning and Jansen's equations worked out by a program of its own,
    /// for a permittivity, a width and a gap in substrate heights, and a
    /// frequency in GHz: the even mode's impedance and effective permittivity,
    /// and the odd mode's.
    #[test]
    fn a_pair_disperses_as_published() {
        let expected = [
            (
                [9.8, 1.0, 0.5, 10.0],
                [62.1336417058, 7.93121181099, 36.8431455704, 5.96319388305],
            ),
            (
                [9.8, 3.0, 0.2, 20.0],
                [34.0388895056, 9.29682642537, 24.9026274802, 8.06846535796],
            ),
            (
                [4.5, 1.9, 0.3, 5.0],
                [60.0861254824, 3.75616246374, 35.7547303203, 2.98519807092],
            ),
            (
                [4.5, 6.0, 0.2, 15.0],
                [26.3819032973, 4.32366633127, 19.9383404822, 3.85835251618],
            ),
            (
                [3.66, 2.2, 0.6, 10.0],
                [58.8269956324, 3.20725163751, 40.4195455824, 2.64067513222],
            ),
            (
                [2.2, 0.4, 2.5, 20.0],
                [151.699883535, 1.80359152721, 131.397479907, 1.70314324684],
            ),
        ];
        for ([er, width, gap, ghz], wanted) in expected {
            let waves = pair(er, width, gap).waves(ghz * 1e9);
            let got = waves.map(|wave| [wave.impedance, permittivity(wave, ghz * 1e9)]);
            for (got, wanted) in got.into_iter().flatten().zip(wanted) {
                // The table has twelve digits.
                assert!(
                    (got / wanted - 1.0).abs() < 1e-11,
                    "{er} {width} {gap} {ghz}: {got} is not {wanted}"
                );
            }
        }
    }

    /// Two strips far apart are two single strips, so what fills a mode with
    /// the substrate as the frequency rises is then what fills a single
    /// strip. For the even mode P7 becomes 1. For the odd mode P15 does,
    /// whatever P8 to P12 and P14 are, because their product is multiplied
    /// by exp(-P13·g^1.092).
    #[test]
    fn strips_far_apart_disperse_as_single_strips() {
        // (er - e(0))/(er - e(f)) - 1: the publication's F, and P.
        let filling = |er: f64, low: f64, at: f64| (er - low) / (er - at) - 1.0;
        for (er, width) in [(9.8, 0.3), (9.8, 1.0), (4.5, 1.9), (2.2, 5.0)] {
            let single = Microstrip::new(
                substrate(er),
                1e-3 * width,
                StaticFormulas::HammerstadJensen,
                Dispersion::KirschningJansen,
            );
            let apart = pair(er, width, 100.0);
            for frequency in [1e9, 5e9, 10e9, 30e9] {
                let of = |wave: &dyn Fn(f64) -> Wave| {
                    // What disperses goes as the 1.58th power of the frequency.
                    let low = permittivity(wave(1.0), 1.0);
                    filling(er, low, permittivity(wave(frequency), frequency))
                };
                let alone = of(&|f| single.wave(f));
                for mode in [0, 1] {
                    let ratio = of(&|f| apart.waves(f)[mode]) / alone;
                    // Rounding of a filling of some thousandths.
                    assert!(
                        (ratio - 1.0).abs() < 1e-11,
                        "{er} {width} {frequency}: mode {mode} fills {ratio} times as much"
                    );
                }
            }
        }
    }
}
