//! Waveform expression values, evaluation, and mathematical functions.
//!
//! Expression syntax, typed evaluation and mathematical functions live here.
//! Callers supply their numeric literal policy and bind live waveforms.

pub mod ast;
pub mod catalogue;
mod complex_functions;
mod complex_ops;
#[cfg(feature = "engine-evidence")]
pub mod datasets;
pub mod domain;
pub mod evaluator;
mod frequency_measures;
pub mod functions;
mod jitter;
// A kept name is read by the typed reader, which comes with it.
#[cfg(feature = "engine-evidence")]
pub mod kept;
mod levels;
mod measures;
mod network_functions;
pub mod parser;
pub mod pointwise;
#[cfg(test)]
mod regression;
pub mod retained;
mod series;
// The names are read back by the deck numeric reader, which comes with it.
#[cfg(feature = "engine-evidence")]
pub mod signal_name;
// The spectral scalars run the FFT pipeline, which only engine evidence builds.
#[cfg(feature = "engine-evidence")]
mod spectral;
#[cfg(feature = "engine-evidence")]
pub mod spice_parser;
mod statistics;
mod time_measures;
pub use time_measures::period_of_interval;
#[cfg(feature = "engine-evidence")]
pub mod typed_parser;
pub mod value;

use crate::interpolation;
