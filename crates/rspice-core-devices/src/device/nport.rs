//! The N-port block: a linear network whose scattering matrix is read from a
//! Touchstone file, or known by formulas at every frequency ([`closed_form`]).
//!
//! # Unknowns and equations
//!
//! Port k has terminals `(p_k, n_k)` and one branch-current unknown `I_k`,
//! the current into `p_k` and out of `n_k`. With `V_k = v(p_k) - v(n_k)` and
//! `R_k` the port's reference resistance, its branch row is the scattering
//! relation in voltages and currents:
//!
//! ```text
//! V_k - R_k·I_k - Σ_j S_kj·√(R_k/R_j)·(V_j + R_j·I_j) = 0
//! ```
//!
//! which is `b = S·a` for the power waves `a_j = (V_j + R_j·I_j)/(2√R_j)`
//! and `b_k = (V_k - R_k·I_k)/(2√R_k)`. It holds for every `S`, a thru, a
//! short and an open included, where Y or Z does not exist, and needs no
//! inversion at any frequency.
//!
//! With `m` parallel copies the branch unknown is the current all of them
//! draw, `m·I_k`, so each port is a plain branch in KCL and the row's
//! current coefficients are divided by `m`.
//!
//! The frequency-domain analyses read the file, or, with `interp=rational`
//! or `acmodel=timedomain`, its rational model; the time-domain analyses run
//! the model's realisation ([`time_domain`]).

pub mod closed_form;
pub mod data;
pub mod noise;
pub mod time_domain;

use crate::NodeId;
use num_complex::Complex64;
use rspice_core_base::numerics::scaled_product::ScaledProduct;
use rspice_core_base::numerics::vector_fitting::RationalModel;
use std::sync::Arc;

pub use closed_form::{ClosedForm, Equations};
pub use data::{DataPassivity, DcExtrapolation, HfExtrapolation, Interpolation, NetworkData};
pub use time_domain::{DELAY_LINE_OHMS, DelayLine, RationalRealisation, TimeDomain};

/// √(RᵢRⱼ) for the branch currents and noise waves. Two valid references
/// can have an unrepresentable product even when their mean is ordinary.
fn reference_mean(a: f64, b: f64) -> f64 {
    if a == b {
        return a;
    }
    let product = a * b;
    if product.is_normal() {
        product.sqrt()
    } else {
        a.sqrt() * b.sqrt()
    }
}

/// Sᵢⱼ√(Rᵢ/Rⱼ). In the exceptional range, keep the exponent until the
/// scattering coefficient has scaled the ratio of the roots.
fn voltage_wave(entry: Complex64, to: f64, from: f64) -> Complex64 {
    if to == from || entry == Complex64::ZERO {
        return entry;
    }
    let ratio = to / from;
    if ratio.is_normal() {
        return entry * ratio.sqrt();
    }
    let scale = ScaledProduct::ONE
        .multiply(to.sqrt())
        .without_factor(from.sqrt());
    Complex64::new(
        scale.multiply(entry.re).value(),
        scale.multiply(entry.im).value(),
    )
}

/// Where a block's scattering matrix comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum Network {
    /// A Touchstone file.
    Data(NetworkData),
    /// Formulas.
    ClosedForm(ClosedForm),
}

impl Network {
    pub fn reference_ohms(&self) -> &[f64] {
        match self {
            Self::Data(data) => data.reference_ohms(),
            Self::ClosedForm(network) => network.reference_ohms(),
        }
    }

    /// The scattering matrix at DC, by rows.
    pub fn dc(&self) -> &[f64] {
        match self {
            Self::Data(data) => data.dc(),
            Self::ClosedForm(network) => network.dc(),
        }
    }

    /// A frequency below which the matrix has nothing more to show than it
    /// has at DC: a file's lowest, or a millionth of the formulas' band.
    pub fn lowest_hz(&self) -> f64 {
        match self {
            Self::Data(data) => data.band_hz().0,
            Self::ClosedForm(network) => 1e-6 * network.highest_frequency_hz(),
        }
    }

    /// The scattering matrix at `frequency_hz`, by rows.
    pub fn at(&self, frequency_hz: f64) -> Vec<Complex64> {
        match self {
            Self::Data(data) => data.at(frequency_hz),
            Self::ClosedForm(network) => network.at(frequency_hz),
        }
    }
}

