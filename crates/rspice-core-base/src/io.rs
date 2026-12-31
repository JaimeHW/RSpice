//! Waveform file formats: reading and writing SPICE RAW, VCD, HDF5 and WAV.
//!
//! Reading and writing the same format used to sit in two unrelated places —
//! the reader under `compat` (as a foreign-simulator shim) and the writers
//! under `analysis::output`. They are one concern, so they live together here.
//!
//! The RAW modules remain leaf components: [`raw_export`] has no in-crate
//! dependencies. [`vcd`] carries the event-driven half — irregular four-state
//! timelines rather than a sampled table — and needs only [`crate::resource`]
//! for its read limits. [`xyce_prn`] deliberately consumes the typed `.PRINT` layout
//! and simulation output policy retained by `netlist`, but no format
//! module reaches for a circuit or analysis-result type. Callers still provide
//! names and columns of [`crate::Value`], keeping serialization independent of
//! solver internals.
//!
//! [`hdf5`] is the third leaf: the one HDF5 writer in the product. Its layout
//! is what the CLI publishes and what the GUI's own HDF5 reader expects, so it
//! is stated once here rather than agreed between two encoders.
//!
//! [`wav`] is LTspice's PCM `.wav` layout: the file `.WAVE` writes and a
//! `wavefile=` source reads, one codec for both directions.
//!
//! [`deck_file`] is where a file a deck's card names may go: under the
//! deck's own folder, never outside it.
//!
//! Waveform *compression* is not here. `TransientResultCompressed` is a shape
//! of transient result rather than a file format, so it lives beside the
//! uncompressed one in `engine`.

pub mod deck_file;
pub mod hdf5;
pub mod json;
pub mod ltspice_raw;
pub mod raw_export;
pub mod vcd;
pub mod wav;
pub mod xyce_prn;

/// Whether converting validated decimal text erased a nonzero mantissa.
/// This is not a syntax validator. Apply any multiplicative unit conversion
/// first; an affine conversion can legitimately map a nonzero value to zero.
pub fn decimal_underflowed(spelling: &str, value: f64) -> bool {
    value == 0.0
        && spelling
            .split(['e', 'E'])
            .next()
            .is_some_and(|mantissa| mantissa.bytes().any(|digit| matches!(digit, b'1'..=b'9')))
}

pub use hdf5::{
    HDF5_SCHEMA_VERSION, HDF5_SIMULATOR, Hdf5Attribute, Hdf5Column, Hdf5Coordinate, Hdf5Document,
    Hdf5Error, Hdf5Group, Hdf5StreamError, Hdf5Table, Hdf5Values, write_hdf5, write_hdf5_streamed,
};
pub use ltspice_raw::{
    RawFile, RawFileHeader, RawParseError, RawWaveform, RawWaveformData, parse_raw_file,
    parse_raw_file_with_limits, parse_raw_plots_bytes_with_limits, parse_raw_reader,
    parse_raw_reader_with_limits,
};
pub use raw_export::{
    RawBusTimeline, RawEventKind, RawEventTimeline, RawExporter, RawFormat, RawVariable,
    VariableType, write_bus_plots, write_event_plot_streamed, write_event_plots,
};
pub use vcd::{
    VCD_WRITER_VERSION, VcdBit, VcdChange, VcdDocument, VcdDumpOff, VcdError, VcdMagnitude,
    VcdSignal, VcdSignalKind, VcdTimeUnit, VcdTimescale, VcdValue, VcdVariable,
    parse_vcd_bytes_with_end_tick, parse_vcd_bytes_with_limits, parse_vcd_reader_with_limits,
    write_vcd, write_vcd_streamed,
};
pub use xyce_prn::{
    XycePrnError, XycePrnFooter, XycePrnLayout, XycePrnLimits, XycePrnScientificStyle,
    XycePrnTable, format_xyce_prn_scientific, serialize_legacy_compact_prn_for_comparison,
    serialize_xyce_prn_sequence,
};

// `ltspice_raw` also names a `RawVariable`: the descriptor parsed out of a
// file's header, as opposed to the one handed to the exporter on the way out.
// Only one of the two can hold the short name here, so the reader's stays at
// `io::ltspice_raw::RawVariable`. The types are not interchangeable and the
// longer path says so.
