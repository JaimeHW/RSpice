//! Spectral folding for a signed, periodically modulated stationary source.
//! For a(t) n(t) the time-averaged density at offset f is
//! sum_m |a_m|² S_n(|f + m f0|). The two sides of a real Fourier series
//! have equal power, but the source densities at those frequencies differ.
//! The outer oscillator routine converts all one-sided powers to diffusion
//! coefficients together, after per-device accounting.

use super::*;
use crate::analysis::harmonic_balance::HbFft;
use crate::analysis::noise::{NoiseSourceIdentity, NoiseTable};

#[derive(Clone, PartialEq)]
pub(super) enum Law {
    Power(Value),
    Lorentzian(Value),
    Table(NoiseTable),
}

/// Factor S(f, t) = amplitude(t)² * shape(f). Normalize power laws at the
/// carrier to keep the amplitude near the scale of the first folded band.
pub(super) fn sample(
    source: &NoiseSource,
    temperature: Value,
    f0: Value,
) -> Result<Option<(Law, Value)>, SimulationError> {
    let sample = match source.noise_type {
        NoiseSourceType::Flicker
        | NoiseSourceType::Bsim3Flicker
        | NoiseSourceType::Bsim4Flicker => {
            let mut amplitude = Engine::evaluated_noise_density(source, f0, temperature)?.sqrt();
            // Match HB's signed current modulation for quadratic sources.
            if source.noise_type == NoiseSourceType::Flicker && source.af == 2.0 {
                amplitude = amplitude.copysign(source.current);
            }
            (Law::Power(source.ef), amplitude)
        }
        NoiseSourceType::Burst => {
            let density = Engine::evaluated_noise_density(source, 0.0, temperature)?;
            (Law::Lorentzian(source.corner_freq), density.sqrt())
        }
        NoiseSourceType::Table => {
            let table = source.table.as_ref().ok_or_else(|| {
                SimulationError::Circuit(format!("missing noise table for '{}'", source.identity))
            })?;
            (Law::Table(table.clone()), source.parameter.sqrt())
        }
        _ => return Ok(None),
    };
    Ok(Some(sample))
}

pub(super) struct Projection {
    law: Law,
    values: Vec<Value>,
}

impl Projection {
    pub(super) fn new(law: Law, count: usize) -> Self {
        Self {
            law,
            values: vec![0.0; count],
        }
    }

