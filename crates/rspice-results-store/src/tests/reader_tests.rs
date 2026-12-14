//! Reading back what the writer wrote, and what a crash at any point leaves readable.

use std::io;

use super::support::{meta, mixed_schema, rows, u64_at, walk};
use crate::format::{FRAME_HEADER_LEN, FrameKind, POINTERS_AT};
use crate::{
    ColumnDigest, MemoryIo, RunStatus, Schema, SegmentIo, SegmentReader, SegmentState,
    SegmentWriter, Signal, SignalKind, StopReason,
};

/// A segment I/O that logs every mutation, so a test can rebuild the bytes a crash at any point
/// would leave, including a write torn halfway.
#[derive(Default)]
pub(crate) struct RecordingIo {
    current: MemoryIo,
    pub(crate) log: Vec<Op>,
}

#[derive(Clone)]
pub(crate) enum Op {
    Write(u64, Vec<u8>),
    Truncate(u64),
}

impl SegmentIo for RecordingIo {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.current.read_at(offset, buf)
    }
    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.log.push(Op::Write(offset, data.to_vec()));
        self.current.write_at(offset, data)
    }
    fn truncate(&mut self, len: u64) -> io::Result<()> {
        self.log.push(Op::Truncate(len));
        self.current.truncate(len)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn size(&self) -> io::Result<u64> {
        self.current.size()
    }
}

/// Every state a crash could leave: after each logged operation, and with each write half done.
pub(crate) fn crash_states(log: &[Op]) -> Vec<Vec<u8>> {
    let mut states = Vec::new();
    let mut io = MemoryIo::new();
    for op in log {
        match op {
            Op::Write(offset, data) => {
                let mut torn = io.clone();
                torn.write_at(*offset, &data[..data.len() / 2]).unwrap();
                states.push(torn.into_bytes());
                io.write_at(*offset, data).unwrap();
            }
            Op::Truncate(len) => io.truncate(*len).unwrap(),
        }
        states.push(io.bytes().to_vec());
    }
    states
}

fn bits(values: &[f64]) -> Vec<u64> {
    values.iter().map(|v| v.to_bits()).collect()
}

/// Open `bytes` and check that every readable row is the row written at that position.
fn readable_prefix(bytes: &[u8], x: &[f64], values: &[f64], slots: usize) -> Option<u64> {
    let reader = SegmentReader::open(MemoryIo::from_bytes(bytes.to_vec())).ok()?;
    let rows = reader.rows();
    let count = rows as usize;
    assert!(
        count <= x.len(),
        "{count} readable rows of {} written",
        x.len()
    );
    assert_eq!(bits(&reader.read_x(0, count).unwrap()), bits(&x[..count]));
    for slot in 0..slots {
        let column: Vec<f64> = (0..count).map(|row| values[row * slots + slot]).collect();
        assert_eq!(
            bits(&reader.read_slot(slot, 0, count).unwrap()),
            bits(&column),
            "slot {slot}"
        );
    }
    Some(rows)
}

#[test]
fn every_row_reads_back_bit_for_bit_with_the_status_and_digest() {
    let schema = mixed_schema();
    let slots = schema.slots();
    let (x, values) = rows(5000, slots, 1);
    let mut writer = SegmentWriter::with_chunk_rows(MemoryIo::new(), &schema, &meta(), 64).unwrap();
    writer.push_rows(&x, &values).unwrap();
    let status = RunStatus::Stopped(StopReason::Failed("timestep too small".into()));
    let (receipt, io) = writer.finish(status.clone()).unwrap();
    let bytes = io.bytes().to_vec();
    let reader = SegmentReader::open(io).unwrap();
    assert_eq!(
        reader.state(),
        &SegmentState::Complete {
            status,
            digest: receipt.digest
        }
    );
    assert_eq!(reader.schema(), &schema);
    assert_eq!(reader.run_meta(), &meta());
    assert_eq!(reader.rows(), 5000);
    assert_eq!(reader.digest().unwrap(), receipt.digest);
    assert_eq!(readable_prefix(&bytes, &x, &values, slots), Some(5000));
    // A window that crosses chunk boundaries.
    assert_eq!(
        bits(&reader.read_slot(2, 60, 200).unwrap()),
        bits(
            &values[60 * slots..260 * slots]
                .iter()
                .skip(2)
                .step_by(slots)
                .copied()
                .collect::<Vec<_>>()
        )
    );
    assert!(reader.read_x(4990, 11).is_err());
    assert_eq!(reader.x_range(), Some((x[0], x[4999])));
}