/// What an N-port's noise is made from.
#[derive(Debug, Clone, PartialEq)]
pub enum NPortNoise {
    /// `isnoisy=no`, or a file with gain and no noise data.
    Off,
    /// Bosma's thermal noise waves of a passive network, at the circuit
    /// temperature plus `trise`.
    Thermal { trise: f64 },
    /// A two-port's noise parameters from the file, read at their nearest
    /// point outside their band.
    Parameters(Vec<noise::InputCovariance>),
}

/// One N-port block in the circuit.
#[derive(Debug, Clone, PartialEq)]
pub struct NPort {
    pub name: String,
    /// Each port's terminals, positive then negative (0 is ground).
    pub terminals: Vec<(NodeId, NodeId)>,
    /// Each port's branch ordinal, from 1.
    pub branches: Vec<NodeId>,
    /// Parallel copies.
    pub multiplicity: f64,
    pub network: Network,
    pub noise: NPortNoise,
    /// The rational model the frequency-domain analyses read instead of the
    /// file, with `interp=rational` or `acmodel=timedomain`.
    pub fitted: Option<Arc<RationalModel>>,
    /// The model's realisation, in a circuit built for a time-domain
    /// analysis.
    pub time_domain: Option<TimeDomain>,
}

impl NPort {
    pub fn ports(&self) -> usize {
        self.terminals.len()
    }

    /// Whether `name` is a node or a branch this block's realisation adds
    /// to a circuit built for a time-domain analysis.
    pub fn owns_realisation_unknown(&self, name: &str) -> bool {
        time_domain::names::is_unknown_of(&self.name, self.ports(), name)
    }

    /// The longest delay its realisation applies, in seconds; `None` when it
    /// has no realisation or the model no delay.
    pub fn longest_model_delay(&self) -> Option<f64> {
        self.time_domain.as_ref()?.longest_delay()
    }

    /// The scattering matrix at `frequency_hz`, by rows (the real DC matrix
    /// at 0 Hz), from its network or its rational model. A negative frequency
    /// gives the conjugate, as a real network does.
    pub fn scattering(&self, frequency_hz: f64) -> Vec<Complex64> {
        let positive = match &self.fitted {
            Some(model) => {
                let matrix = model.at_frequency(frequency_hz.abs());
                match &self.network {
                    Network::Data(data) => data.bound_evaluation(matrix),
                    Network::ClosedForm(_) => matrix,
                }
            }
            None => self.network.at(frequency_hz.abs()),
        };
        if frequency_hz < 0.0 {
            positive.into_iter().map(|s| s.conj()).collect()
        } else {
            positive
        }
    }

    /// The correlation of the noise sources on the branch rows at
    /// `frequency_hz` (V²/Hz, by rows) with the circuit at `temperature_k`,
    /// or `None` when the block adds no noise. It is one copy's; `m`
    /// independent copies average to `1/m` of it on the rows. At a negative
    /// frequency it is the conjugate of the positive one's, as the noise is
    /// real.
    pub fn noise_correlation(
        &self,
        frequency_hz: f64,
        temperature_k: f64,
    ) -> Option<Vec<Complex64>> {
        if frequency_hz < 0.0 {
            let positive = self.noise_correlation(-frequency_hz, temperature_k)?;
            return Some(positive.into_iter().map(|value| value.conj()).collect());
        }
        match &self.noise {
            NPortNoise::Off => None,
            NPortNoise::Thermal { trise } => {
                let s = self.scattering(frequency_hz);
                let enforced =
                    matches!(&self.network, Network::Data(data) if data.enforces_passivity());
                let units = match &self.network {
                    Network::Data(data) if self.fitted.is_none() => {
                        data.unit_waves_at(frequency_hz)
                    }
                    _ => None,
                };
                Some(noise::thermal_sample(
                    &s,
                    self.network.reference_ohms(),
                    temperature_k + trise,
                    enforced,
                    |entry| units.as_ref().is_some_and(|unit| unit(entry)),
                ))
            }
            NPortNoise::Parameters(table) => {
                let covariance = noise::InputCovariance::at(table, frequency_hz)?;
                Some(covariance.branch_rows(
                    &self.scattering(frequency_hz),
                    self.network.reference_ohms(),
                ))
            }
        }
    }

