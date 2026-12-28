//! A table on its way to its file: made a row at a time, never held whole.

use std::io::Write;

use super::StackDelimiter;
use crate::table::{TsvConversionError, sectioned_csv_to_tsv};

/// The text held before it is written on.
const HELD_BYTES: usize = 64 * 1024;

/// Why a table was not written.
#[derive(Debug)]
pub enum ResultTableError {
    /// What the table lists could not be read from its results store.
    Unreadable(String),
    /// The rows could not be written with tabs between their cells.
    Tsv(TsvConversionError),
    /// The destination refused a write.
    Write(std::io::Error),
}

impl std::fmt::Display for ResultTableError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(reason) => f.write_str(reason),
            Self::Tsv(error) => error.fmt(f),
            Self::Write(error) => write!(f, "the table could not be written: {error}"),
        }
    }
}

impl std::error::Error for ResultTableError {}

/// Write the CSV document `csv`, whole or some of its rows, to `out` with its cells separated
/// by `delimiter`: every row its own width, the blank lines between two sections kept.
pub fn write_table_text(
    csv: &str,
    delimiter: StackDelimiter,
    out: &mut dyn Write,
) -> Result<(), ResultTableError> {
    let written = match delimiter {
        StackDelimiter::Comma => out.write_all(csv.as_bytes()),
        StackDelimiter::Tab => {
            let tsv = sectioned_csv_to_tsv(csv).map_err(ResultTableError::Tsv)?;
            out.write_all(tsv.as_bytes())
        }
    };
    written.map_err(ResultTableError::Write)
}

/// CSV rows taken as they are made and written on, a block of whole rows at a time.
pub(super) struct TableSink<'a> {
    out: &'a mut dyn Write,
    delimiter: StackDelimiter,
    held: String,
}

impl<'a> TableSink<'a> {
    pub(super) fn new(out: &'a mut dyn Write, delimiter: StackDelimiter) -> Self {
        Self {
            out,
            delimiter,
            held: String::with_capacity(HELD_BYTES),
        }
    }

    /// Take `rows`, whole rows with their line ends.
    pub(super) fn rows(&mut self, rows: &str) -> Result<(), ResultTableError> {
        self.held.push_str(rows);
        if self.held.len() < HELD_BYTES {
            return Ok(());
        }
        self.finish()
    }

    /// Write what is still held.
    pub(super) fn finish(&mut self) -> Result<(), ResultTableError> {
        write_table_text(&self.held, self.delimiter, self.out)?;
        self.held.clear();
        Ok(())
    }
}