    pub(super) fn set(
        &mut self,
        index: usize,
        value: Value,
        law: &Law,
        id: &NoiseSourceIdentity,
    ) -> Result<(), SimulationError> {
        if !value.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "oscillator projection overflowed for '{id}'"
            )));
        }
        if self.law != *law {
            return Err(SimulationError::unsupported_capability(
                "analysis.pss.noise.nonseparable",
                format!("oscillator source '{id}' varies its spectral shape over the orbit"),
            ));
        }
        self.values[index] = value;
        Ok(())
    }

    /// Use the signed trapezoidal mean on the actual shooting mesh.
    /// Interpolate nonuniform intervals onto a uniform phase grid for
    /// harmonics strictly below Nyquist. Fold each independent train once.
    pub(super) fn spectrum(&self, times: &[Value], period: Value, fft: &mut HbFft) -> Vec<Value> {
        let n = fft.size();
        debug_assert_eq!(times.len(), n + 1);
        let mut mean = 0.0;
        let mut residual = 0.0;
        for (dt, pair) in times.windows(2).zip(self.values.windows(2)) {
            let term = 0.5 * (pair[0] + pair[1]) * ((dt[1] - dt[0]) / period);
            crate::numerics::compensated_add(&mut mean, &mut residual, term);
        }
        let mut uniform = Vec::with_capacity(n);
        uniform.push(0.5 * (self.values[0] + self.values[n]));
        let mut left = 0;
        for index in 1..n {
            let t = period * (index as Value / n as Value);
            while left + 1 < n && times[left + 1] < t {
                left += 1;
            }
            let ratio = (t - times[left]) / (times[left + 1] - times[left]);
            uniform.push((1.0 - ratio) * self.values[left] + ratio * self.values[left + 1]);
        }
        let mut powers = fft
            .to_frequency_domain(&uniform)
            .into_iter()
            .map(|value| value.norm_sqr())
            .collect::<Vec<_>>();
        powers[0] = (mean + residual).powi(2);
        powers
    }

    pub(super) fn power(
        &self,
        harmonics: &[Value],
        offset: Value,
        f0: Value,
    ) -> Result<Value, &'static str> {
        let mut total = 0.0;
        let mut residual = 0.0;
        let mut add = |frequency: Value, power: Value| -> Result<(), &'static str> {
            if power == 0.0 {
                return Ok(());
            }
            let term = match &self.law {
                Law::Power(ef) => {
                    if frequency == 0.0 {
                        // Singular DC flicker has no finite linewidth
                        // contribution. An offset hitting a singular folded
                        // band instead is outside the close-in model.
                        if offset != 0.0 && *ef > 0.0 {
                            return Err("singular flicker density at a carrier harmonic");
                        }
                        return Ok(());
                    }
                    let ratio = f0 / frequency;
                    let direct = power * if *ef == 1.0 { ratio } else { ratio.powf(*ef) };
                    if direct.is_normal() {
                        direct
                    } else {
                        crate::numerics::scaled_power_law(power, 0, f0, *ef, frequency, *ef)
                    }
                }
                Law::Lorentzian(corner) => power / (1.0 + (frequency / corner).powi(2)),
                Law::Table(table) => {
                    power * NoiseSource::interpolate_table(&table.0, table.1, frequency)
                }
            };
            if !term.is_finite() || term < 0.0 {
                return Err("invalid folded density");
            }
            crate::numerics::compensated_add(&mut total, &mut residual, term);
            Ok(())
        };
        add(offset, harmonics[0])?;
        for (index, &power) in harmonics.iter().enumerate().skip(1) {
            let harmonic = index as Value;
            add(harmonic.mul_add(f0, offset), power)?;
            add(harmonic.mul_add(f0, -offset).abs(), power)?;
        }
        let result = total + residual;
        if !result.is_finite() {
            return Err("folded noise power overflowed");
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colored_ppv_matches_independent_signed_harmonic_sum() {
        let n = 128;
        let mut fft = HbFft::try_with_size((n - 1) / 2, n).unwrap();
        let times: Vec<Value> = (0..=n).map(|i| i as Value / n as Value).collect();
        let values = times
            .iter()
            .map(|t| {
                let phase = std::f64::consts::TAU * t;
                0.3 + 2.0 * phase.cos() + 0.5 * (2.0 * phase).sin()
            })
            .collect::<Vec<_>>();
        for law in [
            Law::Power(0.7),
            Law::Lorentzian(1.5),
            Law::Table(std::sync::Arc::new((vec![(0.0, 0.0), (2.5, 5.0)], false))),
        ] {
            let projection = Projection {
                law,
                values: values.clone(),
            };
            let spectrum = projection.spectrum(&times, 1.0, &mut fft);
            for offset in [0.0, 0.01, 0.17] {
                let mut expected = 0.0;
                for (m, power) in [
                    (-2.0, 0.0625),
                    (-1.0, 1.0),
                    (0.0, 0.09),
                    (1.0, 1.0),
                    (2.0, 0.0625),
                ] {
                    let f = Value::abs(m + offset);
                    expected += power
                        * match projection.law {
                            Law::Power(_) if f == 0.0 => 0.0,
                            Law::Power(_) => f.powf(-0.7),
                            Law::Lorentzian(_) => 1.0 / (1.0 + (f / 1.5).powi(2)),
                            Law::Table(_) => 2.0 * f,
                        };
                }
                let actual = projection.power(&spectrum, offset, 1.0).unwrap();
                assert!((actual / expected - 1.0).abs() < 1e-12);
            }
        }
    }
}