    /// Columns `l` whose `Σ l·lᴴ` is the noise correlation on the branch
    /// rows of all `m` copies, by a pivoted Cholesky factorisation that
    /// checks the full residual before accepting a rank-deficient source.
    pub fn noise_factors(
        &self,
        frequency_hz: f64,
        temperature_k: f64,
    ) -> Result<Vec<Vec<Complex64>>, &'static str> {
        let Some(mut covariance) = self.noise_correlation(frequency_hz, temperature_k) else {
            return if matches!(self.noise, NPortNoise::Off) {
                Ok(Vec::new())
            } else {
                Err("missing N-port noise data")
            };
        };
        for value in &mut covariance {
            *value /= self.multiplicity;
        }
        // The passive projection holds singular values to 1 + 1e-12.
        // Near a lossless direction I - S Sᴴ cancels, so account for
        // that tolerance against kT, not against a vanishing residual.
        let roundoff = if let NPortNoise::Thermal { trise } = self.noise {
            let resistance = self
                .network
                .reference_ohms()
                .iter()
                .copied()
                .fold(0.0, f64::max);
            4e-12
                * (4.0 * noise::BOLTZMANN * (temperature_k + trise).max(0.0) * resistance
                    / self.multiplicity)
        } else {
            0.0
        };
        noise::factors(covariance, self.ports(), roundoff)
    }

    /// The branch-row coefficients for scattering matrix `s`: for row `k`,
    /// the coefficient on each port voltage `V_j` and on each branch
    /// unknown (the current of all `m` copies), both by rows.
    pub fn branch_rows(&self, s: &[Complex64]) -> (Vec<Complex64>, Vec<Complex64>) {
        let n = self.ports();
        let r = self.network.reference_ohms();
        let copies = self.multiplicity;
        let mut on_voltage = vec![Complex64::new(0.0, 0.0); n * n];
        let mut on_current = vec![Complex64::new(0.0, 0.0); n * n];
        for k in 0..n {
            for j in 0..n {
                let entry = s[k * n + j];
                if k == j {
                    // Form 1 + Γ before scaling. Near a short, subtracting
                    // two rounded impedances can lose the entire drop.
                    on_voltage[k * n + j] = 1.0 - entry;
                    on_current[k * n + j] = -(1.0 + entry) * r[k] / copies;
                } else {
                    on_voltage[k * n + j] = voltage_wave(-entry, r[k], r[j]);
                    on_current[k * n + j] = -entry * reference_mean(r[k], r[j]) / copies;
                }
            }
        }
        (on_voltage, on_current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wave_between_distant_references_preserves_both_coefficients() {
        let entry = Complex64::new(-0.2, 0.4);
        for (to, from, volts, ohms) in [
            (1e180, 1e160, 1e10, 1e170),
            (1e-180, 1e-160, 1e-10, 1e-170),
            (1e180, 1e-160, 1e170, 1e10),
            (1e-180, 1e160, 1e-170, 1e-10),
        ] {
            assert!((voltage_wave(entry, to, from) / volts - entry).norm() < 1e-14);
            assert!((reference_mean(to, from) / ohms - 1.0).abs() < 1e-14);
        }
        // The ratio of the roots itself can overflow before multiplication.
        let wave = voltage_wave(entry * 1e-100, 1e308, 1e-320);
        let expected = (1e308_f64).sqrt() * 1e-100 / (1e-320_f64).sqrt();
        assert!((wave / expected - entry).norm() < 1e-14);
    }

    /// A one-port of reflection `gamma` driven by a source `e` behind the
    /// reference resistance: the port voltage is `e·(1 + Γ)/2`.
    #[test]
    fn the_branch_row_is_the_reflection() {
        let gamma = Complex64::new(0.3, -0.4);
        let port = NPort {
            name: "S1".into(),
            terminals: vec![(1, 0)],
            branches: vec![1],
            multiplicity: 1.0,
            network: Network::Data(
                NetworkData::new(
                    1,
                    vec![1e6],
                    vec![vec![gamma]],
                    vec![50.0],
                    Interpolation::Linear,
                    DcExtrapolation::Constant,
                    HfExtrapolation::Constant,
                )
                .unwrap(),
            ),
            noise: NPortNoise::Off,
            fitted: None,
            time_domain: None,
        };
        let (dv, di) = port.branch_rows(&[gamma]);
        // Source: e = V + 50·I. Row: dv·V + di·I = 0.
        let e = Complex64::new(1.0, 0.0);
        // V = e - 50·I  =>  dv·(e - 50 I) + di·I = 0.
        let current = -dv[0] * e / (di[0] - dv[0] * 50.0);
        let voltage = e - current * 50.0;
        assert!((voltage - e * (1.0 + gamma) / 2.0).norm() < 1e-12);
    }
}
