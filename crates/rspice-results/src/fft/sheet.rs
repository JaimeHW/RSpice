//! A spectrum as its sheet's settings ask for it: how it is taken from a
//! prepared record, and how it is drawn. A printed page asks the same
//! functions, so it shows the spectrum the sheet shows.

use thiserror::Error;

use super::data::{
    FftBuildError, FftData, SpectrumAnalysis, SpectrumAnalysisError, SpectrumMeasurement,
    SpectrumNormalization, SpectrumTransform,
};
use super::pipeline::{FftInputError, FftInputOptions, FftTimeWindow, Resampling};
use super::settings::{
    SpectrumAmplitude, SpectrumResampling, SpectrumSampling, SpectrumScale, SpectrumSettings,
};
use crate::plot_axis::padded_fit;

/// How many times the fundamental's frequency a linear axis runs to, so the
/// harmonics THD counts by default stand on it.
const FITTED_HARMONICS: f64 = 11.0;
/// The lowest level a fitted ordinate reaches down to, in decibels: numeric
/// noise under it says nothing of the signal.
const LEVEL_FLOOR_DB: f64 = -200.0;

/// Every bin in view is exactly zero: the record itself is a flat zero.
pub const ZERO_SIGNAL: &str = "The signal is zero \u{2014} its spectrum has no level to plot";
/// No level in view is a number, so there is no ordinate to rule.
pub const NO_FINITE_LEVEL: &str =
    "No level to plot \u{2014} the spectrum in this band is undefined";
/// The abscissa has no positive extent, so there is no spectrum to rule.
pub const NO_FREQUENCY_SPAN: &str =
    "No frequency span \u{2014} the transform produced no positive bin";

