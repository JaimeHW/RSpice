//! A project file for another person, who has no results store beside it: every stored waveform
//! and event history is written as the samples it reads.
//!
//! The samples can be far longer than the rest of the file, so they are kept apart from it and the
//! file is read a piece at a time: it can be packed, shown to advance and stopped without ever
//! being in memory whole.

use std::borrow::Cow;
use std::cell::RefCell;
use std::io;
use std::ops::Range;

use rspice_results::waveform::SharedWaveformValues;
use serde::Serializer;

use super::stored_values::same_axis;

/// How many samples one piece has.
const AT_ONCE: usize = 1 << 14;
/// How long one piece of the rest is, in bytes.
const TEXT_AT_ONCE: usize = 1 << 20;

/// The waveforms a file has had so far.
struct Taken {
    /// What stands in the file in the place of a waveform's samples.
    mark: String,
    columns: Vec<SharedWaveformValues>,
    /// The x axes of the run being written, in order. The signals of a run share them, and each
    /// is written once.
    axes: Vec<SharedWaveformValues>,
}

thread_local! {
    static TAKEN: RefCell<Option<Taken>> = const { RefCell::new(None) };
}

pub struct TextWithSamples {
    text: String,
    /// The mark as it stands in the text, with its quotes.
    mark: String,
    columns: Vec<SharedWaveformValues>,
}

/// Some of the file.
pub enum Piece<'a> {
    Rest(&'a [u8]),
    /// Some samples of a waveform.
    Samples(&'a SharedWaveformValues, Range<usize>),
}

impl<'a> Piece<'a> {
    /// How many samples of a waveform it is.
    pub fn samples(&self) -> usize {
        match self {
            Self::Rest(_) => 0,
            Self::Samples(_, range) => range.len(),
        }
    }

    /// What stands in the file, or why its samples cannot be read. In a browser they can still
    /// be on their way ([`is_pending_read`]), and are there when it is asked again.
    ///
    /// [`is_pending_read`]: rspice_results::waveform::is_pending_read
    pub fn text(&self) -> Result<Cow<'a, [u8]>, String> {
        let (column, range) = match self {
            Self::Rest(text) => return Ok(Cow::Borrowed(text)),
            Self::Samples(column, range) => (column, range.clone()),
        };
        let start = range.start;
        let samples = column.read_range(range).map_err(|failure| failure.cause)?;
        if samples.iter().any(|sample| sample.is_infinite()) {
            return Err("infinite waveform sample".to_owned());
        }
        // A list of its own, which the next piece goes on with. An unavailable sample is null.
        let mut text = serde_json::to_vec(&samples).map_err(|error| error.to_string())?;
        text.pop();
        if start > 0 {
            text[0] = b',';
        }
        Ok(Cow::Owned(text))
    }
}

impl TextWithSamples {
    /// What `write` writes, with the samples of its waveforms.
    pub fn of(write: impl FnOnce(&mut Vec<u8>) -> io::Result<()>) -> io::Result<Self> {
        struct Restore(Option<Taken>);
        impl Drop for Restore {
            fn drop(&mut self) {
                TAKEN.set(self.0.take());
            }
        }
        // Nobody can have written this into the project.
        let mark = format!("samples {}", uuid::Uuid::new_v4());
        let restore = Restore(TAKEN.replace(Some(Taken {
            mark: mark.clone(),
            columns: Vec::new(),
            axes: Vec::new(),
        })));
        let mut text = Vec::new();
        write(&mut text)?;
        let columns = TAKEN.take().map_or_else(Vec::new, |taken| taken.columns);
        drop(restore);
        Ok(Self {
            text: String::from_utf8(text).map_err(io::Error::other)?,
            mark: format!("\"{mark}\""),
            columns,
        })
    }

    pub fn sample_count(&self) -> u64 {
        self.columns.iter().map(|column| column.len() as u64).sum()
    }

    /// The file from its start to its end.
    pub fn pieces(&self) -> impl Iterator<Item = Piece<'_>> {
        let between = self.text.split(self.mark.as_str());
        between.enumerate().flat_map(|(index, text)| {
            let text = text.as_bytes().chunks(TEXT_AT_ONCE).map(Piece::Rest);
            text.chain(self.columns.get(index).into_iter().flat_map(samples_of))
        })
    }
}

/// The samples of a waveform as a list.
fn samples_of(column: &SharedWaveformValues) -> impl Iterator<Item = Piece<'_>> {
    let starts = (0..column.len()).step_by(AT_ONCE);
    let samples =
        starts.map(|start| Piece::Samples(column, start..column.len().min(start + AT_ONCE)));
    let end: &[u8] = if column.is_empty() { b"[]" } else { b"]" };
    samples.chain(std::iter::once(Piece::Rest(end)))
}

/// Whether the file being written holds samples.
pub(super) fn holds_samples() -> bool {
    TAKEN.with_borrow(Option::is_some)
}

/// The next run has axes of its own.
pub(super) fn next_run() {
    TAKEN.with_borrow_mut(|taken| {
        if let Some(taken) = taken {
            taken.axes.clear();
        }
    });
}

/// Leaves the place of `values` in the file.
pub(super) fn serialize_column<S: Serializer>(
    values: &SharedWaveformValues,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mark = TAKEN.with_borrow_mut(|taken| {
        let taken = taken.as_mut()?;
        taken.columns.push(values.clone());
        Some(taken.mark.clone())
    });
    serializer.serialize_str(&mark.unwrap_or_default())
}

/// An x axis, or the place it has among those of its run that are written already.
pub(super) fn serialize_axis<S: Serializer>(
    values: &SharedWaveformValues,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let known = TAKEN.with_borrow_mut(|taken| {
        let axes = &mut taken.as_mut()?.axes;
        let known = axes.iter().position(|axis| same_axis(axis, values));
        if known.is_none() {
            axes.push(values.clone());
        }
        known
    });
    match known {
        Some(index) => serializer.serialize_u64(index as u64),
        None => serialize_column(values, serializer),
    }
}
