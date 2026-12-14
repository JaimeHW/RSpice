//! The min/max pyramid above the chunks' level-1 summaries.
//!
//! Level 1 is 64-row buckets, stored in each `CHUNK`. Each level above folds 16 buckets of the level
//! below into one (level 2 is 1,024 rows, level 3 16,384, level 4 262,144, ...). Buckets are aligned
//! to absolute row multiples, so a bucket's rows never depend on chunking. A `SUMMARY` frame holds
//! 64 buckets of one level and is written when its 64th bucket completes; at the end every level
//! writes what it has, up to the first level whose whole run fits in one frame.

use crate::StoreError;
use crate::format::{
    FrameBuf, FrameKind, SUMMARY_FANOUT, SUMMARY_FRAME_BUCKETS, SUMMARY_HEADER_LEN, bucket_rows,
    canonical, fold_max, fold_min, summary_buckets_at, summary_crcs_len, summary_frame_rows,
};

const PAIRS: usize = 2 * SUMMARY_FRAME_BUCKETS;

/// One level's open frame.
struct Level {
    /// `(x_min, x_max)` per bucket.
    x: Vec<f64>,
    /// Signal-major `(min, max)` per bucket, `pairs` values per signal.
    values: Vec<f64>,
    /// Values each signal has room for: two per bucket, at most `PAIRS`. A level starts with room
    /// for one bucket and grows as its frame's buckets open, so a short run of many signals holds
    /// the buckets it has rather than 64 per signal.
    pairs: usize,
    /// Completed buckets in the open frame.
    buckets: usize,
    /// Children folded into the open bucket.
    children: u64,
    /// Frames of this level written so far.
    frames: u64,
}

impl Level {
    fn new(signals: usize) -> Self {
        Self {
            x: vec![f64::NAN; PAIRS],
            values: vec![f64::NAN; signals * 2],
            pairs: 2,
            buckets: 0,
            children: 0,
            frames: 0,
        }
    }

    /// Make room for bucket `bucket` of the open frame.
    fn hold_bucket(&mut self, signals: usize, bucket: usize) {
        let needed = 2 * (bucket + 1);
        if needed <= self.pairs {
            return;
        }
        let pairs = needed.next_power_of_two().min(PAIRS);
        let mut values = vec![f64::NAN; signals * pairs];
        for (grown, held) in values
            .chunks_exact_mut(pairs)
            .zip(self.values.chunks_exact(self.pairs))
        {
            grown[..self.pairs].copy_from_slice(held);
        }
        self.values = values;
        self.pairs = pairs;
    }
}

/// One stored bucket: its x range and each signal's `(min, max)`.
pub(crate) type StoredBucket = (f64, f64, Vec<f64>);

/// The writer's summary levels 2 and up. Memory is one frame per level, of at most 64 buckets.
pub(crate) struct Pyramid {
    signals: usize,
    /// `levels[0]` is level 2.
    levels: Vec<Level>,
    /// The bucket being folded upward: `(min, max)` per signal.
    child: Vec<f64>,
}

impl Pyramid {
    pub(crate) fn new(signals: usize) -> Self {
        Self {
            signals,
            levels: Vec::new(),
            child: vec![f64::NAN; 2 * signals],
        }
    }

    /// The child buffer to fill with one level-1 bucket's `(min, max)` per signal before
    /// [`Self::push_level1`].
    pub(crate) fn child_mut(&mut self) -> &mut [f64] {
        &mut self.child
    }

    /// Fold the level-1 bucket in the child buffer, spanning `x_lo ..= x_hi`, into level 2 and up.
    pub(crate) fn push_level1(&mut self, x_lo: f64, x_hi: f64) {
        self.push(0, x_lo, x_hi);
    }

    fn push(&mut self, mut index: usize, mut x_lo: f64, mut x_hi: f64) {
        while self.fold_child(index, x_lo, x_hi) {
            let level = &self.levels[index];
            let at = 2 * (level.buckets - 1);
            x_lo = level.x[at];
            x_hi = level.x[at + 1];
            for signal in 0..self.signals {
                self.child[2 * signal] = level.values[signal * level.pairs + at];
                self.child[2 * signal + 1] = level.values[signal * level.pairs + at + 1];
            }
            index += 1;
        }
    }

    /// Fold the child bucket in the child buffer, spanning `x_lo ..= x_hi`, into level `index`'s
    /// open bucket; returns whether that completed the bucket.
    fn fold_child(&mut self, index: usize, x_lo: f64, x_hi: f64) -> bool {
        let Self {
            signals,
            levels,
            child,
        } = self;
        let signals = *signals;
        {
            if index == levels.len() {
                levels.push(Level::new(signals));
            }
            let level = &mut levels[index];
            debug_assert!(level.buckets < SUMMARY_FRAME_BUCKETS);
            let at = 2 * level.buckets;
            if level.children == 0 {
                level.hold_bucket(signals, level.buckets);
                level.x[at] = x_lo;
                level.x[at + 1] = x_hi;
                for signal in 0..signals {
                    level.values[signal * level.pairs + at] = child[2 * signal];
                    level.values[signal * level.pairs + at + 1] = child[2 * signal + 1];
                }
            } else {
                level.x[at] = fold_min(level.x[at], x_lo);
                level.x[at + 1] = fold_max(level.x[at + 1], x_hi);
                for signal in 0..signals {
                    let slot = signal * level.pairs + at;
                    level.values[slot] = fold_min(level.values[slot], child[2 * signal]);
                    level.values[slot + 1] =
                        fold_max(level.values[slot + 1], child[2 * signal + 1]);
                }
            }
            level.children += 1;
            if level.children < SUMMARY_FANOUT {
                return false;
            }
            level.children = 0;
            level.buckets += 1;
            true
        }
    }

