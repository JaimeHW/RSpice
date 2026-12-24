//! The segment writer: rows are staged row-major into the open chunk, and each full chunk is
//! transposed, summarised, encoded, checksummed and appended.
//!
//! Frame order depends only on how many rows and events arrived, never on wall clock:
//! 1. an `EVENTS` frame is written the moment an event signal's buffer reaches 4,096 changes;
//! 2. when a chunk fills: its `CHUNK`, then each event signal's partial buffer in signal-id order,
//!    then the `SUMMARY` frames due at its last row in ascending level, then an `INDEX` every 64
//!    chunks (or once 4,096 frames wait for one);
//! 3. at the end: the last partial chunk and event buffers, every pending summary, a final `INDEX`
//!    and `END`.
//!
//! A durability flush writes the open chunk (and open event buffers) as provisional frames at the
//! tail without advancing it; the next real frame overwrites them and the file is truncated to the
//! real tail, so the final bytes do not depend on when, or whether, flushes happened. A flush is a
//! plain write handed to the operating system, which survives the process dying; the device is
//! synced only at `END` and when the writer stops on an error. After a power loss the superblock
//! may name an index that never reached the disk, or an index that did while frames it names did
//! not: the reader finds either by its CRC and keeps the prefix before it.

use crate::digest::{Digest, HASH_STATE_LEN, LogicalDigest};

mod reopen;
use crate::events::{EventBuffer, EventChange, EventKind, EventScratch};
use crate::format::{
    BLOCK_ENTRY_LEN, FLAG_PARTIAL, FORMAT_VERSION, FRAME_HEADER_LEN, FrameBuf, FrameKind,
    INDEX_CHUNKS, INDEX_ENTRY_LIMIT, LEVEL1_ROWS, POINTERS_AT, POINTERS_LEN, SEGMENT_MAGIC,
    SUMMARY_FRAME_BUCKETS, SUPERBLOCK_LEN, bucket_rows, canonical, chunk_crcs_at, chunk_rows,
    chunk_summaries_at, fold_max, fold_min, grown_chunk_rows, starting_chunk_rows,
    summary_buckets_at, summary_crcs_len, summary_frame_rows,
};
use crate::summary::Pyramid;
use crate::watch::CLOSING_RESERVE;
use crate::{RunMeta, Schema, SegmentIo, StoreError, codec};

/// Why a run stopped before completing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    DiskFull,
    /// The run's results reached the storage budget its plan set.
    StorageBudget,
    MemoryFull,
    Cancelled,
    Timeout,
    Failed(String),
}

/// How a run ended, recorded in the segment's `END` frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunStatus {
    Completed,
    Stopped(StopReason),
}

impl RunStatus {
    pub(crate) fn encode(&self) -> (u8, u8, &str) {
        match self {
            Self::Completed => (0, 0, ""),
            Self::Stopped(StopReason::DiskFull) => (1, 1, ""),
            Self::Stopped(StopReason::MemoryFull) => (1, 2, ""),
            Self::Stopped(StopReason::Cancelled) => (1, 3, ""),
            Self::Stopped(StopReason::Timeout) => (1, 4, ""),
            Self::Stopped(StopReason::Failed(message)) => (1, 5, message),
            Self::Stopped(StopReason::StorageBudget) => (1, 6, ""),
        }
    }

    pub(crate) fn decode(status: u8, reason: u8, message: String) -> Option<Self> {
        Some(match (status, reason) {
            (0, 0) => Self::Completed,
            (1, 1) => Self::Stopped(StopReason::DiskFull),
            (1, 2) => Self::Stopped(StopReason::MemoryFull),
            (1, 3) => Self::Stopped(StopReason::Cancelled),
            (1, 4) => Self::Stopped(StopReason::Timeout),
            (1, 5) => Self::Stopped(StopReason::Failed(message)),
            (1, 6) => Self::Stopped(StopReason::StorageBudget),
            _ => return None,
        })
    }
}

/// What a finished segment holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreReceipt {
    pub rows: u64,
    pub chunks: u64,
    pub events: u64,
    /// The segment's length in bytes.
    pub bytes: u64,
    pub digest: Digest,
    /// Whether every value of every row is known to be finite. A segment that was reopened does
    /// not know it of the rows it already had.
    pub all_finite: bool,
}

/// The open chunk: x and the value slots of up to `chunk_rows` rows, row-major as the engine
/// produces them. Two of these exist per writer. Each starts with room for about 1 Mi values
/// ([`starting_chunk_rows`]), which is the whole chunk unless a row is wider than 4,096 slots,
/// and grows to the chunk only as a wide run's rows arrive.
pub(crate) struct Batch {
    pub(crate) first_row: u64,
    pub(crate) rows: usize,
    pub(crate) slots: usize,
    /// Rows a chunk holds: the batch is full, and written, at this many.
    pub(crate) chunk_rows: usize,
    pub(crate) x: Vec<f64>,
    pub(crate) values: Vec<f64>,
}

impl Batch {
    pub(crate) fn new(chunk_rows: usize, slots: usize) -> Self {
        let rows = starting_chunk_rows(chunk_rows, slots);
        Self {
            first_row: 0,
            rows: 0,
            slots,
            chunk_rows,
            x: vec![0.0; rows],
            values: vec![0.0; rows * slots],
        }
    }

    #[inline(always)]
    pub(crate) fn push(&mut self, x: f64, values: &[f64]) {
        let row = self.rows;
        if row == self.x.len() {
            self.hold_rows(row + 1);
        }
        let slots = self.slots;
        self.x[row] = x;
        self.values[row * slots..row * slots + slots].copy_from_slice(values);
        self.rows = row + 1;
    }