/// A row of 5,000 slots: the writer's chunk buffers start below the 256-row chunk and grow as
/// rows arrive. Pushes of every size, and flushes of a part chunk before and after the buffers
/// grow, give the same bytes, and every row reads back.
#[test]
fn a_run_wider_than_the_writers_starting_buffers_reads_back_whatever_its_rows_arrive_in() {
    let schema = Schema {
        x: crate::Axis {
            name: "time".into(),
            unit: "s".into(),
        },
        signals: (0..5000)
            .map(|n| Signal::new(format!("v(n{n})"), "V", SignalKind::Real))
            .collect(),
    };
    let slots = schema.slots();
    let (x, values) = rows(600, slots, 3);
    let write = |take: usize, syncs: &[usize]| {
        let mut writer = SegmentWriter::create(MemoryIo::new(), &schema, &meta()).unwrap();
        let mut row = 0;
        while row < x.len() {
            let take = take.min(x.len() - row);
            if syncs.iter().any(|&s| s >= row && s < row + take) {
                writer.sync().unwrap();
            }
            writer
                .push_rows(
                    &x[row..row + take],
                    &values[row * slots..(row + take) * slots],
                )
                .unwrap();
            row += take;
        }
        let (receipt, io) = writer.finish(RunStatus::Completed).unwrap();
        (io.into_bytes(), receipt)
    };
    let (reference, receipt) = write(600, &[]);
    assert_eq!(receipt.chunks, 3, "two 256-row chunks and a part one");
    for (take, syncs) in [(1, &[][..]), (7, &[100, 200, 300, 599][..])] {
        let (bytes, other) = write(take, syncs);
        assert_eq!(other, receipt);
        assert!(bytes == reference, "pushes of {take} changed the bytes");
    }
    assert_eq!(readable_prefix(&reference, &x, &values, slots), Some(600));
}

#[test]
fn chunk_by_chunk_reads_cover_every_row_once_bit_for_bit() {
    let schema = mixed_schema();
    let slots = schema.slots();
    let (x, values) = rows(1000, slots, 7);
    let mut writer = SegmentWriter::with_chunk_rows(MemoryIo::new(), &schema, &meta(), 64).unwrap();
    writer.push_rows(&x, &values).unwrap();
    let (_, io) = writer.finish(RunStatus::Completed).unwrap();
    let reader = SegmentReader::open(io).unwrap();
    let spans = reader.chunk_spans().collect::<Vec<_>>();
    assert_eq!(spans.len(), 1000usize.div_ceil(64));
    let (mut chunk_x, mut chunk_slot) = (Vec::new(), Vec::new());
    let mut next = 0u64;
    for (chunk, &(first, rows)) in spans.iter().enumerate() {
        assert_eq!(first, next);
        next += rows as u64;
        reader.read_chunk_x(chunk, &mut chunk_x).unwrap();
        assert_eq!(bits(&chunk_x), bits(&x[first as usize..next as usize]));
        for slot in 0..slots {
            reader
                .read_chunk_slot(chunk, slot, &mut chunk_slot)
                .unwrap();
            assert_eq!(
                bits(&chunk_slot),
                bits(&reader.read_slot(slot, first, rows).unwrap())
            );
        }
    }
    assert_eq!(next, 1000);
    assert!(reader.read_chunk_x(spans.len(), &mut chunk_x).is_err());
    assert!(reader.read_chunk_slot(0, slots, &mut chunk_slot).is_err());
}