/// Typed failure from either FFT input preparation or spectrum construction.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum FftFailure {
    /// Raw transient evidence could not be prepared without alteration.
    #[error("{0}")]
    Input(#[from] FftInputError),
    /// A prepared uniform record could not be transformed safely.
    #[error("{0}")]
    Build(#[from] FftBuildError),
    /// A transformed record could not produce a complete trustworthy metric
    /// transaction.
    #[error("{0}")]
    Analysis(#[from] SpectrumAnalysisError),
    /// The asynchronous preparation worker stopped without returning either
    /// prepared input or a typed input failure.
    #[error("FFT preparation worker stopped before returning a result")]
    WorkerDisconnected,
}

impl SpectrumSettings {
    /// The amplitude the levels read.
    #[must_use]
    pub const fn normalization(&self) -> SpectrumNormalization {
        match self.amplitude {
            SpectrumAmplitude::Peak => SpectrumNormalization::Peak,
            SpectrumAmplitude::Rms => SpectrumNormalization::Rms,
        }
    }

    /// How the record is read off the signal.
    #[must_use]
    pub fn input_options(&self) -> FftInputOptions {
        let (samples, rate) = match self.sampling {
            SpectrumSampling::Auto => (None, None),
            SpectrumSampling::Count(count) => (Some(count), None),
            SpectrumSampling::Rate(rate) => (None, Some(rate)),
        };
        let transform = self.transform();
        FftInputOptions::default()
            .with_time_window(
                self.record
                    .map(|(start, stop)| FftTimeWindow::new(start, stop)),
            )
            .with_target_samples(samples)
            .with_target_rate(rate)
            .with_resampling(match self.resampling {
                SpectrumResampling::Interpolate => Resampling::Linear,
                SpectrumResampling::SampleAndHold => Resampling::SampleAndHold,
            })
            .with_transform(transform.averages, transform.padding)
    }

    /// How the record is transformed.
    #[must_use]
    pub fn transform(&self) -> SpectrumTransform {
        SpectrumTransform {
            window: self.window_function(),
            normalization: self.normalization(),
            padding: self.padding.max(1) as usize,
            averages: self.averages.max(1) as usize,
        }
    }

    /// What the figures are measured over.
    #[must_use]
    pub const fn measurement(&self) -> SpectrumMeasurement {
        SpectrumMeasurement {
            harmonics: self.harmonics,
            signal_bins: self.signal_bins,
            fundamental: self.fundamental,
            band: self.band,
        }
    }

    /// The spectrum of the prepared record `samples` of the signal `name`,
    /// and its figures.
    pub fn spectrum(
        &self,
        name: &str,
        samples: &[f64],
        sample_rate: f64,
    ) -> Result<(FftData, SpectrumAnalysis), FftFailure> {
        let transform = self.transform();
        let measurement = self.measurement();
        let data = FftData::from_record(name, samples, sample_rate, &transform)?;
        // Padding only draws the spectrum on a finer grid: between the
        // record's own bins a coherent tone's window sidelobes show, which
        // are not noise. The figures are measured on the record's own grid.
        let analysis = if transform.padding == 1 {
            SpectrumAnalysis::measure(&data, &measurement)?
        } else {
            let own_grid = SpectrumTransform {
                padding: 1,
                ..transform
            };
            let record = FftData::from_record(name, samples, sample_rate, &own_grid)?;
            SpectrumAnalysis::measure(&record, &measurement)?
        };
        Ok((data, analysis))
    }

    /// The frequencies shown until the reader zooms: from zero through the
    /// first harmonics where the fundamental is known, or every bin above DC
    /// on a logarithmic axis. `None` where no bin stands above DC.
    #[must_use]
    pub fn fitted_span(
        log_frequency: bool,
        frequency: &[f64],
        fundamental: Option<f64>,
    ) -> Option<(f64, f64)> {
        let last = *frequency.last()?;
        let end = match fundamental {
            Some(fundamental) if fundamental > 0.0 && !log_frequency => {
                (fundamental * FITTED_HARMONICS).min(last)
            }
            _ => last,
        };
        let start = if log_frequency {
            frequency.get(1).copied().unwrap_or(end / 2.0)
        } else {
            0.0
        };
        (end > 0.0).then_some((start, end))
    }
}

/// The bandwidth of one bin's noise, where the spectrum has one.
#[must_use]
pub fn noise_bandwidth(data: &FftData) -> Option<f64> {
    let bandwidth = data.resolution_bandwidth();
    (bandwidth.is_finite() && bandwidth > 0.0).then_some(bandwidth)
}

impl SpectrumScale {
    /// One bin's level in this scale: dB of the unit, the magnitude itself,
    /// or the power spectral density in dB of the unit per root hertz, an rms
    /// density whatever the amplitude convention, over the window's noise
    /// bandwidth.
    #[must_use]
    pub fn level(
        self,
        magnitude: f64,
        normalization: SpectrumNormalization,
        noise_bandwidth: Option<f64>,
    ) -> f64 {
        match self {
            Self::Magnitude => magnitude,
            Self::Db => 20.0 * magnitude.log10(),
            Self::Psd => {
                let rms = match normalization {
                    SpectrumNormalization::Peak => magnitude * std::f64::consts::FRAC_1_SQRT_2,
                    SpectrumNormalization::Rms => magnitude,
                };
                noise_bandwidth.map_or(f64::NAN, |bandwidth| {
                    20.0 * rms.log10() - 10.0 * bandwidth.log10()
                })
            }
        }
    }

    /// The unit the levels of a source in `unit` are drawn in.
    #[must_use]
    pub fn unit(self, unit: &str, normalization: SpectrumNormalization) -> &str {
        match (self, unit) {
            (Self::Db, _) => normalization.level_unit(unit),
            (Self::Magnitude, unit) => unit,
            (Self::Psd, "V") => "dBV/\u{221a}Hz",
            (Self::Psd, "A") => "dB re 1 A/\u{221a}Hz",
            (Self::Psd, _) => "dB/\u{221a}Hz",
        }
    }

    /// The range the ordinate takes around levels from `lo` to `hi`: a
    /// magnitude stands on zero, a level takes a plot's headroom.
    #[must_use]
    pub fn fitted_levels(self, (lo, hi): (f64, f64)) -> (f64, f64) {
        match self {
            Self::Magnitude => (0.0, padded_fit((0.0, hi)).1),
            Self::Db | Self::Psd => padded_fit((lo.max(LEVEL_FLOOR_DB), hi)),
        }
    }

    /// Whether levels whose finite ones run from `extremes` have anything to
    /// draw, else why not. A magnitude of zero is finite, and has no level to
    /// plot all the same.
    pub fn drawable(
        self,
        extremes: Option<(f64, f64)>,
        levels: &[f64],
    ) -> Result<(f64, f64), &'static str> {
        extremes
            .filter(|&(_, hi)| self != Self::Magnitude || hi > 0.0)
            .ok_or_else(|| {
                let silent = levels
                    .iter()
                    .all(|level| *level == f64::NEG_INFINITY || *level == 0.0);
                if silent { ZERO_SIGNAL } else { NO_FINITE_LEVEL }
            })
    }
}