    /// Make room for `rows` rows.
    #[cold]
    pub(crate) fn hold_rows(&mut self, rows: usize) {
        if rows > self.x.len() {
            let rows = grown_chunk_rows(rows, self.chunk_rows);
            self.x.resize(rows, 0.0);
            self.values.resize(rows * self.slots, 0.0);
        }
    }

    /// Whether the batch holds a whole chunk.
    #[inline(always)]
    pub(crate) fn is_full(&self) -> bool {
        self.rows == self.chunk_rows
    }

    /// Start the next chunk after this one was handed off.
    pub(crate) fn reset(&mut self, first_row: u64) {
        self.first_row = first_row;
        self.rows = 0;
    }

    /// Copy `other`'s rows into this buffer of the same shape.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn copy_from(&mut self, other: &Batch) {
        self.hold_rows(other.rows);
        self.first_row = other.first_row;
        self.rows = other.rows;
        self.x[..other.rows].copy_from_slice(&other.x[..other.rows]);
        let values = other.rows * other.slots;
        self.values[..values].copy_from_slice(&other.values[..values]);
    }
}

/// One analog signal's place in the row.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AnalogColumn {
    pub(crate) slot: usize,
    pub(crate) complex: bool,
}

/// What the encoder derives once from the schema.
#[derive(Clone)]
pub(crate) struct Layout {
    pub(crate) slots: usize,
    pub(crate) chunk_rows: usize,
    pub(crate) analog: Vec<AnalogColumn>,
    /// Event signals in id order: (signal id, kind).
    pub(crate) events: Vec<(u32, EventKind)>,
    /// For each signal id, its position in `events`, or `u32::MAX`.
    pub(crate) event_index: Vec<u32>,
    pub(crate) schema_bytes: Vec<u8>,
}

impl Layout {
    fn new(schema: &Schema, chunk_rows: usize) -> Self {
        let mut analog = Vec::new();
        let mut events = Vec::new();
        let mut event_index = vec![u32::MAX; schema.signals.len()];
        let mut slot = 0;
        for (id, signal) in schema.signals.iter().enumerate() {
            if let Some(kind) = EventKind::of(signal.kind) {
                event_index[id] = events.len() as u32;
                events.push((id as u32, kind));
            }
            let slots = signal.kind.slots();
            if slots > 0 {
                analog.push(AnalogColumn {
                    slot,
                    complex: slots == 2,
                });
            }
            slot += slots;
        }
        let mut schema_bytes = Vec::new();
        schema.encode(&mut schema_bytes);
        Self {
            slots: slot,
            chunk_rows,
            analog,
            events,
            event_index,
            schema_bytes,
        }
    }

    /// Check one change against the schema; returns the signal's position among event signals.
    #[inline]
    pub(crate) fn event_position(&self, change: &EventChange) -> Result<usize, StoreError> {
        let position = self
            .event_index
            .get(change.signal as usize)
            .copied()
            .unwrap_or(u32::MAX);
        if position == u32::MAX {
            return Err(StoreError::EventSignal {
                signal: change.signal,
                reason: "the signal is not an event signal",
            });
        }
        let (_, kind) = self.events[position as usize];
        kind.admits(&change.value)
            .map_err(|reason| StoreError::EventSignal {
                signal: change.signal,
                reason,
            })?;
        Ok(position as usize)
    }
}

/// One frame an `INDEX` lists: 48 bytes on disk.
#[derive(Debug, Clone, Copy)]
pub(crate) struct IndexEntry {
    pub(crate) kind: FrameKind,
    /// Summary level for `SUMMARY`; zero otherwise.
    pub(crate) level: u8,
    /// Signal id for `EVENTS`; zero otherwise.
    pub(crate) signal: u32,
    pub(crate) offset: u64,
    /// First row (`CHUNK`, `SUMMARY`) or the signal's first event ordinal (`EVENTS`).
    pub(crate) first: u64,
    /// Rows (`CHUNK`, `SUMMARY`) or events (`EVENTS`).
    pub(crate) count: u64,
    pub(crate) x_min: f64,
    pub(crate) x_max: f64,
}

pub(crate) const INDEX_ENTRY_LEN: usize = 48;
/// An `INDEX` payload before its entries: previous index, ordinal, rows, entry count, padding.
pub(crate) const INDEX_HEADER_LEN: usize = 32;

impl IndexEntry {
    fn put(&self, frame: &mut FrameBuf) {
        frame.put_u8(self.kind as u8);
        frame.put_u8(self.level);
        frame.put(&[0, 0]);
        frame.put_u32(self.signal);
        frame.put_u64(self.offset);
        frame.put_u64(self.first);
        frame.put_u64(self.count);
        frame.put_f64(self.x_min);
        frame.put_f64(self.x_max);
    }
}

/// The distance between columns in the encoder's transposed chunk: one cache line more than a
/// chunk, because columns a power of two apart all fall into the same cache sets and the transpose
/// would evict its own writes.
fn column_stride(chunk_rows: usize) -> usize {
    chunk_rows + 8
}

/// Transpose `rows` row-major rows of `slots` values into columns `stride` apart, in tiles so both
/// sides stay in cache.
fn transpose(values: &[f64], rows: usize, slots: usize, out: &mut [f64], stride: usize) {
    const TILE: usize = 16;
    for r0 in (0..rows).step_by(TILE) {
        let r1 = (r0 + TILE).min(rows);
        for s0 in (0..slots).step_by(TILE) {
            let s1 = (s0 + TILE).min(slots);
            for row in r0..r1 {
                let source = &values[row * slots + s0..row * slots + s1];
                for (k, &value) in source.iter().enumerate() {
                    out[(s0 + k) * stride + row] = value;
                }
            }
        }
    }
}