#[test]
fn a_segment_cut_at_any_byte_reads_as_a_prefix_of_its_rows() {
    let schema = mixed_schema();
    let slots = schema.slots();
    let (x, values) = rows(300, slots, 2);
    let mut writer = SegmentWriter::with_chunk_rows(MemoryIo::new(), &schema, &meta(), 64).unwrap();
    writer.push_rows(&x, &values).unwrap();
    let (_, io) = writer.finish(RunStatus::Completed).unwrap();
    let bytes = io.into_bytes();
    let mut last = 0;
    let mut opened = 0;
    for cut in 0..=bytes.len() {
        if let Some(rows) = readable_prefix(&bytes[..cut], &x, &values, slots) {
            assert!(
                rows >= last,
                "cutting later never loses rows ({rows} < {last} at {cut})"
            );
            last = rows;
            opened += 1;
        } else {
            assert_eq!(
                opened, 0,
                "once the schema is whole every cut opens (failed at {cut})"
            );
        }
    }
    assert_eq!(last, 300);
}

#[test]
fn a_crash_at_any_write_including_during_syncs_reads_as_a_prefix() {
    let schema = mixed_schema();
    let slots = schema.slots();
    let (x, values) = rows(700, slots, 3);
    let mut writer =
        SegmentWriter::with_chunk_rows(RecordingIo::default(), &schema, &meta(), 64).unwrap();
    for row in 0..700 {
        writer
            .push_row(x[row], &values[row * slots..(row + 1) * slots])
            .unwrap();
        if row % 37 == 5 {
            writer.sync().unwrap();
        }
    }
    let (_, io) = writer.finish(RunStatus::Completed).unwrap();
    let states = crash_states(&io.log);
    assert!(states.len() > 40);
    let mut most = 0;
    for state in &states {
        most = most.max(readable_prefix(state, &x, &values, slots).unwrap_or(0));
    }
    assert_eq!(most, 700);
    // A crash right after a sync keeps every row pushed before it.
    let mut writer = SegmentWriter::with_chunk_rows(MemoryIo::new(), &schema, &meta(), 64).unwrap();
    writer.push_rows(&x[..100], &values[..100 * slots]).unwrap();
    writer.sync().unwrap();
    assert_eq!(
        readable_prefix(writer.io().bytes(), &x, &values, slots),
        Some(100)
    );
}

#[test]
fn the_superblock_names_an_index_only_once_a_flush_made_it_durable() {
    let schema = mixed_schema();
    let slots = schema.slots();
    let (x, values) = rows(64 * 70, slots, 6);
    let mut writer = SegmentWriter::with_chunk_rows(MemoryIo::new(), &schema, &meta(), 64).unwrap();
    // 70 chunks: an index after the 64th.
    writer.push_rows(&x, &values).unwrap();
    let index = walk(writer.io().bytes())
        .iter()
        .find(|frame| frame.kind == FrameKind::Index)
        .map(|frame| frame.offset)
        .unwrap();
    let pointer = |bytes: &[u8]| {
        (
            u64_at(bytes, POINTERS_AT as usize),
            u64_at(bytes, POINTERS_AT as usize + 8),
        )
    };
    assert_eq!(pointer(writer.io().bytes()), (0, 0));
    writer.sync().unwrap();
    assert_eq!(pointer(writer.io().bytes()), (index, 64 * 64));
    assert_eq!(
        readable_prefix(writer.io().bytes(), &x, &values, slots),
        Some(64 * 70)
    );
}

#[test]
fn a_superblock_naming_lost_or_garbage_bytes_opens_as_the_longest_prefix() {
    let schema = mixed_schema();
    let slots = schema.slots();
    let (x, values) = rows(64 * 70, slots, 8);
    let mut writer = SegmentWriter::with_chunk_rows(MemoryIo::new(), &schema, &meta(), 64).unwrap();
    writer.push_rows(&x, &values).unwrap();
    writer.sync().unwrap();
    let bytes = writer.io().bytes().to_vec();
    let index = walk(&bytes)
        .iter()
        .find(|frame| frame.kind == FrameKind::Index)
        .map(|frame| frame.offset as usize)
        .unwrap();
    assert_eq!(u64_at(&bytes, POINTERS_AT as usize), index as u64);
    // A power loss kept the superblock but not the index it names, nor anything after it.
    assert_eq!(
        readable_prefix(&bytes[..index], &x, &values, slots),
        Some(64 * 64)
    );
    // The index reached the disk as garbage, while later frames survived: the scan stops there.
    let mut garbage = bytes.clone();
    garbage[index + 16..index + 64].fill(0xa5);
    assert_eq!(readable_prefix(&garbage, &x, &values, slots), Some(64 * 64));
    // The superblock names a point past the end of the file.
    let mut past = bytes.clone();
    let at = POINTERS_AT as usize;
    past[at..at + 8].copy_from_slice(&(bytes.len() as u64 + 4096).to_le_bytes());
    assert_eq!(readable_prefix(&past, &x, &values, slots), Some(64 * 70));
}

