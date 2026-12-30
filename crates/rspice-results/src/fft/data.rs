//! FFT Data Structures
//!
//! Core data types for FFT and spectrum analysis.

mod analysis;
mod cache;
mod chirp;
mod error;
mod fft_data;
mod normalization;
mod point;
mod record_fit;

pub use analysis::{HarmonicCoverage, SpectrumAnalysis, SpectrumMeasurement};
pub(crate) use chirp::{BlockTransform, transformed};
pub(crate) use error::MIN_FFT_DATA_SAMPLES;
pub use error::{
    FftAllocationStage, FftBuildError, SpectrumAnalysisAllocationStage, SpectrumAnalysisError,
};
pub use fft_data::{FftData, SpectrumTransform};
pub use normalization::SpectrumNormalization;
pub use point::FftPoint;
pub use record_fit::RecordFit;