pub(crate) fn value_range(values: &[f64]) -> (f64, f64) {
    let (mut lo, mut hi) = (f64::NAN, f64::NAN);
    for &value in values {
        lo = fold_min(lo, value);
        hi = fold_max(hi, value);
    }
    (canonical(lo), canonical(hi))
}

/// |z| of one complex row, with only correctly rounded operations so every machine agrees.
#[inline(always)]
pub(crate) fn magnitude(re: f64, im: f64) -> f64 {
    (re * re + im * im).sqrt()
}

/// The single-threaded half of the writer: turns staged chunks into frames on its `SegmentIo`.
pub(crate) struct Encoder<I: SegmentIo> {
    io: I,
    layout: Layout,
    frame: FrameBuf,
    /// Rows the chunk buffers below hold: as many as a [`Batch`] starts with, growing to the
    /// chunk only as a wide run's chunks do.
    chunk_capacity: usize,
    /// The chunk transposed: `slots` columns of `chunk_capacity` values, `column_stride` apart.
    columns: Vec<f64>,
    /// Shuffle scratch, `chunk_capacity * 8` bytes.
    planes: Vec<u8>,
    /// |z| scratch for complex columns' level-1 summaries.
    scratch: Vec<f64>,
    /// The last chunk's level-1 bucket x ranges, `(x_min, x_max)` per bucket.
    level1_x: Vec<f64>,
    /// The last chunk's level-1 summaries, signal-major `(min, max)` per bucket.
    level1: Vec<f64>,
    /// End of the real frames: where the next real frame goes.
    tail: u64,
    /// The segment's length: past `tail` while a provisional tail is on disk.
    file_end: u64,
    next_chunk: u64,
    rows: u64,
    entries: Vec<IndexEntry>,
    chunks_since_index: usize,
    index_first_row: u64,
    last_index: Option<u64>,
    /// What the run said of itself, kept in `END`: each key once, in the order first given.
    annotations: Vec<(String, Vec<u8>)>,
    /// Every `INDEX` frame written: its offset and entry count. `END` copies their entries.
    index_frames: Vec<(u64, u32)>,
    pyramid: Pyramid,
    events: Vec<EventBuffer>,
    event_scratch: EventScratch,
    /// Whether blocks may be compressed (tests write `plain`-only segments to compare digests).
    compress: bool,
    digest: LogicalDigest,
    /// Whether every value of the rows so far went through here and is finite.
    all_finite: bool,
    /// The provisional frames of the open chunk, gathered for their one write.
    provisional: Vec<u8>,
}

impl<I: SegmentIo> Encoder<I> {
    pub(crate) fn create(
        mut io: I,
        schema: &Schema,
        meta: &RunMeta,
        chunk_rows: usize,
        compress: bool,
    ) -> Result<Self, StoreError> {
        schema.validate()?;
        io.truncate(0)?;
        let mut encoder = Self::with_layout(io, Layout::new(schema, chunk_rows), compress);
        let mut superblock = [0u8; SUPERBLOCK_LEN as usize];
        superblock[..8].copy_from_slice(&SEGMENT_MAGIC);
        superblock[8..12].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        encoder.io.write_at(0, &superblock)?;
        encoder.file_end = SUPERBLOCK_LEN;

        encoder.frame.begin(FrameKind::Schema, 0);
        let schema_bytes = std::mem::take(&mut encoder.layout.schema_bytes);
        encoder.frame.put(&schema_bytes);
        encoder.layout.schema_bytes = schema_bytes;
        encoder.emit_real()?;

        let mut meta_bytes = Vec::new();
        meta.encode(&mut meta_bytes);
        encoder.frame.begin(FrameKind::RunMeta, 0);
        encoder.frame.put(&meta_bytes);
        encoder.emit_real()?;
        Ok(encoder)
    }

    /// An encoder on `io` for `layout` that has written nothing: its buffers, and every count at
    /// zero.
    fn with_layout(io: I, layout: Layout, compress: bool) -> Self {
        let chunk_rows = starting_chunk_rows(layout.chunk_rows, layout.slots);
        let block_bytes = codec::max_encoded_len(chunk_rows * 8);
        let buckets = chunk_rows.div_ceil(LEVEL1_ROWS);
        let chunk_frame = 64
            + BLOCK_ENTRY_LEN * (layout.slots + 1)
            + summary_crcs_len(layout.analog.len())
            + 16 * buckets * (layout.analog.len() + 1)
            + block_bytes * (layout.slots + 1)
            + HASH_STATE_LEN * (layout.slots + 3);
        Self {
            frame: FrameBuf::with_capacity(chunk_frame),
            chunk_capacity: chunk_rows,
            columns: vec![0.0; layout.slots * column_stride(chunk_rows)],
            planes: vec![0; chunk_rows * 8],
            scratch: vec![0.0; chunk_rows],
            level1_x: Vec::with_capacity(2 * buckets),
            level1: Vec::with_capacity(2 * buckets * layout.analog.len()),
            tail: SUPERBLOCK_LEN,
            file_end: 0,
            next_chunk: 0,
            rows: 0,
            entries: Vec::with_capacity(INDEX_ENTRY_LIMIT),
            chunks_since_index: 0,
            index_first_row: 0,
            last_index: None,
            annotations: Vec::new(),
            index_frames: Vec::new(),
            pyramid: Pyramid::new(layout.analog.len()),
            events: layout
                .events
                .iter()
                .map(|&(id, kind)| EventBuffer::new(id, kind))
                .collect(),
            event_scratch: EventScratch::new(compress),
            compress,
            digest: LogicalDigest::new(layout.slots, layout.events.iter().map(|&(id, _)| id)),
            all_finite: true,
            provisional: Vec::new(),
            layout,
            io,
        }
    }