#[test]
fn an_index_naming_a_chunk_that_never_reached_the_disk_opens_as_the_prefix_before_it() {
    let schema = mixed_schema();
    let slots = schema.slots();
    let (x, values) = rows(64 * 70, slots, 9);
    let mut writer = SegmentWriter::with_chunk_rows(MemoryIo::new(), &schema, &meta(), 64).unwrap();
    writer.push_rows(&x, &values).unwrap();
    writer.sync().unwrap();
    let bytes = writer.io().bytes().to_vec();
    let frames = walk(&bytes);
    let index = frames
        .iter()
        .find(|frame| frame.kind == FrameKind::Index)
        .unwrap();
    assert_eq!(u64_at(&bytes, POINTERS_AT as usize), index.offset);
    // The superblock and the index it names reached the disk; the eleventh chunk, which the index
    // names, did not, and its bytes are garbage.
    let chunk = frames
        .iter()
        .filter(|frame| frame.kind == FrameKind::Chunk)
        .nth(10)
        .unwrap();
    assert!(chunk.offset < index.offset);
    let mut garbage = bytes.clone();
    let middle = chunk.offset as usize + FRAME_HEADER_LEN + chunk.payload.len() / 2;
    garbage[middle..middle + 16].fill(0xa5);
    assert_eq!(readable_prefix(&garbage, &x, &values, slots), Some(10 * 64));
    let reader = SegmentReader::open(MemoryIo::from_bytes(garbage)).unwrap();
    assert_eq!(reader.state(), &SegmentState::Recovered);
    // A chunk the index names that holds the provisional copy an earlier flush left there.
    let mut stale = bytes.clone();
    // The flags byte follows the magic and the kind.
    stale[chunk.offset as usize + 5] |= crate::format::FLAG_PARTIAL;
    let header: [u8; FRAME_HEADER_LEN] = stale[chunk.offset as usize..][..FRAME_HEADER_LEN]
        .try_into()
        .unwrap();
    let crc = crate::format::frame_crc(&header, &chunk.payload);
    let crc_at = chunk.offset as usize + FRAME_HEADER_LEN - 4;
    stale[crc_at..crc_at + 4].copy_from_slice(&crc.to_le_bytes());
    assert_eq!(readable_prefix(&stale, &x, &values, slots), Some(10 * 64));
}

#[test]
fn a_damaged_superblock_pointer_falls_back_to_scanning() {
    let schema = mixed_schema();
    let slots = schema.slots();
    let (x, values) = rows(4500, slots, 4);
    let mut writer = SegmentWriter::with_chunk_rows(MemoryIo::new(), &schema, &meta(), 64).unwrap();
    writer.push_rows(&x, &values).unwrap();
    let (receipt, io) = writer.finish(RunStatus::Completed).unwrap();
    let mut bytes = io.into_bytes();
    for garbage in [12345u64, 7, u64::MAX] {
        let at = POINTERS_AT as usize;
        bytes[at..at + 8].copy_from_slice(&garbage.to_le_bytes());
        bytes[at + 16..at + 24].copy_from_slice(&garbage.to_le_bytes());
        let reader = SegmentReader::open(MemoryIo::from_bytes(bytes.clone())).unwrap();
        assert_eq!(reader.rows(), 4500);
        assert_eq!(
            reader.state(),
            &SegmentState::Complete {
                status: RunStatus::Completed,
                digest: receipt.digest
            }
        );
    }
}

