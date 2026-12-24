//! A segment's chunks read on several threads at once.
//!
//! A run's outputs read its store back whole. Decoding the chunks is most of that work, and no
//! chunk needs another, so they are decoded side by side and used in order.

use std::io::Write;
use std::ops::Range;

use rayon::prelude::*;
use rspice_results_store::{HeldChunk, SegmentIo, SegmentReader};

use super::Column;

/// How many chunks are decoded at once, while as many before them are used. Each more holds two
/// more chunks in memory.
const AHEAD: usize = 4;
/// The bytes of rows laid out at once, but for a chunk that is larger by itself: twice
/// [`AHEAD`] chunks of the 8 MiB one reaches while its rows are no wider than 4,096 values.
const LAID_OUT: usize = 2 * AHEAD * (8 << 20);

/// What `find` finds in each of up to `workers` ranges that `chunks` chunks are split into, in
/// the ranges' order.
pub(super) fn in_ranges<T: Send>(
    workers: usize,
    chunks: usize,
    find: impl Fn(Range<usize>) -> T + Sync,
) -> Vec<T> {
    let each = chunks.div_ceil(workers.max(1)).max(1);
    let starts: Vec<_> = (0..chunks).step_by(each).collect();
    let find = |start| find(start..(start + each).min(chunks));
    match starts.len() {
        0 | 1 => starts.into_iter().map(find).collect(),
        _ => starts.into_par_iter().map(find).collect(),
    }
}

/// Hand each of `chunks` in order to `take`, on this thread, as `read` read it on one of up to
/// `workers` threads. `take` stops the reading with an error or by answering false.
pub(super) fn read_ahead<T: Default + Send, E>(
    workers: usize,
    chunks: Range<usize>,
    read: impl Fn(usize, &mut T) + Sync,
    mut take: impl FnMut(usize, &mut T) -> Result<bool, E>,
) -> Result<(), E> {
    let width = AHEAD.min(workers).min(chunks.len());
    if width <= 1 {
        let mut room = T::default();
        for chunk in chunks {
            read(chunk, &mut room);
            if !take(chunk, &mut room)? {
                break;
            }
        }
        return Ok(());
    }
    let read_batch = |batch: &mut [T], from: usize| {
        (batch.par_iter_mut().zip(from..chunks.end)).for_each(|(room, chunk)| read(chunk, room));
    };
    let rooms = || (0..width).map(|_| T::default()).collect::<Vec<_>>();
    let (mut ready, mut next) = (rooms(), rooms());
    read_batch(&mut ready, chunks.start);
    for from in chunks.clone().step_by(width) {
        let taken = rayon::in_place_scope(|scope| {
            if from + width < chunks.end {
                scope.spawn(|_| read_batch(&mut next, from + width));
            }
            for (room, chunk) in ready.iter_mut().zip(from..chunks.end) {
                if !take(chunk, room)? {
                    return Ok(false);
                }
            }
            Ok(true)
        })?;
        if !taken {
            break;
        }
        std::mem::swap(&mut ready, &mut next);
    }
    Ok(())
}

/// The rows of an output whose every column is one of the store's.
pub(super) struct RowBlocks<'a, I: SegmentIo> {
    reader: &'a SegmentReader<I>,
    spans: &'a [(u64, usize)],
    slots: Vec<usize>,
    rows: Range<u64>,
}

/// The rows of one chunk as a binary table holds them.
#[derive(Default)]
struct Block {
    held: HeldChunk,
    bytes: Vec<u8>,
    values: Vec<f64>,
    rows: usize,
    finite: bool,
    readable: bool,
}

impl<'a, I: SegmentIo + Sync> RowBlocks<'a, I> {
    /// `count` rows from `first` on, or None when a column of `columns` is not the store's.
    pub(super) fn new(
        reader: &'a SegmentReader<I>,
        spans: &'a [(u64, usize)],
        columns: &[Column],
        (first, count): (u64, usize),
    ) -> Option<Self> {
        let slots = columns.iter().map(|column| match column {
            Column::Slot(slot) => Some(*slot),
            _ => None,
        });
        Some(Self {
            reader,
            spans,
            slots: slots.collect::<Option<_>>()?,
            rows: first..first + count as u64,
        })
    }