    /// After an error stopped the writer: sync what was written, if the device still lets us.
    pub(crate) fn sync_after_stop(&mut self) {
        let _ = self.io.flush();
    }

    /// After a full disk or the run's storage budget refused a write: close the segment over the
    /// chunks already in it, its `END` saying the run stopped there for `reason`. These writes
    /// are what a watched volume keeps its last free space for. The chunk that failed, and every
    /// row staged after it, are not kept.
    pub(crate) fn close_after_full(
        mut self,
        reason: StopReason,
    ) -> Result<(StoreReceipt, I), StoreError> {
        // A refused write can leave bytes past the real tail; closing truncates them.
        self.file_end = self.file_end.max(self.io.size()?);
        self.finish(&RunStatus::Stopped(reason))
    }

    pub(crate) fn layout(&self) -> &Layout {
        &self.layout
    }

    #[cfg(test)]
    pub(crate) fn io(&self) -> &I {
        &self.io
    }

    /// The most bytes closing the segment can take after the next frame: every event signal's
    /// buffer written as a full frame, the summary frames a chunk and the close can write at
    /// every level, two `INDEX` frames over every entry not yet in one and the entries the next
    /// frame and the close add, and `END` over every entry. Annotations added at the end (a
    /// transient's shell, which names each signal) are allowed twice the schema's bytes, and
    /// [`CLOSING_RESERVE`] more covers the status message and the rest.
    pub(crate) fn closing_bytes(&self) -> u64 {
        let frame = |payload: usize| (FRAME_HEADER_LEN + payload).next_multiple_of(8) as u64;
        let events: u64 = self
            .events
            .iter()
            .map(|buffer| frame(buffer.frame_bound()))
            .sum();
        let levels = self.pyramid.levels() + 1;
        let analog = self.layout.analog.len();
        let summary = frame(summary_buckets_at(analog) + 16 * SUMMARY_FRAME_BUCKETS * (1 + analog));
        let pending = self.entries.len() + 1 + 2 * self.events.len() + 2 * levels;
        let indexed: usize = self
            .index_frames
            .iter()
            .map(|&(_, count)| count as usize)
            .sum();
        let annotations: usize = self
            .annotations
            .iter()
            .map(|(key, bytes)| 8 + key.len() + bytes.len())
            .sum();
        let end = frame(
            96 + 16 * self.events.len() + annotations + INDEX_ENTRY_LEN * (indexed + pending),
        );
        events
            + 2 * levels as u64 * summary
            + 2 * frame(INDEX_HEADER_LEN + INDEX_ENTRY_LEN * pending)
            + end
            + 2 * self.layout.schema_bytes.len() as u64
            + CLOSING_RESERVE
    }

    /// Append the frame in `self.frame` at the real tail.
    fn emit_real(&mut self) -> Result<u64, StoreError> {
        let closing = self.closing_bytes();
        self.io.reserve(closing);
        let at = self.tail;
        let bytes = self.frame.finish()?;
        self.io.write_at(at, bytes)?;
        self.tail = at + bytes.len() as u64;
        self.file_end = self.file_end.max(self.tail);
        Ok(at)
    }

    /// Drop whatever provisional tail the real frames did not overwrite.
    fn settle(&mut self) -> Result<(), StoreError> {
        if self.file_end > self.tail {
            self.io.truncate(self.tail)?;
            self.file_end = self.tail;
        }
        Ok(())
    }

    fn write_pointers(&mut self, end: u64) -> Result<(), StoreError> {
        let mut pointers = [0u8; POINTERS_LEN];
        pointers[..8].copy_from_slice(&self.last_index.unwrap_or(0).to_le_bytes());
        pointers[8..16].copy_from_slice(&self.index_first_row.to_le_bytes());
        pointers[16..24].copy_from_slice(&end.to_le_bytes());
        self.io.write_at(POINTERS_AT, &pointers)?;
        Ok(())
    }

    /// Make the chunk buffers hold `rows` rows.
    fn hold_chunk_rows(&mut self, rows: usize) {
        if rows > self.chunk_capacity {
            let capacity = grown_chunk_rows(rows, self.layout.chunk_rows);
            self.columns
                .resize(self.layout.slots * column_stride(capacity), 0.0);
            self.planes.resize(capacity * 8, 0);
            self.scratch.resize(capacity, 0.0);
            self.chunk_capacity = capacity;
        }
    }