    /// The pyramid a writer holds once it has folded `rows` rows (a whole number of level-1
    /// buckets), rebuilt from the buckets the segment already stores: `stored(level, first, end)`
    /// gives level `level`'s buckets over rows `first .. end`, each as `(x_lo, x_hi, (min, max)
    /// per signal)`, read from the chunks' level-1 summaries for level 1 and from the written
    /// `SUMMARY` frames above it.
    ///
    /// Each level's open frame is folded from at most 1,024 children: the level below's written
    /// frames since that open frame began, and the level below's own open frame, rebuilt first.
    /// The reads are therefore bounded by the pyramid's height, not by the rows.
    pub(crate) fn rebuild(
        signals: usize,
        rows: u64,
        stored: &mut dyn FnMut(u8, u64, u64) -> Result<Vec<StoredBucket>, StoreError>,
    ) -> Result<Self, StoreError> {
        let mut pyramid = Self::new(signals);
        let mut index = 0;
        while rows >= bucket_rows(index as u8 + 1) {
            let level = index as u8 + 2;
            let frame_rows = summary_frame_rows(level);
            let frames = rows / frame_rows;
            let start = frames * frame_rows;
            let mut children = Vec::new();
            if index == 0 {
                children = stored(1, start, rows)?;
            } else {
                let below = &pyramid.levels[index - 1];
                let below_start = below.frames * summary_frame_rows(level - 1);
                if start < below_start {
                    children = stored(level - 1, start, below_start)?;
                }
                let below = &pyramid.levels[index - 1];
                for bucket in 0..below.buckets {
                    let at = 2 * bucket;
                    let pairs = (0..signals)
                        .flat_map(|signal| {
                            let slot = signal * below.pairs + at;
                            [below.values[slot], below.values[slot + 1]]
                        })
                        .collect();
                    children.push((below.x[at], below.x[at + 1], pairs));
                }
            }
            let expected = (rows - start) / bucket_rows(level - 1);
            if children.len() as u64 != expected
                || children
                    .iter()
                    .any(|(_, _, pairs)| pairs.len() != 2 * signals)
            {
                return Err(StoreError::corrupt(
                    0,
                    format!(
                        "the segment's level-{} summaries do not cover its rows",
                        level - 1
                    ),
                ));
            }
            pyramid.levels.push(Level::new(signals));
            pyramid.levels[index].frames = frames;
            for (x_lo, x_hi, pairs) in children {
                pyramid.child.copy_from_slice(&pairs);
                pyramid.fold_child(index, x_lo, x_hi);
            }
            index += 1;
        }
        Ok(pyramid)
    }

    /// Whether level `index`'s open frame holds all its buckets.
    pub(crate) fn is_full(&self, index: usize) -> bool {
        self.levels[index].buckets == SUMMARY_FRAME_BUCKETS
    }

    pub(crate) fn levels(&self) -> usize {
        self.levels.len()
    }

    /// Close level `index`'s partial bucket, folding it upward. Returns whether the level has
    /// buckets to write.
    pub(crate) fn close(&mut self, index: usize) -> bool {
        let level = &mut self.levels[index];
        if level.children > 0 {
            level.children = 0;
            level.buckets += 1;
            let at = 2 * (level.buckets - 1);
            let (x_lo, x_hi) = (level.x[at], level.x[at + 1]);
            for signal in 0..self.signals {
                self.child[2 * signal] = level.values[signal * level.pairs + at];
                self.child[2 * signal + 1] = level.values[signal * level.pairs + at + 1];
            }
            self.push(index + 1, x_lo, x_hi);
        }
        self.levels[index].buckets > 0
    }

    /// Frames level `index` has written.
    pub(crate) fn frames(&self, index: usize) -> u64 {
        self.levels[index].frames
    }

    /// Encode level `index`'s open frame (`rows` rows from `first_row`) and start its next frame.
    /// Returns the frame's x range.
    pub(crate) fn encode(
        &mut self,
        index: usize,
        first_row: u64,
        rows: u64,
        frame: &mut FrameBuf,
    ) -> (f64, f64) {
        let level = &mut self.levels[index];
        let buckets = level.buckets;
        let (mut x_min, mut x_max) = (f64::NAN, f64::NAN);
        frame.begin(FrameKind::Summary, 0);
        frame.put_u8(index as u8 + 2);
        frame.put(&[0, 0, 0]);
        frame.put_u32(buckets as u32);
        frame.put_u64(level.frames);
        frame.put_u64(first_row);
        frame.put_u64(rows);
        frame.put_zeros(summary_crcs_len(self.signals));
        for &value in &level.x[..2 * buckets] {
            frame.put_f64(value);
        }
        for pair in level.x[..2 * buckets].chunks_exact(2) {
            x_min = fold_min(x_min, pair[0]);
            x_max = fold_max(x_max, pair[1]);
        }
        for signal in 0..self.signals {
            let at = signal * level.pairs;
            for &value in &level.values[at..at + 2 * buckets] {
                frame.put_f64(value);
            }
        }
        frame.patch_region_crcs(
            SUMMARY_HEADER_LEN,
            summary_buckets_at(self.signals),
            1 + self.signals,
            16 * buckets,
        );
        level.frames += 1;
        level.buckets = 0;
        (canonical(x_min), canonical(x_max))
    }
}
