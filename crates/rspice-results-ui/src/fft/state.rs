//! FFT Viewer State Management
//!
//! Viewer state for FFT/spectrum display.

use super::data::{
    FftBuildError, FftData, SpectrumAnalysis, SpectrumAnalysisError, SpectrumNormalization,
};
use super::pipeline::{FftInputError, Resampling};
use super::window::{KaiserBeta, WindowFunction};
use rspice_results::fft::settings::{SpectrumBand, SpectrumScale};
use std::sync::Arc;
use thiserror::Error;

mod data_ops;
mod settings;
mod view;

pub use rspice_results::fft::InputFidelity;
const DEFAULT_MANUAL_SAMPLE_COUNT: usize = 4096;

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

#[derive(Debug, Clone)]
pub struct FftSourceCache {
    pub name: String,
    /// The unit the source is in; empty where nothing states one.
    pub unit: String,
    pub samples: Arc<Vec<f64>>,
    pub sample_rate: f64,
    /// The record the samples were taken over, `[start, stop)` in seconds.
    pub record: (f64, f64),
    /// The record's mean, taken out before the transform.
    pub dc_level: f64,
}

// =============================================================================
// FFT State
// =============================================================================

/// Complete FFT viewer state
#[derive(Debug, Clone)]
pub struct FftState {
    /// FFT data
    pub data: Option<FftData>,
    /// Analysis results
    pub analysis: Option<SpectrumAnalysis>,
    /// Cached source used to derive current FFT data.
    pub source_cache: Option<FftSourceCache>,
    /// Most recent typed preparation or construction failure.
    pub last_error: Option<FftFailure>,
    /// The trace the spectrum was prepared from.
    pub selected_source: Option<String>,
    /// The trace or expression the reader chose to transform.
    pub source_choice: Option<String>,
    /// The first voltage plotted, transformed when the reader chose none.
    pub default_source: Option<String>,
    /// A source the reader chose outside the sheet, from a trace's menu,
    /// which the sheet's view has not kept yet.
    pub unkept_choice: Option<String>,
    /// Amplitude normalization mode for FFT magnitudes.
    pub normalization: SpectrumNormalization,
    /// Window function
    pub window: WindowFunction,
    /// Input preparation fidelity policy.
    pub input_fidelity: InputFidelity,
    /// Auto-select full source time range for FFT.
    pub time_window_auto: bool,
    /// Manual FFT time-window start.
    pub time_window_start: f64,
    /// Manual FFT time-window end.
    pub time_window_end: f64,
    /// Auto-select FFT sample count from source fidelity policy.
    pub sample_count_auto: bool,
    /// Manual FFT sample count target.
    pub sample_count: usize,
    /// Number of harmonics to analyze
    pub num_harmonics: usize,
    /// The Kaiser window's β, kept while another window is chosen.
    pub kaiser_beta: KaiserBeta,
    /// The rate the record is sampled at, when the reader set a rate rather
    /// than a count.
    pub sample_rate: Option<f64>,
    /// How samples off the record's own steps are made.
    pub resampling: Resampling,
    /// The transform's length over the record's.
    pub padding: u32,
    /// The equal records whose powers are averaged.
    pub averages: u32,
    /// The bins either side of a tone claimed for it; `None` is the window's
    /// main lobe.
    pub signal_bins: Option<usize>,
    /// The fundamental the reader named, in hertz; `None` is the largest
    /// tone.
    pub fundamental: Option<f64>,
    /// The band the figures are measured over.
    pub band: SpectrumBand,
    /// What the spectrum's ordinate draws.
    pub scale: SpectrumScale,
    /// Frequency on a logarithmic axis.
    pub log_frequency: bool,
    /// Phase drawn under the level.
    pub phase: bool,
    /// Runtime spectrum revision for display caches.
    spectrum_revision: u64,
}

impl Default for FftState {
    fn default() -> Self {
        Self {
            data: None,
            analysis: None,
            source_cache: None,
            last_error: None,
            selected_source: None,
            source_choice: None,
            default_source: None,
            unkept_choice: None,
            normalization: SpectrumNormalization::Rms,
            window: WindowFunction::Hanning,
            input_fidelity: InputFidelity::Reference,
            time_window_auto: true,
            time_window_start: 0.0,
            time_window_end: 0.0,
            sample_count_auto: true,
            sample_count: DEFAULT_MANUAL_SAMPLE_COUNT,
            num_harmonics: 10,
            kaiser_beta: KaiserBeta::DEFAULT,
            sample_rate: None,
            resampling: Resampling::Linear,
            padding: 1,
            averages: 1,
            signal_bins: None,
            fundamental: None,
            band: SpectrumBand::WHOLE,
            scale: SpectrumScale::Db,
            log_frequency: false,
            phase: false,
            spectrum_revision: 0,
        }
    }
}