    /// Encode `batch` as a `CHUNK` frame into `self.frame`, leaving its level-1 summaries in
    /// `self.level1_x` / `self.level1`. Returns the chunk's x range.
    fn encode_chunk(&mut self, batch: &Batch, chunk_index: u64, flags: u8) -> (f64, f64) {
        let rows = batch.rows;
        let slots = self.layout.slots;
        self.hold_chunk_rows(rows);
        let stride = column_stride(self.chunk_capacity);
        transpose(&batch.values, rows, slots, &mut self.columns, stride);
        let buckets = rows.div_ceil(LEVEL1_ROWS);

        self.level1_x.clear();
        let (mut x_min, mut x_max) = (f64::NAN, f64::NAN);
        for bucket in batch.x[..rows].chunks(LEVEL1_ROWS) {
            let (lo, hi) = value_range(bucket);
            x_min = fold_min(x_min, lo);
            x_max = fold_max(x_max, hi);
            self.level1_x.push(lo);
            self.level1_x.push(hi);
        }
        self.level1.clear();
        for column in &self.layout.analog {
            let base = column.slot * stride;
            let values: &[f64] = if column.complex {
                let (re, im) = (
                    &self.columns[base..base + rows],
                    &self.columns[base + stride..base + stride + rows],
                );
                for ((out, &re), &im) in self.scratch[..rows].iter_mut().zip(re).zip(im) {
                    *out = magnitude(re, im);
                }
                &self.scratch[..rows]
            } else {
                &self.columns[base..base + rows]
            };
            for bucket in values.chunks(LEVEL1_ROWS) {
                let (lo, hi) = value_range(bucket);
                self.level1.push(lo);
                self.level1.push(hi);
            }
        }

        let blocks = slots + 1;
        let analog = self.layout.analog.len();
        self.frame.begin(FrameKind::Chunk, flags);
        self.frame.put_u64(chunk_index);
        self.frame.put_u64(batch.first_row);
        self.frame.put_u32(rows as u32);
        self.frame.put_u32(blocks as u32);
        let table_at = self.frame.payload_len();
        self.frame
            .put_zeros(BLOCK_ENTRY_LEN * blocks + summary_crcs_len(analog));
        debug_assert_eq!(self.frame.payload_len(), chunk_summaries_at(blocks, analog));
        for &value in self.level1_x.iter().chain(&self.level1) {
            self.frame.put_f64(value);
        }
        debug_assert_eq!(self.level1_x.len(), 2 * buckets);
        self.frame.patch_region_crcs(
            chunk_crcs_at(blocks),
            chunk_summaries_at(blocks, analog),
            1 + analog,
            16 * buckets,
        );
        let max_block = codec::max_encoded_len(rows * 8);
        for block in 0..blocks {
            let values: &[f64] = if block == 0 {
                &batch.x[..rows]
            } else {
                let base = (block - 1) * stride;
                &self.columns[base..base + rows]
            };
            let at = self.frame.payload_len();
            let (codec, len) = codec::encode_f64(
                values,
                &mut self.planes,
                self.frame.spare(max_block),
                self.compress,
            );
            self.frame.advance(len);
            let crc = crc32fast::hash(&self.frame.payload()[at..at + len]);
            let entry = table_at + BLOCK_ENTRY_LEN * block;
            self.frame.patch_u32(entry, at as u32);
            self.frame.patch_u32(entry + 4, len as u32);
            self.frame.patch_u8(entry + 8, codec as u8);
            self.frame.patch_u32(entry + 12, crc);
        }
        (x_min, x_max)
    }

    /// Write a staged chunk (full, or the last partial one) as a real `CHUNK` and what follows it.
    pub(crate) fn write_batch(&mut self, batch: &Batch) -> Result<(), StoreError> {
        debug_assert_eq!(batch.first_row, self.rows);
        if batch.rows == 0 {
            return Ok(());
        }
        let chunk_index = self.next_chunk;
        let (x_min, x_max) = self.encode_chunk(batch, chunk_index, 0);
        // Every value is looked at, which the compiler turns into vector code.
        self.all_finite &= (batch.values[..batch.rows * batch.slots].iter())
            .fold(true, |finite, value| finite & value.is_finite());
        // The frame ends with the digest's row stream state after this chunk, each column
        // digest's, the run's x first, then the summary stream's, which a reopened segment
        // continues from. A chunk the segment does not keep leaves the digests as they were.
        let mark = (self.digest.rows_mark(), self.digest.summaries_mark());
        self.digest
            .rows(&batch.x, &batch.values, self.layout.slots, batch.rows);
        let stride = column_stride(self.chunk_capacity);
        let columns = &self.columns;
        self.digest.column_values(
            &batch.x[..batch.rows],
            (0..self.layout.slots).map(|slot| &columns[slot * stride..slot * stride + batch.rows]),
        );
        let analog = self.layout.analog.len();
        let region = chunk_summaries_at(self.layout.slots + 1, analog);
        let region_len = 16 * batch.rows.div_ceil(LEVEL1_ROWS) * (1 + analog);
        self.digest.summaries(
            &self.frame.payload()[region..region + region_len],
            1 + analog,
        );
        let rows_state = self.digest.rows_state();
        self.frame.put(&rows_state);
        for state in self.digest.column_states() {
            self.frame.put(&state);
        }
        let summaries_state = self.digest.summaries_state();
        self.frame.put(&summaries_state);
        let offset = match self.emit_real() {
            Ok(offset) => offset,
            Err(error) => {
                self.digest.resume_rows(mark.0);
                self.digest.resume_summaries(mark.1);
                return Err(error);
            }
        };
        self.entries.push(IndexEntry {
            kind: FrameKind::Chunk,
            level: 0,
            signal: 0,
            offset,
            first: batch.first_row,
            count: batch.rows as u64,
            x_min,
            x_max,
        });
        self.next_chunk += 1;
        self.rows += batch.rows as u64;
        // The chunk is in the segment: its summaries join the pyramid before any later write can
        // fail, so a segment closed after a full disk summarises every chunk it holds.
        self.fold_level1();
        for position in 0..self.events.len() {
            if self.events[position].len() > 0 {
                self.write_events(position)?;
            }
        }
        for index in 0..self.pyramid.levels() {
            if self.pyramid.is_full(index) {
                self.write_summary(index)?;
            }
        }
        self.chunks_since_index += 1;
        if self.chunks_since_index >= INDEX_CHUNKS || self.entries.len() >= INDEX_ENTRY_LIMIT {
            self.write_index()?;
        }
        self.settle()
    }