    /// Write the rows, each its time and then its columns as little-endian doubles, up to the
    /// first chunk that cannot be read. The answer is how many were written and whether every
    /// value of theirs is finite.
    pub(super) fn write(
        &self,
        workers: usize,
        writer: &mut dyn Write,
    ) -> std::io::Result<(usize, bool)> {
        let before = |row: u64| {
            self.spans
                .partition_point(|&(start, rows)| start + rows as u64 <= row)
        };
        let chunks = match self.rows.end.checked_sub(1) {
            Some(last) if !self.rows.is_empty() => {
                before(self.rows.start)..(before(last) + 1).min(self.spans.len())
            }
            _ => 0..0,
        };
        let widest = (self.spans[chunks.clone()].iter())
            .map(|&(_, rows)| rows)
            .max();
        let bytes = widest.unwrap_or(0) * (1 + self.slots.len()) * size_of::<f64>();
        let workers = workers.min(LAID_OUT / (2 * bytes.max(1)));
        let (mut written, mut finite) = (0, true);
        let read = |chunk, block: &mut Block| self.read(chunk, block);
        read_ahead(workers, chunks, read, |_, block| {
            if block.readable {
                writer.write_all(&block.bytes)?;
                written += block.rows;
                finite &= block.finite;
            }
            Ok::<_, std::io::Error>(block.readable)
        })?;
        Ok((written, finite))
    }

