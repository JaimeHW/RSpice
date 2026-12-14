//! A two-port's noise parameters.

use crate::{Complex64, Error, Version};

/// One noise line as the file writes it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseRecord {
    /// The line it was read from.
    pub line: usize,
    pub frequency_hz: f64,
    /// Minimum noise figure, dB.
    pub fmin_db: f64,
    /// |Γopt|.
    pub gamma_magnitude: f64,
    /// arg Γopt, degrees.
    pub gamma_angle_degrees: f64,
    /// The effective noise resistance as written: normalised to the option
    /// line's reference in version 1 files, in ohms in version 2 files.
    pub rn: f64,
}

/// One noise frequency in absolute units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseParameters {
    pub frequency_hz: f64,
    /// Minimum noise factor (linear, at least 1).
    pub fmin: f64,
    /// Optimum source reflection, referred to `reference_ohms`.
    pub gamma_opt: Complex64,
    /// Effective noise resistance, ohms.
    pub rn_ohms: f64,
    /// The reference `gamma_opt` is taken at: the option line's.
    pub reference_ohms: f64,
}

impl NoiseRecord {
    pub(crate) fn parameters(&self, version: Version, option_reference: f64) -> NoiseParameters {
        let rn_ohms = if version.major() < 2 {
            self.rn * option_reference
        } else {
            self.rn
        };
        NoiseParameters {
            frequency_hz: self.frequency_hz,
            fmin: 10.0_f64.powf(self.fmin_db / 10.0),
            gamma_opt: Complex64::from_polar(
                self.gamma_magnitude,
                self.gamma_angle_degrees.to_radians(),
            ),
            rn_ohms,
            reference_ohms: option_reference,
        }
    }
}

/// Check a noise block the way a simulator has to rely on it: increasing
/// frequencies starting inside the network band, Fmin ≥ 0 dB, Rn ≥ 0 and
/// |Γopt| ≤ 1. Each refusal names the line.
pub(crate) fn validate(records: &[NoiseRecord], last_network_hz: f64) -> Result<(), Error> {
    if let Some(first) = records.first()
        && first.frequency_hz > last_network_hz
    {
        return Err(format!(
            "Touchstone line {}: the first noise frequency is above the last network frequency",
            first.line
        )
        .into());
    }
    for pair in records.windows(2) {
        if pair[1].frequency_hz <= pair[0].frequency_hz {
            return Err(format!(
                "Touchstone line {}: noise frequencies must increase",
                pair[1].line
            )
            .into());
        }
    }
    for record in records {
        if record.fmin_db < 0.0 || record.rn < 0.0 || record.gamma_magnitude < 0.0 {
            return Err(format!(
                "Touchstone line {}: a noise record needs a minimum noise figure of at least 0 dB, a non-negative |Γopt| and a non-negative noise resistance",
                record.line
            )
            .into());
        }
        if record.gamma_magnitude > 1.0 + 1.0e-12 {
            return Err(format!(
                "Touchstone line {}: |Γopt| is {}, which no passive source realises",
                record.line, record.gamma_magnitude
            )
            .into());
        }
    }
    Ok(())
}
