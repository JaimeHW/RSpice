//! Waveform I/O
//!
//! Read and write waveform data in explicitly qualified formats.
//!
//! # Supported Formats
//!
//! - CSV and TSV export
//! - Touchstone v1/v2 S-parameter (`.sNp`) import and export

#![allow(clippy::needless_range_loop, clippy::type_complexity)]

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const MAX_TOUCHSTONE_PORTS: usize = 64;

#[cfg(feature = "result-waveform")]
pub mod result;
mod touchstone_noise;
mod touchstone_reader;
mod types;
mod writer;

pub use touchstone_reader::{read_touchstone_bytes, read_touchstone_bytes_with_limit};
pub use types::{
    SignalType, UnsupportedWaveformDomain, WaveformDataset, WaveformDomain, WaveformFormat,
    WaveformSignal,
};
pub use writer::{WaveformWriteError, WaveformWriter};

/// A Touchstone validation or decoding failure, with parser causes retained.
pub use rspice_touchstone::Error as TouchstoneError;