    /// Fold the last chunk's level-1 buckets into the pyramid.
    fn fold_level1(&mut self) {
        let buckets = self.level1_x.len() / 2;
        for bucket in 0..buckets {
            let child = self.pyramid.child_mut();
            for (column, pair) in child.chunks_exact_mut(2).enumerate() {
                let at = column * 2 * buckets + 2 * bucket;
                pair.copy_from_slice(&self.level1[at..at + 2]);
            }
            self.pyramid
                .push_level1(self.level1_x[2 * bucket], self.level1_x[2 * bucket + 1]);
        }
    }

    /// Write level `index`'s open `SUMMARY` frame.
    fn write_summary(&mut self, index: usize) -> Result<(), StoreError> {
        let level = index as u8 + 2;
        let first_row = self.pyramid.frames(index) * summary_frame_rows(level);
        let rows = (self.rows - first_row).min(summary_frame_rows(level));
        debug_assert!(rows.div_ceil(bucket_rows(level)) <= 64);
        let (x_min, x_max) = self.pyramid.encode(index, first_row, rows, &mut self.frame);
        let mark = self.digest.summaries_mark();
        let analog = self.layout.analog.len();
        self.digest.summaries(
            &self.frame.payload()[summary_buckets_at(analog)..],
            1 + analog,
        );
        let offset = match self.emit_real() {
            Ok(offset) => offset,
            Err(error) => {
                self.digest.resume_summaries(mark);
                return Err(error);
            }
        };
        self.entries.push(IndexEntry {
            kind: FrameKind::Summary,
            level,
            signal: 0,
            offset,
            first: first_row,
            count: rows,
            x_min,
            x_max,
        });
        Ok(())
    }

    /// At the end, every level writes what it holds, up to the first level that fits in one frame.
    fn write_final_summaries(&mut self) -> Result<(), StoreError> {
        let mut index = 0;
        while index < self.pyramid.levels() {
            if self.pyramid.close(index) {
                self.write_summary(index)?;
            }
            if self.pyramid.frames(index) <= 1 {
                break;
            }
            index += 1;
        }
        Ok(())
    }

    fn write_index(&mut self) -> Result<(), StoreError> {
        let count = self.entries.len();
        self.frame.begin(FrameKind::Index, 0);
        self.frame.put_u64(self.last_index.unwrap_or(u64::MAX));
        self.frame.put_u64(self.index_frames.len() as u64);
        self.frame.put_u64(self.rows);
        self.frame.put_u32(count as u32);
        self.frame.put_u32(0);
        for entry in &self.entries {
            entry.put(&mut self.frame);
        }
        let offset = self.emit_real()?;
        self.index_frames.push((offset, count as u32));
        self.entries.clear();
        self.chunks_since_index = 0;
        self.index_first_row = self.rows;
        self.last_index = Some(offset);
        Ok(())
    }

    /// Take changes in arrival order; a signal's buffer that reaches 4,096 changes is written at
    /// once. The changes were checked against the schema when they were staged.
    pub(crate) fn add_events(&mut self, changes: &[EventChange]) -> Result<(), StoreError> {
        for change in changes {
            let position = self.layout.event_index[change.signal as usize] as usize;
            if self.events[position].push(change) {
                self.write_events(position)?;
                if self.entries.len() >= INDEX_ENTRY_LIMIT {
                    self.write_index()?;
                }
                self.settle()?;
            }
        }
        Ok(())
    }

    /// Write event signal `position`'s buffer as a real `EVENTS` frame and empty it.
    fn write_events(&mut self, position: usize) -> Result<(), StoreError> {
        let buffer = &self.events[position];
        let (first, count, t_min, t_max) =
            buffer.encode(0, &mut self.frame, &mut self.event_scratch);
        let signal = buffer.signal;
        // As a chunk does, the frame ends with its signal's digest stream after its changes.
        let mark = self.digest.events_mark(position);
        buffer.digest(self.digest.event_stream(position, count));
        let state = self.digest.event_state(position);
        self.frame.put(&state);
        debug_assert!(self.frame.payload_len() <= self.events[position].frame_bound());
        let offset = match self.emit_real() {
            Ok(offset) => offset,
            Err(error) => {
                self.digest.resume_events(position, mark.0, mark.1);
                return Err(error);
            }
        };
        self.entries.push(IndexEntry {
            kind: FrameKind::Events,
            level: 0,
            signal,
            offset,
            first,
            count,
            x_min: t_min,
            x_max: t_max,
        });
        self.events[position].clear();
        Ok(())
    }

    /// Write the open chunk as provisional frames at the tail, without advancing the tail, and point
    /// the superblock at the last index. Nothing is synced: the operating system has the bytes.
    pub(crate) fn write_provisional(&mut self, batch: &Batch) -> Result<(), StoreError> {
        // One write carries every provisional frame, so a crash keeps all of them or, at worst,
        // tears that one write; never the changes without the rows they go with.
        let mut frames = std::mem::take(&mut self.provisional);
        frames.clear();
        for position in 0..self.events.len() {
            if self.events[position].len() > 0 {
                self.events[position].encode(
                    FLAG_PARTIAL,
                    &mut self.frame,
                    &mut self.event_scratch,
                );
                frames.extend_from_slice(self.frame.finish()?);
            }
        }
        if batch.rows > 0 {
            self.encode_chunk(batch, self.next_chunk, FLAG_PARTIAL);
            frames.extend_from_slice(self.frame.finish()?);
        }
        let at = self.tail + frames.len() as u64;
        let written = if frames.is_empty() {
            Ok(())
        } else {
            let closing = self.closing_bytes();
            self.io.reserve(closing);
            self.io.write_at(self.tail, &frames)
        };
        self.provisional = frames;
        written?;
        if self.file_end > at {
            self.io.truncate(at)?;
        }
        self.file_end = at;
        self.write_pointers(0)
    }

