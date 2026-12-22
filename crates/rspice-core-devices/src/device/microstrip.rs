//! Microstrip: a strip on a grounded substrate, by published closed-form
//! formulas.
//!
//! [`Microstrip`] is one strip, [`CoupledMicrostrip`] two beside each other
//! with their even and odd modes, and [`OpenEnd`] the end of a strip that
//! goes nowhere. Each gives what a wave meets at one frequency ([`Wave`], or
//! an admittance); nothing here knows about circuits.
//!
//! A formula set starts from the strip's impedance and effective
//! permittivity at low frequency ([`StaticFormulas`]) and then has them
//! change with frequency ([`Dispersion`]). The losses are Hammerstad and
//! Jensen's in every case: skin effect with their current distribution and
//! roughness, and the substrate's loss tangent.

mod line;
mod open_end;
mod pair;

pub use line::Microstrip;
pub use open_end::{OpenEnd, OpenEndFormulas};
pub use pair::CoupledMicrostrip;

use std::f64::consts::PI;

/// The impedance of free space, the speed of light and the magnetic constant,
/// as the formulas' authors took them.
const Z0: f64 = 120.0 * PI;
const C0: f64 = 299_792_458.0;
const MU0: f64 = 4.0 * PI * 1.0e-7;

/// The board under a strip, and the strip's metal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Substrate {
    /// Relative permittivity.
    pub permittivity: f64,
    /// Thickness, in metres.
    pub height: f64,
    pub loss_tangent: f64,
    /// Thickness of the metal, in metres.
    pub metal_thickness: f64,
    /// Resistivity of the metal, in ohm metres.
    pub resistivity: f64,
    /// RMS roughness of the metal on the substrate, in metres.
    pub roughness: f64,
}

impl Substrate {
    /// The frequency the formulas reach: a tenth of a wavelength of free
    /// space in the substrate, the limit Kirschning and Jansen give for their
    /// impedance.
    pub fn highest_frequency_hz(&self) -> f64 {
        0.1 * C0 / self.height
    }
}

/// The formulas for a strip's impedance and permittivity at low frequency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaticFormulas {
    HammerstadJensen,
    /// For a coupled pair only.
    KirschningJansen,
    /// For a single strip only.
    Wheeler,
    /// For a single strip only.
    Schneider,
}

/// The formulas for how the two change with frequency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispersion {
    KirschningJansen,
    Kobayashi,
    Yamashita,
    HammerstadJensen,
    Getsinger,
    Schneider,
    Pramanick,
}

/// What a wave on a line meets at one frequency.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Wave {
    /// Characteristic impedance, in ohms.
    pub impedance: f64,
    /// Attenuation, in nepers per metre.
    pub attenuation: f64,
    /// Phase, in radians per metre.
    pub phase: f64,
}

/// An impedance and an effective permittivity.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Medium {
    impedance: f64,
    permittivity: f64,
}

impl Medium {
    /// This medium where it is one, and otherwise `fallback`: formulas divide
    /// zero by zero where nothing disperses, as in air.
    fn or(self, fallback: Self) -> Self {
        let stands = |value: f64| value.is_finite() && value > 0.0;
        if stands(self.impedance) && stands(self.permittivity) {
            self
        } else {
            fallback
        }
    }

    fn wave(self, attenuation: f64, frequency: f64) -> Wave {
        Wave {
            impedance: self.impedance,
            attenuation,
            phase: self.permittivity.sqrt() * 2.0 * PI * frequency / C0,
        }
    }
}

#[inline]
fn sqr(x: f64) -> f64 {
    x * x
}

#[inline]
fn cubic(x: f64) -> f64 {
    x * x * x
}

#[inline]
fn quadr(x: f64) -> f64 {
    x * x * x * x
}
