//! Spectrum normalization.
//!
//! How magnitudes are scaled — none, coherent gain, or power — which decides
//! whether a peak reads as its true amplitude.

/// Amplitude normalization used for FFT magnitudes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SpectrumNormalization {
    /// Frequency components represent peak amplitude.
    #[default]
    Peak,
    /// Frequency components represent RMS amplitude.
    Rms,
}

impl SpectrumNormalization {
    /// Stable UI order for the supported amplitude conventions.
    pub const fn all() -> &'static [Self] {
        &[Self::Peak, Self::Rms]
    }

    /// The unit the decibels of a spectrum are in, of a signal in `unit`:
    /// dBV for a voltage, decibels over one ampere for a current, and plain
    /// decibels for anything else.
    #[must_use]
    pub fn level_unit(self, unit: &str) -> &'static str {
        match (unit, self) {
            ("V", Self::Peak) => "dBV pk",
            ("V", Self::Rms) => "dBV rms",
            // Not "dBA": in every other instrument that prints it, dBA is an
            // A-weighted sound level. A current spectrum referenced to one
            // ampere has to say so.
            ("A", Self::Peak) => "dB re 1 A pk",
            ("A", Self::Rms) => "dB re 1 A rms",
            (_, Self::Peak) => "dB pk",
            (_, Self::Rms) => "dB rms",
        }
    }

    /// User-facing name for the amplitude convention.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Peak => "Peak amplitude",
            Self::Rms => "RMS amplitude",
        }
    }

    #[inline]
    pub(super) fn scale_from_peak(&self) -> f64 {
        match self {
            Self::Peak => 1.0,
            Self::Rms => std::f64::consts::FRAC_1_SQRT_2,
        }
    }

    #[inline]
    pub fn relative_scale(from: SpectrumNormalization, to: SpectrumNormalization) -> f64 {
        to.scale_from_peak() / from.scale_from_peak()
    }
}