    fn read(&self, chunk: usize, block: &mut Block) {
        let (start, rows) = self.spans[chunk];
        let from = self.rows.start.saturating_sub(start) as usize;
        let to = (rows as u64).min(self.rows.end - start) as usize;
        let width = size_of::<f64>();
        let row_len = width * (1 + self.slots.len());
        block.rows = to - from;
        block.bytes.resize(block.rows * row_len, 0);
        block.finite = true;
        // A chunk most of whose columns are wanted is read from the file at once.
        let whole = 2 * self.slots.len() >= self.reader.slots();
        block.readable = !whole || self.reader.hold_chunk(chunk, &mut block.held).is_ok();
        if !block.readable {
            return;
        }
        for variable in 0..=self.slots.len() {
            let slot = variable.checked_sub(1).map(|column| self.slots[column]);
            let (reader, held, values) = (self.reader, &block.held, &mut block.values);
            let read = match slot {
                None if whole => reader.held_x(held, values),
                None => reader.read_chunk_x(chunk, values),
                Some(slot) if whole => reader.held_slot(held, slot, values),
                Some(slot) => reader.read_chunk_slot(chunk, slot, values),
            };
            if read.is_err() {
                block.readable = false;
                return;
            }
            let values = &block.values[from..to];
            // Every value is looked at, which the compiler turns into vector code.
            block.finite &= (values.iter()).fold(true, |finite, value| finite & value.is_finite());
            let at = variable * width;
            for (row, value) in block.bytes.chunks_exact_mut(row_len).zip(values) {
                row[at..at + width].copy_from_slice(&value.to_le_bytes());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_results::stored_transient::{NonFinite, SlotTarget, first_non_finite};
    use rspice_results_store::{
        Axis, MemoryIo, RunMeta, RunStatus, Schema, SegmentWriter, Signal, SignalKind,
    };

    const ROWS: usize = 30_000;

    /// Signal `slot`'s value in row `row`.
    fn sample(row: usize, slot: usize) -> f64 {
        ((row * (slot + 3)) as f64 * 1.7e-3).sin() * 10f64.powi(slot as i32)
    }

    /// A run of [`ROWS`] rows of three signals, one value of it changed to `odd`.
    fn segment(odd: Option<(usize, usize, f64)>) -> Vec<u8> {
        let signals = ["a", "b", "c"].map(|name| Signal::new(name, "V", SignalKind::Real));
        let schema = Schema {
            x: Axis {
                name: "time".into(),
                unit: "s".into(),
            },
            signals: signals.into(),
        };
        let mut writer =
            SegmentWriter::create(MemoryIo::new(), &schema, &RunMeta::default()).unwrap();
        for row in 0..ROWS {
            let mut values = [0, 1, 2].map(|slot| sample(row, slot));
            if let Some((_, slot, value)) = odd.filter(|(at, ..)| *at == row) {
                values[slot] = value;
            }
            writer.push_row(row as f64 * 1e-9, &values).unwrap();
        }
        writer.finish(RunStatus::Completed).unwrap().1.into_bytes()
    }

    fn open(bytes: Vec<u8>) -> SegmentReader<MemoryIo> {
        SegmentReader::open(MemoryIo::from_bytes(bytes)).unwrap()
    }

    /// A segment that notes where it is read.
    struct Noted(MemoryIo, std::rc::Rc<std::cell::Cell<u64>>);

    impl SegmentIo for Noted {
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            self.1.set(offset);
            self.0.read_at(offset, buf)
        }
        fn write_at(&mut self, offset: u64, data: &[u8]) -> std::io::Result<()> {
            self.0.write_at(offset, data)
        }
        fn truncate(&mut self, len: u64) -> std::io::Result<()> {
            self.0.truncate(len)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.0.flush()
        }
        fn size(&self) -> std::io::Result<u64> {
            self.0.size()
        }
    }

    /// `bytes` with a bit of signal `slot`'s values in chunk `chunk` flipped.
    fn damaged(bytes: &[u8], chunk: usize, slot: usize) -> Vec<u8> {
        let last = std::rc::Rc::new(std::cell::Cell::new(0));
        let noted = Noted(MemoryIo::from_bytes(bytes.to_vec()), last.clone());
        let reader = SegmentReader::open(noted).unwrap();
        // The values are the last thing the reader goes to for them.
        (reader.read_chunk_slot(chunk, slot, &mut Vec::new())).unwrap();
        let mut bytes = bytes.to_vec();
        bytes[last.get() as usize] ^= 1;
        assert!((open(bytes.clone()).read_chunk_slot(chunk, slot, &mut Vec::new())).is_err());
        bytes
    }

    /// The blocks are the rows' own bytes, whatever rows and columns are asked for and however
    /// many threads read them, and end at a chunk that cannot be read.
    #[test]
    fn row_blocks_hold_the_bytes_of_their_rows() {
        let columns = [Column::Slot(2), Column::Slot(0), Column::Slot(2)];
        let expected = |rows: Range<usize>, odd: Option<(usize, usize, f64)>| -> Vec<u8> {
            let value = |row, slot| match odd {
                Some((at, of, value)) if (at, of) == (row, slot) => value,
                _ => sample(row, slot),
            };
            rows.flat_map(|row| {
                [
                    row as f64 * 1e-9,
                    value(row, 2),
                    value(row, 0),
                    value(row, 2),
                ]
            })
            .flat_map(f64::to_le_bytes)
            .collect()
        };
        let whole = segment(None);
        let blocks = |bytes: &[u8], (first, count), workers| {
            let reader = open(bytes.to_vec());
            let spans: Vec<_> = reader.chunk_spans().collect();
            let mut out = Vec::new();
            let blocks = RowBlocks::new(&reader, &spans, &columns, (first, count)).unwrap();
            let (written, finite) = blocks.write(workers, &mut out).unwrap();
            (spans, out, written, finite)
        };
        let not_a_number = Some((9_000, 0, f64::NAN));
        let odd = segment(not_a_number);
        for workers in [1, 2, 3, 16] {
            for (first, count) in [
                (0, ROWS),
                (5_000, 20_001),
                (4_095, 2),
                (ROWS - 1, 1),
                (7, 0),
            ] {
                let (_, out, written, finite) = blocks(&whole, (first as u64, count), workers);
                assert_eq!((written, finite), (count, true));
                assert!(
                    out == expected(first..first + count, None),
                    "{first} {count}"
                );
            }
            let (_, out, written, finite) = blocks(&odd, (0, ROWS), workers);
            assert_eq!((written, finite), (ROWS, false));
            assert!(out == expected(0..ROWS, not_a_number));
        }
        let broken = damaged(&whole, 3, 0);
        for workers in [1, 2, 16] {
            let (spans, out, written, finite) = blocks(&broken, (0, ROWS), workers);
            assert_eq!((written as u64, finite), (spans[3].0, true));
            assert!(out == expected(0..written, None));
        }
        let reader = open(whole);
        let events = [Column::Slot(0), Column::Digital(0)];
        assert!(RowBlocks::new(&reader, &[], &events, (0, 1)).is_none());
    }

    /// Ranges of chunks searched apart find what one search of them all does: the first signal's
    /// value that is not finite, or the failure to read a chunk that signal's search came to.
    #[test]
    fn a_search_in_ranges_finds_what_one_search_does() {
        let targets = [0, 1, 2].map(SlotTarget::Voltage);
        let odd = segment(Some((20_000, 1, f64::INFINITY)));
        let found = |bytes: &[u8], workers| {
            let reader = open(bytes.to_vec());
            let chunks = reader.chunk_spans().len();
            assert!(chunks > 6);
            let found = in_ranges(workers, chunks, |chunks| {
                NonFinite::of_chunks(&reader, &targets, chunks)
            });
            let found = found.into_iter().reduce(NonFinite::then).unwrap();
            let whole = first_non_finite(&reader, &targets);
            assert_eq!(format!("{:?}", found.verdict()), format!("{whole:?}"));
            whole
        };
        for workers in [1, 2, 3, 5, 16] {
            assert!(matches!(found(&segment(None), workers), Ok(None)));
            assert_eq!(
                found(&odd, workers).unwrap(),
                Some((1, 20_000, f64::INFINITY))
            );
            // The search of signal 1 ends at row 20 000, in chunk 4: what comes after is not read.
            assert!(found(&damaged(&odd, 5, 1), workers).is_ok());
            assert!(found(&damaged(&odd, 5, 0), workers).is_err());
            assert!(found(&damaged(&odd, 2, 1), workers).is_err());
        }
    }
}