    /// Keep `bytes` under `key` for `END`, replacing an earlier annotation under the same key.
    pub(crate) fn annotate(&mut self, key: String, bytes: Vec<u8>) {
        match self.annotations.iter_mut().find(|(kept, _)| *kept == key) {
            Some((_, kept)) => *kept = bytes,
            None => self.annotations.push((key, bytes)),
        }
    }

    /// Write the last frames and `END`; returns the receipt and the segment's I/O.
    pub(crate) fn finish(mut self, status: &RunStatus) -> Result<(StoreReceipt, I), StoreError> {
        self.io.closing();
        for position in 0..self.events.len() {
            if self.events[position].len() > 0 {
                self.write_events(position)?;
            }
        }
        self.write_final_summaries()?;
        if !self.entries.is_empty() || self.last_index.is_none() {
            self.write_index()?;
        }
        let (digest, columns) =
            std::mem::replace(&mut self.digest, LogicalDigest::new(0, std::iter::empty()))
                .finish(&self.layout.schema_bytes);
        let (code, reason, message) = status.encode();
        self.frame.begin(FrameKind::End, 0);
        self.frame.put_u8(code);
        self.frame.put_u8(reason);
        self.frame.put(&[0, 0]);
        self.frame.put_u32(message.len() as u32);
        self.frame.put(message.as_bytes());
        self.frame.put_u64(self.rows);
        self.frame.put_u64(self.next_chunk);
        self.frame.put_u64(self.last_index.unwrap_or(u64::MAX));
        self.frame.put(&digest.0);
        self.frame.put_u32(columns.len() as u32);
        for column in &columns {
            self.frame.put(&column.0);
        }
        self.frame.put_u32(self.events.len() as u32);
        for buffer in &self.events {
            self.frame.put_u32(buffer.signal);
            self.frame.put_u32(0);
            self.frame.put_u64(buffer.written);
        }
        self.frame.put_u32(self.annotations.len() as u32);
        for (key, bytes) in &self.annotations {
            self.frame.put_u32(key.len() as u32);
            self.frame.put(key.as_bytes());
            self.frame.put_u32(
                u32::try_from(bytes.len())
                    .map_err(|_| StoreError::Schema(format!("annotation '{key}' over 4 GiB")))?,
            );
            self.frame.put(bytes);
        }
        // Every index's entries, read back from the index frames, so a reader opens a complete
        // segment from END alone instead of reading every index frame.
        let total: usize = self
            .index_frames
            .iter()
            .map(|&(_, count)| count as usize)
            .sum();
        self.frame.put_u32(
            u32::try_from(total)
                .map_err(|_| StoreError::Schema("a segment of more than 2^32 frames".into()))?,
        );
        let mut entries = Vec::new();
        for &(offset, count) in &self.index_frames {
            entries.resize(count as usize * INDEX_ENTRY_LEN, 0);
            self.io.read_at(
                offset + (FRAME_HEADER_LEN + INDEX_HEADER_LEN) as u64,
                &mut entries,
            )?;
            self.frame.put(&entries);
        }
        let end = self.emit_real()?;
        self.settle()?;
        // A watched segment that held its closing room past the tail gives it back.
        self.io.truncate(self.tail)?;
        self.io.flush()?;
        self.write_pointers(end)?;
        self.io.flush()?;
        let receipt = StoreReceipt {
            rows: self.rows,
            chunks: self.next_chunk,
            events: self.events.iter().map(|buffer| buffer.written).sum(),
            bytes: self.tail,
            digest,
            all_finite: self.all_finite,
        };
        Ok((receipt, self.io))
    }
}

/// Writes one run's segment.
///
/// `push_row` copies the row into the open chunk; a full chunk is encoded and appended. Memory is
/// the open chunk, the encoder's buffers for one chunk and one index's entries, whatever the run's
/// length.
pub struct SegmentWriter<I: SegmentIo> {
    open: Batch,
    encoder: Encoder<I>,
    stopped: bool,
    /// What stopped it was a full disk or the run's storage budget: `finish` then closes the
    /// segment over its chunks.
    full: Option<StoreError>,
}

impl<I: SegmentIo> SegmentWriter<I> {
    /// Start a segment on `io` (emptied first) for rows of `schema`.
    pub fn create(io: I, schema: &Schema, meta: &RunMeta) -> Result<Self, StoreError> {
        Self::with_chunk_rows(io, schema, meta, chunk_rows(schema.slots()))
    }

    pub(crate) fn with_chunk_rows(
        io: I,
        schema: &Schema,
        meta: &RunMeta,
        chunk_rows: usize,
    ) -> Result<Self, StoreError> {
        debug_assert!(chunk_rows.is_power_of_two() && chunk_rows >= LEVEL1_ROWS);
        Self::with_options(io, schema, meta, chunk_rows, true)
    }

    /// A writer with chunks of `chunk_rows` rows, and every block `plain` unless `compress`.
    pub(crate) fn with_options(
        io: I,
        schema: &Schema,
        meta: &RunMeta,
        chunk_rows: usize,
        compress: bool,
    ) -> Result<Self, StoreError> {
        let encoder = Encoder::create(io, schema, meta, chunk_rows, compress)?;
        Ok(Self {
            open: Batch::new(chunk_rows, encoder.layout().slots),
            encoder,
            stopped: false,
            full: None,
        })
    }

