//! Portable engineering-data codecs.

#[cfg(feature = "columnar")]
pub mod columnar;
pub mod csv_sheet;
pub mod delimited;
#[cfg(feature = "result-digital")]
pub mod digital;
pub mod fst;
#[cfg(feature = "hdf5")]
pub mod hdf5;
pub mod hspice;
#[cfg(feature = "project-results")]
pub mod kept_trials;
pub mod matlab;
#[cfg(feature = "monte-carlo-checkpoint")]
pub mod monte_carlo_checkpoint;
#[cfg(feature = "native-bundle")]
pub mod native_bundle;
pub mod numeric;
pub mod numpy;
#[cfg(feature = "project-results")]
pub mod project_results;
pub mod psf;
#[cfg(feature = "result-csv")]
pub mod result_csv;
#[cfg(all(feature = "result-waveform", feature = "fst"))]
pub mod result_import;
#[cfg(feature = "spice-raw")]
pub mod spice_raw;
pub mod table;
#[cfg(feature = "table-schema")]
pub mod table_schema;
#[cfg(feature = "result-vcd")]
pub mod vcd;
pub mod waveform_io;
#[cfg(feature = "xlsx")]
pub mod xlsx;
pub mod zip;

pub use waveform_io::{
    SignalType, TouchstoneError, UnsupportedWaveformDomain, WaveformDataset, WaveformDomain,
    WaveformFormat, WaveformSignal, WaveformWriteError, WaveformWriter, read_touchstone_bytes,
    read_touchstone_bytes_with_limit,
};