/// Counts reads, to show what opening a segment costs.
struct CountingIo(MemoryIo, std::cell::Cell<usize>);

impl SegmentIo for CountingIo {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.1.set(self.1.get() + 1);
        self.0.read_at(offset, buf)
    }
    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.0.write_at(offset, data)
    }
    fn truncate(&mut self, len: u64) -> io::Result<()> {
        self.0.truncate(len)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn size(&self) -> io::Result<u64> {
        self.0.size()
    }
}

#[test]
fn a_complete_segment_opens_from_end_whatever_its_length() {
    let schema = mixed_schema();
    let slots = schema.slots();
    let mut opened = Vec::new();
    for chunks in [3, 70, 700] {
        let (x, values) = rows(64 * chunks, slots, 7);
        let mut writer =
            SegmentWriter::with_chunk_rows(MemoryIo::new(), &schema, &meta(), 64).unwrap();
        writer.push_rows(&x, &values).unwrap();
        let (receipt, io) = writer.finish(RunStatus::Completed).unwrap();
        let reader = SegmentReader::open(CountingIo(io, Default::default())).unwrap();
        assert_eq!(reader.rows(), 64 * chunks as u64);
        assert!(
            matches!(reader.state(), SegmentState::Complete { digest, .. } if *digest == receipt.digest)
        );
        opened.push(reader.io().1.get());
    }
    assert!(opened.iter().all(|&reads| reads == opened[0]), "{opened:?}");
}

#[test]
fn foreign_bytes_are_refused() {
    assert!(SegmentReader::open(MemoryIo::from_bytes(vec![0; 10])).is_err());
    assert!(SegmentReader::open(MemoryIo::from_bytes(vec![0; 200])).is_err());
}

/// A result digests a stored column by the digest its segment states, without reading a row: it
/// must be the digest the same column held in memory has, whatever chunks the run was cut into.
#[test]
fn every_column_states_the_digest_its_rows_have_in_memory() {
    let schema = mixed_schema();
    let slots = schema.slots();
    let (x, values) = rows(3000, slots, 5);
    let column =
        |slot: usize| -> Vec<f64> { values.iter().skip(slot).step_by(slots).copied().collect() };
    for chunk_rows in [64, 1024] {
        let mut writer =
            SegmentWriter::with_chunk_rows(MemoryIo::new(), &schema, &meta(), chunk_rows).unwrap();
        writer.push_rows(&x, &values).unwrap();
        let (_, io) = writer.finish(RunStatus::Completed).unwrap();
        let reader = SegmentReader::open(io).unwrap();
        assert_eq!(reader.column_digest(0), Some(ColumnDigest::of(&x)));
        for slot in 0..slots {
            assert_eq!(
                reader.column_digest(slot + 1),
                Some(ColumnDigest::of(&column(slot))),
                "slot {slot} in chunks of {chunk_rows}"
            );
        }
        assert_eq!(reader.column_digest(slots + 1), None);
    }
}

#[test]
fn a_column_differing_only_in_a_signed_zero_or_a_nan_payload_has_one_digest_in_two_segments() {
    let schema = mixed_schema();
    let slots = schema.slots();
    let (x, mut values) = rows(300, slots, 11);
    let write = |values: &[f64]| {
        let mut writer =
            SegmentWriter::with_chunk_rows(MemoryIo::new(), &schema, &meta(), 64).unwrap();
        writer.push_rows(&x, values).unwrap();
        let (receipt, io) = writer.finish(RunStatus::Completed).unwrap();
        (
            receipt.digest,
            SegmentReader::open(io).unwrap().column_digest(1),
        )
    };
    values[5 * slots] = 0.0;
    values[7 * slots] = f64::NAN;
    let (segment, column) = write(&values);
    values[5 * slots] = -0.0;
    values[7 * slots] = f64::from_bits(0xfff8_0000_0000_0001);
    let (other_segment, other_column) = write(&values);
    assert_ne!(
        segment, other_segment,
        "a segment's name follows every stored bit"
    );
    assert_eq!(column, other_column);
    assert!(column.is_some());
}
