//! The samples of a waveform whose coordinate lies in a range.

use std::ops::Range;
use std::sync::Arc;

use super::values::{ColumnSource, StoredWindow, WaveformValues, WindowLead};
use super::{BLOCK_SAMPLES, RetainedWaveform};

/// The rows of an axis with a value in a range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowsWithin {
    /// Rows one after the other: a window of every column beside the axis.
    Window(Range<usize>),
    /// Rows apart from each other, as an axis that turns back leaves them.
    Picked(Vec<usize>),
}

impl RowsWithin {
    /// The rows of `x` from `low` to `high`, both included. An axis its run
    /// checked as ascending is bisected; any other is read a block at a time.
    ///
    /// # Errors
    /// Why `x` could not be read.
    pub fn of(x: &WaveformValues, (low, high): (f64, f64)) -> Result<Self, String> {
        if x.is_ascending_axis() {
            let start = x.partition_point(|value| value < low);
            let end = x.partition_point(|value| value <= high);
            return match x.read_failure() {
                Some(failure) => Err(failure.to_string()),
                None => Ok(Self::Window(start..end.max(start))),
            };
        }
        let mut found: Option<Range<usize>> = None;
        let mut picked = Vec::new();
        let mut first = 0;
        for block in x.blocks(..) {
            let block = block.map_err(|failure| failure.to_string())?;
            for (offset, value) in block.iter().enumerate() {
                if !(low..=high).contains(value) {
                    continue;
                }
                let row = first + offset;
                match &mut found {
                    _ if !picked.is_empty() => picked.push(row),
                    Some(rows) if rows.end == row => rows.end = row + 1,
                    Some(rows) => {
                        picked.extend(rows.clone());
                        picked.push(row);
                    }
                    None => found = Some(row..row + 1),
                }
            }
            first += block.len();
        }
        Ok(if picked.is_empty() {
            Self::Window(found.unwrap_or(0..0))
        } else {
            Self::Picked(picked)
        })
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Window(rows) => rows.len(),
            Self::Picked(rows) => rows.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// These rows of `values`: a window of them, read when it is, or the rows
    /// apart copied out.
    ///
    /// # Errors
    /// When `values` holds fewer rows, or rows apart could not be read.
    pub fn cut(&self, values: &WaveformValues) -> Result<WaveformValues, String> {
        match self {
            Self::Window(rows) if rows.is_empty() => Ok(Vec::new().into()),
            Self::Window(rows) => window(values, rows.clone()),
            Self::Picked(rows) => {
                if rows.last().is_some_and(|last| *last >= values.len()) {
                    return Err("a signal holds fewer samples than its axis".to_owned());
                }
                let samples = values.gather(rows);
                match values.read_failure() {
                    Some(failure) => Err(failure.to_string()),
                    None => Ok(samples.into()),
                }
            }
        }
    }
}

impl RetainedWaveform {
    /// Keep only `rows` of the samples, their coordinate being `x`.
    ///
    /// # Errors
    /// What [`RowsWithin::cut`] refuses.
    pub fn keep_rows(&mut self, rows: &RowsWithin, x: WaveformValues) -> Result<(), String> {
        let named = |error| format!("'{}': {error}", self.name);
        let y = rows.cut(&self.y).map_err(named)?;
        if let Some(complex) = &mut self.complex {
            complex.real = rows.cut(&complex.real)?;
            complex.imag = rows.cut(&complex.imag)?;
        }
        (self.x, self.y) = (x, y);
        Ok(())
    }
}

/// Samples `rows` of `values` without reading or copying them.
fn window(values: &WaveformValues, rows: Range<usize>) -> Result<WaveformValues, String> {
    let Some((source, held)) = values.stored_window() else {
        return WaveformValues::stored(
            Arc::new(HeldColumnSource(values.clone())),
            StoredWindow {
                first: rows.start as u64,
                rows: rows.len() as u64,
                lead: WindowLead::None,
            },
        );
    };
    // A window's lead is its sample 0, before the first of its rows.
    let lead = usize::from(!matches!(held.lead, WindowLead::None));
    let window = if rows.start < lead {
        StoredWindow {
            rows: (rows.end - lead) as u64,
            ..held
        }
    } else {
        StoredWindow {
            first: held.first + (rows.start - lead) as u64,
            rows: rows.len() as u64,
            lead: WindowLead::None,
        }
    };
    WaveformValues::stored(Arc::clone(source), window)
}

/// Samples held in memory, as a column a window can be taken of.
struct HeldColumnSource(WaveformValues);

impl ColumnSource for HeldColumnSource {
    fn name(&self) -> &str {
        "a signal"
    }

    fn store(&self) -> String {
        "memory".to_owned()
    }

    fn rows(&self) -> u64 {
        self.0.len() as u64
    }

    fn read(&self, first: u64, out: &mut [f64]) -> Result<(), String> {
        let first = first as usize;
        for (block, out) in out.chunks_mut(BLOCK_SAMPLES).enumerate() {
            let start = first + block * BLOCK_SAMPLES;
            let samples = self
                .0
                .read_range(start..start + out.len())
                .map_err(|failure| failure.to_string())?;
            out.copy_from_slice(&samples);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows in a range are one window of an axis that rises, falls or
    /// repeats a value, and rows apart of one that turns back; each column is
    /// cut to them, and a window is cut again.
    #[test]
    fn the_rows_in_a_range_are_cut_out_of_every_column() {
        let cut = |x: Vec<f64>, range| {
            let y: Vec<f64> = (0..x.len()).map(|row| row as f64).collect();
            let x = WaveformValues::from(x);
            let rows = RowsWithin::of(&x, range).expect("the axis is in memory");
            let y = rows.cut(&y.into()).expect("as many values");
            (rows, y.samples(..).collect::<Vec<_>>())
        };
        let rising = vec![0.0, 1.0, 2.0, 2.0, 3.0, 4.0];
        assert_eq!(
            cut(rising.clone(), (1.0, 2.5)),
            (RowsWithin::Window(1..4), vec![1.0, 2.0, 3.0])
        );
        let falling: Vec<f64> = rising.iter().rev().copied().collect();
        assert_eq!(cut(falling, (3.0, 9.0)).1, [0.0, 1.0]);
        let turning = vec![0.0, 1.0, 2.0, 1.0, 0.0, 1.0];
        assert_eq!(
            cut(turning, (0.5, 1.5)),
            (RowsWithin::Picked(vec![1, 3, 5]), vec![1.0, 3.0, 5.0])
        );
        assert!(cut(rising.clone(), (5.0, 6.0)).0.is_empty());

        let once = window(&rising.into(), 1..5).expect("inside");
        let twice = window(&once, 1..3).expect("inside");
        assert_eq!(twice.samples(..).collect::<Vec<_>>(), [2.0, 2.0]);
    }
}
