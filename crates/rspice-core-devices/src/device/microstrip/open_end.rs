//! The open end of a strip: the field past it, as an admittance.

use super::{C0, Microstrip};
use num_complex::Complex64;
use std::f64::consts::PI;

/// The formulas for the end itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenEndFormulas {
    /// The strip is a little longer.
    Kirschning,
    /// The same, more simply.
    Hammerstad,
    /// A capacitance beside a branch that radiates: Alexopoulos and Wu,
    /// IEEE MTT 42(7), 1994.
    Alexopoulos,
}

/// An open end of a strip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OpenEnd {
    strip: Microstrip,
    formulas: OpenEndFormulas,
}

impl OpenEnd {
    pub fn new(strip: Microstrip, formulas: OpenEndFormulas) -> Self {
        Self { strip, formulas }
    }

    /// The impedance at low frequency of the strip that ends, in ohms.
    pub fn low_impedance(&self) -> f64 {
        self.strip.low_impedance()
    }

    /// The frequency its formulas reach.
    pub fn highest_frequency_hz(&self) -> f64 {
        self.strip.highest_frequency_hz()
    }

    /// Its admittance, in siemens; nothing passes at DC.
    pub fn admittance(&self, frequency: f64) -> Complex64 {
        if frequency <= 0.0 {
            return Complex64::new(0.0, 0.0);
        }
        let omega = 2.0 * PI * frequency;
        let medium = self.strip.at_effective_width(frequency);
        let (h, er) = (
            self.strip.substrate().height,
            self.strip.substrate().permittivity,
        );
        let u = self.strip.width() / h;
        let longer = match self.formulas {
            OpenEndFormulas::Alexopoulos => {
                let zl = medium.impedance;
                let mils25 = h / 2.54e-5 / 25.0;
                let c1 = (1.125 * (1.358 * u).tanh() - 0.315) * mils25 / zl * 1.0e-12;
                let c2 = (6.832 * (0.0109 * u).tanh() + 0.919) * mils25 / zl * 1.0e-12;
                let l2 = (0.008285 * (0.5665 * u).tanh() + 0.0103) * mils25 * zl * 1.0e-9;
                let r2 = 1.024 * (2.025 * u).tanh() * zl;
                return Complex64::new(0.0, c1 * omega)
                    + 1.0 / Complex64::new(r2, l2 * omega - 1.0 / (c2 * omega));
            }
            OpenEndFormulas::Kirschning => {
                let e = medium.permittivity;
                let q6 = e.powf(0.81);
                let q7 = u.powf(0.8544);
                let q1 = 0.434907 * (q6 + 0.26) / (q6 - 0.189) * (q7 + 0.236) / (q7 + 0.87);
                let q2 = u.powf(0.371) / (2.358 * er + 1.0) + 1.0;
                let q3 = (0.084 * u.powf(1.9413 / q2)).atan() * 0.5274 / e.powf(0.9236) + 1.0;
                let q4 = 0.0377
                    * (6.0 - 5.0 * (0.036 * (1.0 - er)).exp())
                    * (0.067 * u.powf(1.456)).atan()
                    + 1.0;
                let q5 = 1.0 - 0.218 * (-7.5 * u).exp();
                q1 * q3 * q5 / q4
            }
            OpenEndFormulas::Hammerstad => {
                0.102 * (u + 0.106) / (u + 0.264)
                    * (1.166 + (er + 1.0) / er * (0.9 + (u + 2.475).ln()))
            }
        };
        let capacitance = longer * h * medium.permittivity.sqrt() / C0 / medium.impedance;
        Complex64::new(0.0, omega * capacitance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::microstrip::{Dispersion, StaticFormulas, Substrate};

    /// The admittance at 10 GHz of a strip 2 mm wide that ends, by ngspice-46.
    /// No other source of these numbers was at hand: that the formulas are
    /// the published ones is ngspice's word alone.
    #[test]
    fn an_open_end_agrees_with_ngspice() {
        let substrate = Substrate {
            permittivity: 4.5,
            height: 1e-3,
            loss_tangent: 0.01,
            metal_thickness: 35e-6,
            resistivity: 17e-9,
            roughness: 0.5e-6,
        };
        let strip = Microstrip::new(
            substrate,
            2e-3,
            StaticFormulas::HammerstadJensen,
            Dispersion::KirschningJansen,
        );
        for (formulas, re, im) in [
            (OpenEndFormulas::Kirschning, 0.0, 3.27938113617834e-3),
            (OpenEndFormulas::Hammerstad, 0.0, 3.171401095842249e-3),
            (
                OpenEndFormulas::Alexopoulos,
                3.425741819570318e-4,
                4.235465716303078e-3,
            ),
        ] {
            let got = OpenEnd::new(strip, formulas).admittance(1e10);
            let wanted = Complex64::new(re, im);
            assert!(
                // ngspice prints sixteen digits; the sums lose three.
                (got - wanted).norm() < 1e-12 * wanted.norm(),
                "{formulas:?}: {got} is not {wanted}"
            );
        }
    }
}