    /// Reopen the segment on `io` to append after its row at `through` (bit for bit): every row
    /// and event change after that row is dropped, in place, and the rows pushed next follow it.
    /// A segment with no row at `through` is left as it was and refused with
    /// [`StoreError::NoRowAt`].
    pub fn reopen(io: I, through: f64) -> Result<Self, StoreError> {
        Self::reopen_with_chunk_rows(io, through, None)
    }

    pub(crate) fn reopen_with_chunk_rows(
        io: I,
        through: f64,
        chunk_rows: Option<usize>,
    ) -> Result<Self, StoreError> {
        let (mut encoder, mut kept) = Encoder::reopen(io, through, chunk_rows, true)?;
        encoder.restage(&mut kept.batch, &kept.changes)?;
        Ok(Self {
            open: kept.batch,
            encoder,
            stopped: false,
            full: None,
        })
    }

    /// The canonical bytes of the schema the segment's rows follow.
    pub fn schema_bytes(&self) -> &[u8] {
        &self.encoder.layout().schema_bytes
    }

    /// Rows accepted so far.
    pub fn rows(&self) -> u64 {
        self.open.first_row + self.open.rows as u64
    }

    fn guard<T>(&mut self, result: Result<T, StoreError>) -> Result<T, StoreError> {
        if let Err(error) = &result {
            self.stopped = true;
            self.full = error.filled().is_some().then(|| error.clone());
            self.encoder.sync_after_stop();
        }
        result
    }

    /// Stage one row: x and the schema's value slots in order.
    #[inline]
    pub fn push_row(&mut self, x: f64, values: &[f64]) -> Result<(), StoreError> {
        if values.len() != self.open.slots || self.stopped {
            return Err(if self.stopped {
                StoreError::WriterStopped
            } else {
                StoreError::RowWidth {
                    expected: self.open.slots,
                    found: values.len(),
                }
            });
        }
        self.open.push(x, values);
        if self.open.is_full() {
            let result = self.encoder.write_batch(&self.open);
            self.guard(result)?;
            let next = self.open.first_row + self.open.rows as u64;
            self.open.reset(next);
        }
        Ok(())
    }

    /// Stage several rows: `x` and their value slots, row-major. The bytes written are the same as
    /// for one `push_row` per row.
    pub fn push_rows(&mut self, x: &[f64], values: &[f64]) -> Result<(), StoreError> {
        let slots = self.open.slots;
        if values.len() != x.len() * slots {
            return Err(StoreError::RowWidth {
                expected: x.len() * slots,
                found: values.len(),
            });
        }
        for (row, &x) in x.iter().enumerate() {
            self.push_row(x, &values[row * slots..row * slots + slots])?;
        }
        Ok(())
    }

    /// Overwrite one value of a row still in the open chunk (the engine's backfill of row 0).
    pub fn amend_open_row(&mut self, row: u64, slot: usize, value: f64) -> Result<(), StoreError> {
        let open = &mut self.open;
        if row < open.first_row || row >= open.first_row + open.rows as u64 || slot >= open.slots {
            return Err(StoreError::RowNotOpen { row, slot });
        }
        open.values[(row - open.first_row) as usize * open.slots + slot] = value;
        Ok(())
    }

    /// Stage event changes, in commit order. Each is checked against the schema first; a change
    /// for a signal that is not an event signal, or of the wrong kind, is refused and nothing of
    /// this call is kept.
    pub fn push_events(&mut self, changes: &[EventChange]) -> Result<(), StoreError> {
        if self.stopped {
            return Err(StoreError::WriterStopped);
        }
        for change in changes {
            self.encoder.layout().event_position(change)?;
        }
        let result = self.encoder.add_events(changes);
        self.guard(result)
    }

    /// Make every row pushed so far durable by writing the open chunk provisionally.
    pub fn sync(&mut self) -> Result<(), StoreError> {
        if self.stopped {
            return Err(StoreError::WriterStopped);
        }
        let result = self.encoder.write_provisional(&self.open);
        self.guard(result)
    }

    /// Keep `bytes` under `key` in `END`, replacing an earlier annotation under the same key.
    pub fn annotate(&mut self, key: impl Into<String>, bytes: Vec<u8>) {
        self.encoder.annotate(key.into(), bytes);
    }

    /// Write the last chunk and `END` with `status`; returns the receipt and the segment's I/O.
    ///
    /// After a full disk or the run's storage budget stopped the writer, the segment closes over
    /// the chunks it holds with `END` saying so; that is the receipt for a run ended as stopped,
    /// and a run ended as completed is told what filled.
    pub fn finish(mut self, status: RunStatus) -> Result<(StoreReceipt, I), StoreError> {
        let full = match (self.stopped, self.full.take()) {
            (true, None) => return Err(StoreError::WriterStopped),
            (true, Some(full)) => full,
            (false, _) => match self.encoder.write_batch(&self.open) {
                Ok(()) => return self.encoder.finish(&status),
                Err(error) if error.filled().is_some() => error,
                Err(error) => return Err(error),
            },
        };
        let reason = full.filled().unwrap_or(StopReason::DiskFull);
        let closed = self.encoder.close_after_full(reason)?;
        match status {
            RunStatus::Stopped(_) => Ok(closed),
            RunStatus::Completed => Err(full),
        }
    }

    #[cfg(test)]
    pub(crate) fn io(&self) -> &I {
        self.encoder.io()
    }
}
