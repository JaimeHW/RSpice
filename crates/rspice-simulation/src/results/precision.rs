//! A result kept in single precision: what `.OPTIONS SAVEPRECISION=SINGLE` asks of every
//! analysis a run keeps, as Spectre's `psfbinf` does.
//!
//! Each value a waveform or spectrum holds in memory is rounded to the nearest single-precision
//! float, so the results store writes it at half the width and every reader (a plot, a reopened
//! project, a rawfile) reads the rounded value. The axes (time, frequency, a sweep's values) stay
//! double, and so does a transient's series the store already holds: its sink rounded each value
//! as it wrote it.
//!
//! The quasi-periodic analyses and the loop-gain analysis stay double: their curves are views of
//! evidence the project keeps whole, and their saved outputs are checked against that evidence.

use std::collections::HashMap;

use super::SimulationResult;
use crate::results::SampledWaveform;

impl SimulationResult {
    /// Round every value this result holds in a waveform or spectrum to single precision.
    pub fn keep_in_single_precision(&mut self) {
        match self {
            Self::DcSweep { waveforms, .. }
            | Self::Transient { waveforms, .. }
            | Self::Ac { waveforms, .. }
            | Self::Pstb { waveforms, .. }
            | Self::HarmonicBalance { waveforms, .. }
            | Self::Parametric { waveforms, .. }
            | Self::Corner { waveforms, .. }
            | Self::Optimization { waveforms, .. } => keep_waveforms(waveforms),
            Self::Noise {
                output_noise,
                input_noise,
                contributors,
                ..
            } => {
                keep_values(output_noise);
                input_noise
                    .iter_mut()
                    .for_each(|values| keep_values(values));
                contributors
                    .values_mut()
                    .for_each(|values| keep_values(values));
            }
            Self::DcOp(_)
            | Self::Qpac { .. }
            | Self::Stb { .. }
            | Self::Qpnoise { .. }
            | Self::Qpxf { .. }
            | Self::Qpss { .. }
            | Self::PoleZero { .. }
            | Self::DcMismatch { .. }
            | Self::AcMismatch { .. }
            | Self::SensitivityStudy { .. }
            | Self::TransferFunction { .. }
            | Self::MonteCarlo { .. }
            | Self::Fft { .. }
            | Self::MeasurementsOnly { .. } => {}
        }
    }
}

fn keep_waveforms(waveforms: &mut HashMap<String, SampledWaveform>) {
    for waveform in waveforms.values_mut() {
        if !waveform.y_values.is_stored() {
            keep_values(waveform.y_values.make_mut());
        }
        if let Some(imag) = &mut waveform.y_imag {
            keep_values(imag);
        }
    }
}

fn keep_values(values: &mut [f64]) {
    for value in values {
        *value = single(*value);
    }
}

/// `value` rounded to the nearest single-precision float.
#[must_use]
pub(crate) fn single(value: f64) -> f64 {
    f64::from(value as f32)
}

/// Whether `value` is a single-precision float: one a result kept in single precision holds.
#[must_use]
pub(crate) fn holds_single(value: f64) -> bool {
    value.is_nan() || single(value).to_bits() == value.to_bits()
}
