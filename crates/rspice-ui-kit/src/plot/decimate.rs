//! Trace decimation — per-pixel-column min/max envelopes, cached.
//!
//! Stroking a million-point transient directly would tessellate a million
//! segments per frame. Instead each trace is reduced to at most two points
//! per pixel column (the column's min and max, in encounter order, which
//! preserves the drawn envelope exactly). The reduction is a single O(n)
//! pass and is cached keyed by (data identity, column count, x-range), so a
//! steady view costs only the cheap data→screen transform per frame.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

mod blocks;

use rspice_results::waveform::{ColumnTile, Fetched, ViewTile};

use super::sample::{LogicalView, SweepClass, SweepShape, XOrientation};
use super::scale::XScale;
#[cfg(test)]
use rspice_results::sampling::sample_at_with;
pub use rspice_results::sampling::{SampleInterpolation, sample_at};

/// The columns a plot `width` points wide is decimated into at `pixels_per_point`: one per
/// device pixel, so a dense trace at 250 % draws as a solid stroke and a stored trace is read at
/// the screen's resolution, rounded up to a multiple of 64 so a live window resize reuses the
/// envelopes it cached instead of reducing every trace every frame.
pub fn display_columns(width: f32, pixels_per_point: f32) -> usize {
    ((width * pixels_per_point).ceil().max(0.0) as usize).next_multiple_of(64)
}

/// Cache of decimated envelopes. Owned by the results workspace state;
/// cleared wholesale when the data version changes.
#[derive(Debug, Clone)]
pub struct DecimationCache {
    /// Everything the cache holds, behind one allocation: the cache sits
    /// inline in the results workspace's state, whose size is budgeted.
    held: Box<Held>,
    /// Retained source identity when trace keys are scoped to a source owner.
    source: Option<rspice_vocabulary::source_revision::SourceRevision>,
    /// Data version the cache contents belong to.
    version: u64,
    /// Frame tick, advanced once per frame by `ensure_version` — eviction
    /// keeps entries the current frame touched instead of nuking the hot
    /// working set.
    tick: u64,
    /// Hard resident-memory budget for reconstructable display envelopes.
    byte_capacity: usize,
    resident_bytes: usize,
}

#[derive(Debug, Clone, Default)]
struct Held {
    map: HashMap<CacheKey, Entry>,
    /// The key of each envelope by when it was last read, least recently
    /// first: what eviction takes from, without looking at the rest.
    order: BTreeMap<u64, CacheKey>,
    /// Counts the reads, so each envelope's place in `order` is its own.
    reads: u64,
    /// Block extrema of the long ascending traces the last frames reduced,
    /// so a pan or zoom re-reduces them a block at a time. Each is about a
    /// twentieth of its trace's values. Cached pictures can be painted
    /// repeatedly between uses without reducing the traces again.
    blocks: HashMap<u64, (Arc<blocks::BlockIndex>, u64)>,
    indexed_at: u64,
    /// The envelopes of each picture drawn off the frame, taken in whole,
    /// with the frame that last drew from them.
    kept: Vec<(Arc<Kept>, u64)>,
    #[cfg(any(test, feature = "test-support"))]
    work: DecimationWork,
}

/// The envelopes one picture drawn off the frame reads, gathered off the
/// frame so the frame takes them in as one: a frame that shows a picture of
/// a hundred thousand curves touches none of their envelopes.
///
/// Their points lie end to end in a few large blocks, so the set is let go
/// a block at a time. Kept each on its own, a picture's 32,640 envelopes of
/// 16 KB, too large for the heap's small blocks, took 2.8 s to free, holding
/// the heap all the while, and the frames meanwhile waited on it.
///
/// A picture reading again the envelopes a picture before it kept shares
/// their blocks rather than copying them, as the envelopes were shared when
/// each was its own: a new Y axis over a hundred thousand curves holds one
/// copy of their envelopes, not two.
#[derive(Debug, Default)]
pub(super) struct Kept {
    map: HashMap<CacheKey, Slot>,
    blocks: Vec<Arc<Vec<[f64; 2]>>>,
    /// The block being filled, while the set is gathered.
    filling: Option<usize>,
    /// Where each block shared from another set lies in `blocks`, by its
    /// address, while the set is gathered.
    shared: HashMap<usize, usize>,
    /// What they hold the cache to.
    bytes: usize,
}

/// Where one kept envelope lies: its block, and its points there.
#[derive(Debug, Clone, Copy)]
pub(super) struct Slot {
    block: usize,
    start: usize,
    len: usize,
}

/// The points a block of kept envelopes is made for: 2 MiB, past what the
/// heap hands out of its own pages, so each block is a free of its own.
const BLOCK_POINTS: usize = (2 << 20) / size_of::<[f64; 2]>();

impl Kept {
    /// The envelope `kept` keeps under `key`.
    pub(super) fn get(kept: &Arc<Self>, key: EnvelopeKey) -> Option<Envelope> {
        kept.map
            .get(&key.0)
            .map(|slot| Envelope::Kept(Arc::clone(kept), *slot))
    }

    /// The points of the envelope at `slot`.
    fn envelope(&self, slot: Slot) -> &[[f64; 2]] {
        if slot.len == 0 {
            return &[];
        }
        &self.blocks[slot.block][slot.start..slot.start + slot.len]
    }

    /// Keep `envelope` under `key`: in the block it lies in when another set
    /// keeps it, or else a copy after the envelopes kept before it.
    pub(super) fn keep(&mut self, key: EnvelopeKey, envelope: &Envelope) {
        let slot = match envelope {
            Envelope::Kept(from, slot) if slot.len > 0 => self.share(from, *slot),
            _ => self.copy(envelope),
        };
        self.note(key.0, slot);
    }

    /// `slot` of `from`, read in `from`'s own block.
    fn share(&mut self, from: &Self, slot: Slot) -> Slot {
        let block = &from.blocks[slot.block];
        let blocks = &mut self.blocks;
        let at = *self
            .shared
            .entry(Arc::as_ptr(block) as usize)
            .or_insert_with(|| {
                blocks.push(Arc::clone(block));
                blocks.len() - 1
            });
        Slot { block: at, ..slot }
    }

    /// A copy of `points` after the envelopes this set copied before them.
    fn copy(&mut self, points: &[[f64; 2]]) -> Slot {
        let mut slot = Slot {
            block: 0,
            start: 0,
            len: points.len(),
        };
        if points.is_empty() {
            return slot;
        }
        let room = self.filling.filter(|at| {
            Arc::get_mut(&mut self.blocks[*at])
                .is_some_and(|block| block.capacity() - block.len() >= points.len())
        });
        let at = room.unwrap_or_else(|| {
            self.blocks
                .push(Arc::new(Vec::with_capacity(BLOCK_POINTS.max(points.len()))));
            self.blocks.len() - 1
        });
        self.filling = Some(at);
        if let Some(block) = Arc::get_mut(&mut self.blocks[at]) {
            slot.block = at;
            slot.start = block.len();
            block.extend_from_slice(points);
        }
        slot
    }

    /// Hold `slot` under `key`, in place of what was held there.
    fn note(&mut self, key: CacheKey, slot: Slot) {
        if let Some(replaced) = self.map.insert(key, slot) {
            self.bytes = self.bytes.saturating_sub(kept_bytes(replaced.len));
        }
        self.bytes = self.bytes.saturating_add(kept_bytes(slot.len));
    }

    /// The points of each envelope kept.
    #[cfg(test)]
    pub(super) fn points(&self) -> Vec<usize> {
        self.map.values().map(|slot| slot.len).collect()
    }

    /// Keep everything `other` keeps too, its blocks as they are.
    pub(super) fn extend(&mut self, mut other: Self) {
        if other.map.len() > self.map.len() {
            std::mem::swap(self, &mut other);
        }
        let offset = self.blocks.len();
        self.blocks.append(&mut other.blocks);
        for (key, slot) in other.map {
            self.note(
                key,
                Slot {
                    block: slot.block + offset,
                    ..slot
                },
            );
        }
    }

    /// Done gathering: give back the room each block of its own was made
    /// with beyond its points, as the last is filled only in part, and copy
    /// out what it reads of a shared block it reads less than half of, so
    /// it never holds on to more of another set's blocks than it reads.
    pub(super) fn fit(&mut self) {
        let mut read = vec![0usize; self.blocks.len()];
        for slot in self.map.values() {
            if slot.len > 0 {
                read[slot.block] += slot.len;
            }
        }
        let sparse: Vec<usize> = std::mem::take(&mut self.shared)
            .into_values()
            .filter(|&at| 2 * read[at] < self.blocks[at].len())
            .collect();
        for at in sparse {
            let block = std::mem::take(&mut self.blocks[at]);
            let slots: Vec<(CacheKey, Slot)> = self
                .map
                .iter()
                .filter(|(_, slot)| slot.len > 0 && slot.block == at)
                .map(|(key, slot)| (*key, *slot))
                .collect();
            for (key, slot) in slots {
                let copied = self.copy(&block[slot.start..slot.start + slot.len]);
                self.map.insert(key, copied);
            }
        }
        self.filling = None;
        for block in &mut self.blocks {
            if let Some(block) = Arc::get_mut(block)
                && block.capacity() > block.len()
            {
                block.shrink_to_fit();
            }
        }
    }
}

/// An envelope a picture reads: one of the cache's own, or one of a
/// picture's kept envelopes, read in its block.
#[derive(Debug, Clone)]
pub(super) enum Envelope {
    Own(Arc<[[f64; 2]]>),
    Kept(Arc<Kept>, Slot),
}

impl std::ops::Deref for Envelope {
    type Target = [[f64; 2]];

    fn deref(&self) -> &[[f64; 2]] {
        match self {
            Self::Own(envelope) => envelope,
            Self::Kept(kept, slot) => kept.envelope(*slot),
        }
    }
}

impl From<Arc<[[f64; 2]]>> for Envelope {
    fn from(envelope: Arc<[[f64; 2]]>) -> Self {
        Self::Own(envelope)
    }
}

/// What one envelope of `points` kept with a picture holds the cache to.
pub(super) const fn kept_bytes(points: usize) -> usize {
    points * size_of::<[f64; 2]>() + size_of::<(CacheKey, Slot)>()
}

/// Let `kept` go, off the frame: a free a block.
fn release(kept: Arc<Kept>) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        // Without a thread it is freed here.
        let _ = std::thread::Builder::new()
            .name("plot envelopes".to_owned())
            .spawn(move || drop(kept));
    }
    #[cfg(target_arch = "wasm32")]
    drop(kept);
}

/// What the cache has done since it was made, for the frame-cost gates.
///
/// A steady or hovered frame is entitled to reuse every envelope it drew on
/// the frame before. Counting the rebuilds is how a gate holds it to that
/// without timing anything.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DecimationWork {
    /// Lookups answered from a retained envelope.
    pub hits: u64,
    /// Full-column passes building block extrema.
    pub index_builds: u64,
    /// Envelopes rebuilt for a new view.
    pub rebuilds: u64,
    /// Retained envelopes dropped to admit another.
    pub evictions: u64,
    /// Curves mapped and stroked into a plot's picture. A frame that keeps
    /// the picture it drew strokes none.
    pub strokes: u64,
}

#[cfg(any(test, feature = "test-support"))]
impl DecimationWork {
    /// The work done since `earlier` was read.
    #[must_use]
    pub const fn since(self, earlier: Self) -> Self {
        Self {
            hits: self.hits - earlier.hits,
            index_builds: self.index_builds - earlier.index_builds,
            rebuilds: self.rebuilds - earlier.rebuilds,
            evictions: self.evictions - earlier.evictions,
            strokes: self.strokes - earlier.strokes,
        }
    }
}

#[derive(Debug, Clone)]
struct Entry {
    envelope: Arc<[[f64; 2]]>,
    /// The frame that last drew it.
    last_used: u64,
    /// Its place in [`Held::order`].
    read: u64,
    /// Why a member of a band could not be read.
    unread: Option<Arc<str>>,
}

/// What an envelope of `points` holds the cache to: its points, its entry
/// and its place in the eviction order.
const fn entry_bytes(points: usize) -> usize {
    points * size_of::<[f64; 2]>() + size_of::<(CacheKey, Entry)>() + size_of::<(u64, CacheKey)>()
}

/// Which reduction produced an entry. Two of them answer different questions
/// about the same trace, so it belongs in the key.
#[derive(Debug, PartialEq, Eq, Hash, Clone, Copy)]
enum Reduction {
    /// X-ordered, read in source order.
    Ordered,
    /// X-ordered, read from the far end: a reverse sweep.
    OrderedReversed,
    /// Order-agnostic screen-cell walk: a locus or a multi-branch sweep.
    PixelCells,
    /// Per-column extremes of a whole set of curves; see
    /// [`DecimationCache::band`].
    Band,
    /// Per-pixel extremes from a results store's tiles; see
    /// [`DecimationCache::stored_series`].
    Tiles,
}

impl Reduction {
    /// Whether this reduction quantizes the Y axis too.
    fn reads_y(self) -> bool {
        matches!(self, Reduction::PixelCells)
    }
}

#[derive(Debug, PartialEq, Eq, Hash, Clone, Copy)]
struct CacheKey {
    trace: u64,
    columns: u32,
    x0_bits: u64,
    x1_bits: u64,
    /// Screen quantization of the Y axis. Only a cell reduction reads the Y
    /// projection, so an X-ordered trace deliberately keys these to zero:
    /// including a live autoscale bound would invalidate every envelope each
    /// time a pane refits, which is exactly the cost this cache exists to
    /// avoid.
    rows: u32,
    y0_bits: u64,
    y1_bits: u64,
    reduction: Reduction,
    /// Both scales place the column boundaries the reduction quantizes
    /// against, so a scale change is a different reduction of the same data.
    x_scale: XScale,
    y_scale: XScale,
}

/// The data→screen projection a decimated series is quantized against.
///
/// This mirrors `render`'s `mx`/`my` exactly. A reduction is only valid for
/// the projection that produced it, so every field belongs in the cache key.
#[derive(Debug, Clone, Copy)]
pub struct TraceView {
    pub x0: f64,
    pub x1: f64,
    pub y0: f64,
    pub y1: f64,
    pub x_scale: XScale,
    pub y_scale: XScale,
    pub columns: usize,
    pub rows: usize,
}

/// Entry bound for envelopes no frame is drawing any more.
///
/// It bounds the views the reader has left, never the one on screen. A frame
/// that draws more traces than this keeps every envelope it drew: with a hard
/// bound, a 500-run family read in a cycle missed on every lookup and rebuilt
/// every envelope on every repaint, a hover included. What the current frame
/// draws is bounded by the byte budget alone, which counts each entry's own
/// size beside its points.
const STALE_ENTRY_CAP: usize = 256;

/// Samples per column, across a trace's whole extent, from which its block
/// index pays for itself.
///
/// Building one reads the trace once more. A 100k-sample trace on a
/// 1 728-column strip holds about sixty samples a column, under one block, so
/// its index never skips anything and its first reduction cost 15% more than
/// reading the samples; a 5M-sample trace holds about 2 900, and its first
/// reduction cost 26% less and every pan frame after it a ninth.
const BLOCK_INDEX_SAMPLES_PER_COLUMN: usize = 256;

/// Drop even the last indexed set after this many frames without a
/// reduction. No index survives a source or data-version change.
const INDEX_IDLE_FRAMES: u64 = 120;

/// Default resident budget for reconstructable display envelopes.
///
/// Every entry here is derived data that costs one O(n) pass to rebuild, so
/// the budget buys latency, not correctness. A workstation can spare half a
/// gigabyte for it; a phone browser cannot — the whole WebAssembly heap is
/// often smaller than that, and the retained waveforms have to live in it too.
#[cfg(not(target_arch = "wasm32"))]
const DEFAULT_DISPLAY_CACHE_MIB: u32 = 512;
#[cfg(target_arch = "wasm32")]
const DEFAULT_DISPLAY_CACHE_MIB: u32 = 96;

const DEFAULT_BYTE_CAPACITY: usize = DEFAULT_DISPLAY_CACHE_MIB as usize * 1024 * 1024;

impl Default for DecimationCache {
    fn default() -> Self {
        Self {
            held: Box::default(),
            source: None,
            version: 0,
            tick: 0,
            byte_capacity: DEFAULT_BYTE_CAPACITY,
            resident_bytes: 0,
        }
    }
}

impl DecimationCache {
    /// A cache holding its envelopes to `bytes`.
    #[cfg(test)]
    pub(super) fn with_byte_capacity(bytes: usize) -> Self {
        Self {
            byte_capacity: bytes,
            ..Self::default()
        }
    }

    /// Everything the cache has done since it was made.
    #[cfg(any(test, feature = "test-support"))]
    pub fn work(&self) -> DecimationWork {
        self.held.work
    }

    /// Bind logical trace keys to their current source before reading them.
    /// A restored source or an edited clone can reuse numeric IDs and versions;
    /// retaining this small revision prevents either from reusing old samples.
    pub fn ensure_source(&mut self, source: &rspice_vocabulary::source_revision::SourceRevision) {
        if self.source.as_ref() != Some(source) {
            self.invalidate();
            self.source = Some(source.clone());
        }
    }

    /// Discard derived samples while preserving the configured memory budget.
    pub fn invalidate(&mut self) {
        self.held.map.clear();
        self.held.order.clear();
        self.held.blocks.clear();
        for (kept, _) in self.held.kept.drain(..) {
            release(kept);
        }
        self.resident_bytes = 0;
    }

    /// Drop everything if `version` differs from the cached one (new run /
    /// new analysis selection), and advance the frame tick.
    pub fn ensure_version(&mut self, version: u64) {
        if self.version != version {
            self.invalidate();
            self.version = version;
        }
        // Keep just the last indexed frame's set. An intervening repaint
        // of a cached picture touches no curves. Expiring the set on that
        // repaint forced a full scan of every trace at the next pan.
        if !self.held.blocks.is_empty() {
            let age = self.tick.wrapping_sub(self.held.indexed_at);
            if age == 0 {
                self.held.blocks.retain(|_, (_, used)| *used == self.tick);
            } else if age >= INDEX_IDLE_FRAMES {
                self.held.blocks.clear();
            }
        }
        self.tick = self.tick.wrapping_add(1);
    }

    /// Make room for an envelope of `incoming_bytes`, and say whether there
    /// is room: none when every envelope held was drawn this frame and the
    /// budget is spent.
    fn evict_to_fit(&mut self, incoming_bytes: usize) -> bool {
        // Past the budget, the pictures' envelopes this frame has not drawn
        // from give way first, each picture's whole.
        if self.resident_bytes.saturating_add(incoming_bytes) > self.byte_capacity {
            self.release_kept_not_drawn();
        }
        let held = &mut *self.held;
        while let Some((&read, &oldest)) = held.order.first_key_value() {
            let over_budget =
                self.resident_bytes.saturating_add(incoming_bytes) > self.byte_capacity;
            if !over_budget && held.map.len() < STALE_ENTRY_CAP {
                break;
            }
            // The least recently read envelope was drawn this frame only if
            // every one was. Past the stale bound alone, only an envelope
            // this frame has not drawn gives way; see `STALE_ENTRY_CAP`. Past
            // the budget the newcomer is turned away rather than one this
            // frame drew: a frame reading more envelopes than the budget holds
            // in the same order each time then keeps the part it read first,
            // where evicting in order left it with none of them.
            if held
                .map
                .get(&oldest)
                .is_some_and(|entry| entry.last_used == self.tick)
            {
                return !over_budget;
            }
            held.order.remove(&read);
            if let Some(removed) = held.map.remove(&oldest) {
                self.resident_bytes = self
                    .resident_bytes
                    .saturating_sub(entry_bytes(removed.envelope.len()));
                #[cfg(any(test, feature = "test-support"))]
                {
                    held.work.evictions += 1;
                }
            }
        }
        self.resident_bytes.saturating_add(incoming_bytes) <= self.byte_capacity
    }

    /// Fetch or compute a bounded display series for one trace at the given
    /// view. Full-resolution rendering deliberately bypasses this cache.
    ///
    /// `parametric` and `shape` select the reduction, and both are properties
    /// of the data, never of the user's display preference: a locus revisits X
    /// values and a hysteresis loop answers twice, so the X-ordered reductions
    /// would be answering a question those curves have no single answer to.
    /// See [`decimate_pixel_cells`]. A trace that declares no shape is read as
    /// ascending, which is what every caller meant before shapes existed.
    pub fn series(
        &mut self,
        trace_key: u64,
        x: &[f64],
        y: &[f64],
        view: TraceView,
        parametric: bool,
        shape: Option<&SweepShape>,
    ) -> Arc<[[f64; 2]]> {
        let key = EnvelopeKey::series(trace_key, view, parametric, shape).0;
        if let Some(hit) = self.lookup(&key) {
            return hit;
        }
        let ascending = shape.is_some_and(|shape| shape.class() == SweepClass::Ascending);
        let envelope: Arc<[[f64; 2]]> = if key.reduction == Reduction::Ordered
            && ascending
            && x.len().min(y.len()) >= view.columns * BLOCK_INDEX_SAMPLES_PER_COLUMN
        {
            // A long ascending trace is reduced a block at a time; the result
            // is the reference reduction's, point for point.
            self.block_index(trace_key, x, y)
                .and_then(|index| {
                    index.decimate_ascending(x, y, view.x0, view.x1, view.x_scale, view.columns)
                })
                .map_or_else(|| reduce(x, y, view, parametric, shape), Arc::from)
        } else {
            reduce(x, y, view, parametric, shape)
        };
        self.retain(key, &envelope);
        envelope
    }

    /// The envelope held under `key`, if one is: what a picture asks before
    /// it reduces anything, so a curve it already holds is not read again.
    pub(super) fn held(&mut self, key: EnvelopeKey) -> Option<Envelope> {
        self.lookup_envelope(&key.0)
    }

    /// Take in the envelopes a picture drawn off the frame reads, whole:
    /// nothing here touches each. Those of the pictures this frame has not
    /// drawn from go, as the envelopes of a view the reader left do; the
    /// picture's own keeps every envelope it reads.
    pub(super) fn keep_all(&mut self, kept: Kept) {
        self.release_kept_not_drawn();
        if kept.map.is_empty() {
            return;
        }
        let bytes = kept.bytes;
        let kept = Arc::new(kept);
        if bytes <= self.byte_capacity && self.evict_to_fit(bytes) {
            self.resident_bytes = self.resident_bytes.saturating_add(bytes);
            self.held.kept.push((kept, self.tick));
        } else {
            release(kept);
        }
    }

    /// The envelopes each picture drawn off the frame keeps, the latest
    /// last, for a picture made off the frame to read there.
    pub(super) fn kept_sets(&self) -> Vec<Arc<Kept>> {
        self.held
            .kept
            .iter()
            .map(|(kept, _)| Arc::clone(kept))
            .collect()
    }

    /// Let go of the pictures' envelopes this frame has not drawn from.
    fn release_kept_not_drawn(&mut self) {
        let tick = self.tick;
        let mut index = 0;
        while index < self.held.kept.len() {
            if self.held.kept[index].1 == tick {
                index += 1;
                continue;
            }
            let (kept, _) = self.held.kept.remove(index);
            self.resident_bytes = self.resident_bytes.saturating_sub(kept.bytes);
            release(kept);
        }
    }

    /// Count `curves` stroked into a picture.
    #[cfg_attr(not(any(test, feature = "test-support")), allow(unused_variables))]
    pub(super) fn stroked(&mut self, curves: usize) {
        #[cfg(any(test, feature = "test-support"))]
        {
            self.held.work.strokes += curves as u64;
        }
    }

    /// What the cache holds derived samples of: their source and data
    /// version. A picture drawn from them is of these samples only.
    pub(super) fn identity(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.version.hash(&mut hasher);
        format!("{:?}", self.source).hash(&mut hasher);
        hasher.finish()
    }

    /// [`Self::series`] of samples a results store keeps: the store's tile of
    /// the view, read without reading either column. The reader service
    /// reads it off the frame; until it has, a coarser tile it holds is drawn,
    /// and kept for no later frame, so the view sharpens as its own tile
    /// arrives. A curve that falls or turns round, which no tile holds, is
    /// read whole there and reduced as [`Self::series`] reduces one in memory.
    /// One that cannot be read is not drawn, and the reason comes with it.
    /// Without a `trace_key` the tile is asked for every frame.
    pub(super) fn stored_series(
        &mut self,
        trace_key: Option<u64>,
        stored: super::spec::StoredSamples<'_>,
        view: TraceView,
        parametric: bool,
        shape: Option<&SweepShape>,
    ) -> (Arc<[[f64; 2]]>, StoredRead) {
        let Some(trace_key) = trace_key else {
            return stored_envelope(stored, view, parametric, shape);
        };
        let key = EnvelopeKey::stored(trace_key, view, parametric, shape).0;
        if let Some(hit) = self.lookup(&key) {
            return (hit, StoredRead::Read);
        }
        let (envelope, read) = stored_envelope(stored, view, parametric, shape);
        if read == StoredRead::Read {
            self.retain(key, &envelope);
        }
        (envelope, read)
    }

    /// The budget the cache holds envelopes to, in bytes.
    pub(super) fn capacity(&self) -> usize {
        self.byte_capacity
    }

    /// The per-column extremes of a whole set of curves, for a pane that draws
    /// the members of a large family as the band they occupy.
    ///
    /// One row per screen column of `view`: the least and the greatest value
    /// any member takes in that column, or NaN in both where none has a
    /// sample to show. On a decade Y scale a value at or below zero has no
    /// place on screen and is left out, as the curve's own stroke leaves it.
    ///
    /// `band_key` names the member set, so a frame that finds the band cached
    /// reads none of the members' samples at all. A band whose stored members'
    /// tiles have not all arrived folds what has, and is kept once they have.
    pub fn band(
        &mut self,
        band_key: u64,
        members: &[BandMember<'_>],
        view: TraceView,
    ) -> Arc<[[f64; 2]]> {
        let key = band_cache_key(band_key, view);
        if let Some(hit) = self.lookup(&key) {
            return hit;
        }
        let (band, read) = band_columns(members, view);
        let band: Arc<[[f64; 2]]> = band.into();
        if read != StoredRead::Reading {
            self.retain(key, &band);
        }
        if let (StoredRead::Refused(reason), Some(entry)) = (read, self.held.map.get_mut(&key)) {
            entry.unread = Some(reason.into());
        }
        band
    }

    /// Why a member of the band kept under `band_key` for `view` could not
    /// be read, if one could not: the band is then of the others.
    pub fn band_unread(&self, band_key: u64, view: TraceView) -> Option<Arc<str>> {
        let kept = self.held.map.get(&band_cache_key(band_key, view))?;
        kept.unread.clone()
    }

    /// The band [`Self::band`] keeps under `band_key` for `view`, if it keeps
    /// one: a caller whose members' samples are costly to hand over asks
    /// first.
    pub fn held_band(&mut self, band_key: u64, view: TraceView) -> Option<Arc<[[f64; 2]]>> {
        self.lookup(&band_cache_key(band_key, view))
    }

    /// The block extrema of one trace, read now if no index of these very
    /// samples is held. An indexed frame retires the preceding frame's
    /// unused indices when it finishes.
    fn block_index(
        &mut self,
        trace_key: u64,
        x: &[f64],
        y: &[f64],
    ) -> Option<Arc<blocks::BlockIndex>> {
        let tick = self.tick;
        if !self
            .held
            .blocks
            .get(&trace_key)
            .is_some_and(|(index, _)| index.describes(x, y))
        {
            let index = Arc::new(blocks::BlockIndex::build(x, y)?);
            self.held.blocks.insert(trace_key, (index, tick));
            #[cfg(any(test, feature = "test-support"))]
            {
                self.held.work.index_builds += 1;
            }
        }
        self.held.indexed_at = tick;
        let (index, last_used) = self.held.blocks.get_mut(&trace_key)?;
        *last_used = tick;
        Some(Arc::clone(index))
    }

    /// The envelope held under `key`, wherever the cache holds it.
    fn lookup_envelope(&mut self, key: &CacheKey) -> Option<Envelope> {
        let held = &mut *self.held;
        let envelope = if let Some(hit) = held.map.get_mut(key) {
            hit.last_used = self.tick;
            held.reads += 1;
            held.order.remove(&hit.read);
            hit.read = held.reads;
            held.order.insert(hit.read, *key);
            Envelope::Own(Arc::clone(&hit.envelope))
        } else {
            let (envelope, last_used) =
                held.kept.iter_mut().rev().find_map(|(kept, last_used)| {
                    kept.map
                        .get(key)
                        .map(|slot| (Envelope::Kept(Arc::clone(kept), *slot), last_used))
                })?;
            *last_used = self.tick;
            envelope
        };
        #[cfg(any(test, feature = "test-support"))]
        {
            held.work.hits += 1;
        }
        Some(envelope)
    }

    /// [`Self::lookup_envelope`], as an envelope of its own: one a picture
    /// kept is copied out of its block once, and held from then on.
    fn lookup(&mut self, key: &CacheKey) -> Option<Arc<[[f64; 2]]>> {
        match self.lookup_envelope(key)? {
            Envelope::Own(envelope) => Some(envelope),
            kept @ Envelope::Kept(..) => {
                let envelope: Arc<[[f64; 2]]> = Arc::from(&*kept);
                self.hold(*key, &envelope);
                Some(envelope)
            }
        }
    }

    fn retain(&mut self, key: CacheKey, envelope: &Arc<[[f64; 2]]>) {
        #[cfg(any(test, feature = "test-support"))]
        {
            self.held.work.rebuilds += 1;
        }
        self.hold(key, envelope);
    }

    /// Hold `envelope` under `key`, if the budget has room for it.
    fn hold(&mut self, key: CacheKey, envelope: &Arc<[[f64; 2]]>) {
        let bytes = entry_bytes(envelope.len());
        if bytes <= self.byte_capacity && self.evict_to_fit(bytes) {
            let held = &mut *self.held;
            held.reads += 1;
            let read = held.reads;
            if let Some(replaced) = held.map.insert(
                key,
                Entry {
                    envelope: Arc::clone(envelope),
                    last_used: self.tick,
                    read,
                    unread: None,
                },
            ) {
                held.order.remove(&replaced.read);
                self.resident_bytes = self
                    .resident_bytes
                    .saturating_sub(entry_bytes(replaced.envelope.len()));
            }
            held.order.insert(read, key);
            self.resident_bytes = self.resident_bytes.saturating_add(bytes);
        }
    }
}

/// One member of a banded family, as [`DecimationCache::band`] reads it.
///
/// `parametric` and `shape` are the curve's data facts, exactly as
/// [`DecimationCache::series`] takes them: they decide whether the visible
/// window can be found by bisection or the whole curve has to be read.
#[derive(Debug, Clone, Copy)]
pub struct BandMember<'a> {
    pub x: &'a [f64],
    pub y: &'a [f64],
    pub parametric: bool,
    pub shape: Option<&'a SweepShape>,
    /// Samples a results store keeps, folded from its tile of the view rather than read; `x`
    /// and `y` are then empty.
    pub stored: Option<super::spec::StoredSamples<'a>>,
}

/// Fold every member's stroke into the per-column extremes of `view`.
///
/// A column reads every sample that falls in it, and also every segment that
/// crosses its centre, at the crossing: a member zoomed in past one sample
/// per column is still a continuous stroke, and its band must not fall apart
/// into the columns that happen to hold a sample. A hole breaks the stroke,
/// so it breaks the segment across it too.
///
/// The columns are the ones [`decimate_minmax`] quantizes against, so the
/// band's edge is where the members' own envelopes would have stroked it.
/// Where a band over `view` is kept.
fn band_cache_key(band_key: u64, view: TraceView) -> CacheKey {
    CacheKey {
        trace: band_key,
        columns: view.columns as u32,
        x0_bits: view.x0.to_bits(),
        x1_bits: view.x1.to_bits(),
        rows: 0,
        y0_bits: 0,
        y1_bits: 0,
        reduction: Reduction::Band,
        x_scale: view.x_scale,
        y_scale: view.y_scale,
    }
}

fn band_columns(members: &[BandMember<'_>], view: TraceView) -> (Vec<[f64; 2]>, StoredRead) {
    let columns = view.columns;
    let mut out = vec![[f64::NAN; 2]; columns];
    if columns == 0
        || !matches!(
            view.x1.partial_cmp(&view.x0),
            Some(std::cmp::Ordering::Greater)
        )
    {
        return (out, StoredRead::Read);
    }
    let mut complete = true;
    let mut unread = None;
    let width = columns as f64;
    let decade_y = view.y_scale == XScale::Log10;
    let mut fold = |column: usize, value: f64| {
        let cell = &mut out[column];
        // `f64::min` and `max` answer the other operand when one is NaN.
        cell[0] = cell[0].min(value);
        cell[1] = cell[1].max(value);
    };
    for member in members {
        // A stored member's tile holds each column's extremes; a view few
        // enough of its rows fall in is those rows, stroked as any member's.
        // One no tile holds is read whole, off the frame, and stroked too.
        let (tile_rows, whole);
        let mut member = *member;
        if let Some(stored) = member.stored {
            let log = view.x_scale == XScale::Log10;
            let tile = if drawn_from_tiles(member.parametric, member.shape) {
                stored
                    .y
                    .fetch_tile(stored.x, log, view.x0, view.x1, columns)
            } else {
                Fetched::Refused(String::new())
            };
            let tile = match tile {
                Fetched::Ready(tile) => Some(tile),
                Fetched::Pending => {
                    complete = false;
                    continue;
                }
                Fetched::Refused(_) => {
                    match (stored.x.fetch_whole(), stored.y.fetch_whole()) {
                        (Fetched::Ready(x), Fetched::Ready(y)) => whole = (x, y),
                        (Fetched::Pending, _) | (_, Fetched::Pending) => {
                            complete = false;
                            continue;
                        }
                        (Fetched::Refused(reason), _) | (_, Fetched::Refused(reason)) => {
                            unread.get_or_insert(reason);
                            continue;
                        }
                    }
                    member.x = &whole.0;
                    member.y = &whole.1;
                    None
                }
            };
            complete &= tile.as_ref().is_none_or(|tile| tile.exact);
            match tile.as_ref().map(|tile| (tile, tile.tile.as_ref())) {
                None => {}
                Some((tile, ColumnTile::Envelope { min, max, touched })) => {
                    let pixels = min.len();
                    for pixel in (0..pixels).filter(|&pixel| touched[pixel]) {
                        for column in tile_columns(tile, pixel, pixels, view)
                            .into_iter()
                            .flatten()
                        {
                            for value in [min[pixel], max[pixel]] {
                                if value.is_finite() && !(decade_y && value <= 0.0) {
                                    fold(column, value);
                                }
                            }
                        }
                    }
                    continue;
                }
                Some((
                    _,
                    ColumnTile::Samples {
                        x,
                        y,
                        before,
                        after,
                    },
                )) => {
                    let rows: Vec<(f64, f64)> = before
                        .iter()
                        .copied()
                        .chain(x.iter().copied().zip(y.iter().copied()))
                        .chain(after.iter().copied())
                        .collect();
                    tile_rows = rows.into_iter().unzip::<f64, f64, Vec<f64>, Vec<f64>>();
                    member.x = &tile_rows.0;
                    member.y = &tile_rows.1;
                }
            }
        }
        // An X-ordered member is read over its visible window, with one
        // sample of margin each side so the strokes into the plot edges are
        // read too; anything else is read whole, in source order.
        let (logical, window) = match reduction_for(member.parametric, member.shape) {
            Reduction::PixelCells | Reduction::Band | Reduction::Tiles => {
                let logical = LogicalView::new(member.x, member.y, false);
                (logical, 0..logical.paired_len())
            }
            reduction @ (Reduction::Ordered | Reduction::OrderedReversed) => {
                let logical =
                    LogicalView::new(member.x, member.y, reduction == Reduction::OrderedReversed);
                let start = logical.below(view.x0).saturating_sub(1);
                let end = (logical.at_or_below(view.x1) + 1).min(logical.paired_len());
                (logical, start..end)
            }
        };
        // The previous sample's screen position and its value in the space
        // the stroke is straight in: a decade pane strokes straight in log Y.
        let mut previous: Option<(f64, f64)> = None;
        for index in window {
            let (x, y) = (logical.x(index), logical.y(index));
            let t = view.x_scale.normalize(x, view.x0, view.x1);
            if !(x.is_finite() && y.is_finite() && t.is_finite()) || (decade_y && y <= 0.0) {
                previous = None;
                continue;
            }
            let value = if decade_y { y.log10() } else { y };
            if (0.0..=1.0).contains(&t) {
                fold(((t * width) as usize).min(columns - 1), y);
            }
            if let Some((t0, value0)) = previous {
                let (low, high) = (t0.min(t), t0.max(t));
                // Centres strictly inside the segment: (column + 0.5) / width.
                let first = (low.mul_add(width, -0.5).floor() + 1.0).max(0.0);
                let last = high.mul_add(width, -0.5).ceil() - 1.0;
                let last = last.min(width - 1.0);
                if first <= last {
                    for column in first as usize..=last as usize {
                        let centre = (column as f64 + 0.5) / width;
                        let crossing = (value - value0).mul_add((centre - t0) / (t - t0), value0);
                        fold(
                            column,
                            if decade_y {
                                10f64.powf(crossing)
                            } else {
                                crossing
                            },
                        );
                    }
                }
            }
            previous = Some((t, value));
        }
    }
    let read = match unread {
        _ if !complete => StoredRead::Reading,
        Some(reason) => StoredRead::Refused(reason),
        None => StoredRead::Read,
    };
    (out, read)
}

/// The name an envelope is kept under: a trace's reduction at one view.
#[derive(Debug, PartialEq, Eq, Hash, Clone, Copy)]
pub(super) struct EnvelopeKey(CacheKey);

impl EnvelopeKey {
    /// The key [`DecimationCache::series`] keeps this trace's reduction at
    /// `view` under.
    pub(super) fn series(
        trace_key: u64,
        view: TraceView,
        parametric: bool,
        shape: Option<&SweepShape>,
    ) -> Self {
        let reduction = reduction_for(parametric, shape);
        let reads_y = reduction.reads_y();
        Self(CacheKey {
            trace: trace_key,
            columns: view.columns as u32,
            x0_bits: view.x0.to_bits(),
            x1_bits: view.x1.to_bits(),
            rows: if reads_y { view.rows as u32 } else { 0 },
            y0_bits: if reads_y { view.y0.to_bits() } else { 0 },
            y1_bits: if reads_y { view.y1.to_bits() } else { 0 },
            reduction,
            x_scale: view.x_scale,
            y_scale: view.y_scale,
        })
    }

    /// The key [`DecimationCache::stored_series`] keeps this stored trace's
    /// envelope at `view` under: the one [`DecimationCache::series`] has for
    /// a curve no tile holds.
    pub(super) fn stored(
        trace_key: u64,
        view: TraceView,
        parametric: bool,
        shape: Option<&SweepShape>,
    ) -> Self {
        if !drawn_from_tiles(parametric, shape) {
            return Self::series(trace_key, view, parametric, shape);
        }
        Self(CacheKey {
            trace: trace_key,
            columns: view.columns as u32,
            x0_bits: view.x0.to_bits(),
            x1_bits: view.x1.to_bits(),
            rows: 0,
            y0_bits: 0,
            y1_bits: 0,
            reduction: Reduction::Tiles,
            x_scale: view.x_scale,
            y_scale: view.y_scale,
        })
    }
}

/// The reduction [`DecimationCache::series`] makes of `(x, y)` at `view`,
/// made without a cache: what a picture drawn off the frame reads.
pub(super) fn reduce(
    x: &[f64],
    y: &[f64],
    view: TraceView,
    parametric: bool,
    shape: Option<&SweepShape>,
) -> Arc<[[f64; 2]]> {
    let reduction = reduction_for(parametric, shape);
    if reduction == Reduction::PixelCells {
        return decimate_pixel_cells(x, y, view).into();
    }
    let orientation = if reduction == Reduction::OrderedReversed {
        XOrientation::Descending
    } else {
        XOrientation::Ascending
    };
    decimate_minmax(
        x,
        y,
        view.x0,
        view.x1,
        view.x_scale,
        view.columns,
        orientation,
    )
    .into()
}

/// How far the samples of a stored curve were read for a view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum StoredRead {
    /// The view's own are drawn.
    Read,
    /// A coarser tile is drawn, or nothing, while the view's own is read.
    Reading,
    /// They could not be read, and why: nothing is drawn.
    Refused(String),
}

/// Whether a stored curve is drawn from its store's tiles: a tile holds each
/// column's least and greatest value of an axis that ascends.
pub(super) fn drawn_from_tiles(parametric: bool, shape: Option<&SweepShape>) -> bool {
    reduction_for(parametric, shape) == Reduction::Ordered
}

/// The envelope of stored samples at `view`, waited for: off the frame, a
/// picture waits for the view's own tile rather than drawing a coarser one.
/// How far it was read comes with it. Unused on the web, which
/// draws no picture off the frame.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(super) fn stored_envelope_waiting(
    stored: super::spec::StoredSamples<'_>,
    view: TraceView,
    parametric: bool,
    shape: Option<&SweepShape>,
) -> (Arc<[[f64; 2]]>, StoredRead) {
    let first = stored_envelope(stored, view, parametric, shape);
    if first.1 != StoredRead::Reading {
        return first;
    }
    match rspice_results::waveform::read_service() {
        Some(service) => {
            service.settle();
            stored_envelope(stored, view, parametric, shape)
        }
        None => first,
    }
}

/// The columns of `view` that pixel `pixel` of a tile of `pixels` pixels folds into: every
/// column whose centre the pixel spans, or the column of its middle when it spans none, as a
/// pixel narrower than a column does. `None` for a pixel off the view.
fn tile_columns(
    tile: &ViewTile,
    pixel: usize,
    pixels: usize,
    view: TraceView,
) -> Option<std::ops::RangeInclusive<usize>> {
    let width = view.columns as f64;
    let at = |x: f64| view.x_scale.normalize(x, view.x0, view.x1) * width;
    let (start, end) = (
        at(tile.edge(pixel, pixels)),
        at(tile.edge(pixel + 1, pixels)),
    );
    let first = (start - 0.5).ceil().max(0.0);
    let last = ((end - 0.5).ceil() - 1.0).min(width - 1.0);
    if first <= last {
        return Some(first as usize..=last as usize);
    }
    let middle = at(tile.middle(pixel, pixels));
    (0.0..width).contains(&middle).then(|| {
        let column = middle as usize;
        column..=column
    })
}

/// Which reduction a trace's declared data facts select.
fn reduction_for(parametric: bool, shape: Option<&SweepShape>) -> Reduction {
    if parametric {
        return Reduction::PixelCells;
    }
    match shape.map(SweepShape::class) {
        None | Some(SweepClass::Empty | SweepClass::Ascending) => Reduction::Ordered,
        Some(SweepClass::Descending) => Reduction::OrderedReversed,
        Some(SweepClass::MultiBranch | SweepClass::NonSweep) => Reduction::PixelCells,
    }
}

/// Reduce `(x, y)` to a per-column min/max envelope over `[x0, x1]` split
/// into `columns` equal screen columns. Returns the raw points when the
/// range already holds fewer than `2 × columns` samples.
///
/// # Precondition
///
/// `x` must be monotone in the direction `orientation` names. Both the
/// visible-window binary search and the per-column reduction below depend on
/// it, and neither fails loudly without it — a curve that turns around loses
/// whichever branch falls outside the contiguous index window. A trace that
/// turns around declares a [`SweepShape`] and is routed to
/// [`decimate_pixel_cells`] instead.
pub fn decimate_minmax(
    x: &[f64],
    y: &[f64],
    x0: f64,
    x1: f64,
    x_scale: XScale,
    columns: usize,
    orientation: XOrientation,
) -> Vec<[f64; 2]> {
    let view = LogicalView::new(x, y, orientation == XOrientation::Descending);
    let n = view.paired_len();
    if n == 0 || columns == 0 || !matches!(x1.partial_cmp(&x0), Some(std::cmp::Ordering::Greater)) {
        return Vec::new();
    }
    // Visible index range, in ascending-X order whichever way the sweep ran.
    // Keep one sample of margin so strokes continue to the plot edge.
    let start = view.below(x0).saturating_sub(1);
    let end = (view.at_or_below(x1) + 1).min(n);
    let visible = end.saturating_sub(start);

    if visible <= columns * 2 {
        return (start..end)
            .map(|index| [view.x(index), view.y(index)])
            .collect();
    }

    // Past this point the ordering decides the output, so a violation stops
    // being a small inaccuracy and starts deleting whole branches of the
    // curve. Non-finite abscissae are ordinary — a diverged run carries them
    // and `finite_runs` breaks the stroke around them downstream — so the
    // precondition is only about the samples that do carry a position.
    debug_assert!(
        (start..end)
            .map(|index| view.x(index))
            .filter(|value| value.is_finite())
            .try_fold(f64::NEG_INFINITY, |previous, value| (previous <= value)
                .then_some(value))
            .is_some(),
        "decimate_minmax requires monotone x; a curve that turns around belongs in \
         decimate_pixel_cells"
    );

    let mut out: Vec<[f64; 2]> = Vec::with_capacity(columns * 2 + 4);
    let mut column = 0usize;
    let mut min_v = f64::INFINITY;
    let mut max_v = f64::NEG_INFINITY;
    let mut min_i = 0usize;
    let mut max_i = 0usize;
    let mut col_x = 0.0f64;
    let mut has = false;

    let flush = |out: &mut Vec<[f64; 2]>,
                 col_x: f64,
                 min_v: f64,
                 max_v: f64,
                 min_i: usize,
                 max_i: usize| {
        // Emit min/max in encounter order so the stroke zig-zags the way the
        // raw data would, not always downward.
        if min_i <= max_i {
            out.push([col_x, min_v]);
            if max_i != min_i {
                out.push([col_x, max_v]);
            }
        } else {
            out.push([col_x, max_v]);
            out.push([col_x, min_v]);
        }
    };

    for i in start..end {
        let (xv, yv) = (view.x(i), view.y(i));
        // A hole is a fact about the run, not a sample to fold into an
        // extremum: it neither raises the maximum nor lowers the minimum, so
        // an envelope that swallowed it would stroke straight through a gap
        // the full-resolution path breaks at. Emit it, and close the column
        // either side, so `finite_runs` splits the envelope in the same place.
        if !(xv.is_finite() && yv.is_finite()) {
            if has {
                flush(&mut out, col_x, min_v, max_v, min_i, max_i);
                min_v = f64::INFINITY;
                max_v = f64::NEG_INFINITY;
                has = false;
            }
            out.push([xv, yv]);
            continue;
        }
        let t = x_scale.normalize(xv, x0, x1).clamp(0.0, 1.0);
        let c = ((t * columns as f64) as usize).min(columns - 1);
        if c != column && has {
            flush(&mut out, col_x, min_v, max_v, min_i, max_i);
            min_v = f64::INFINITY;
            max_v = f64::NEG_INFINITY;
        }
        column = c;
        if yv < min_v {
            min_v = yv;
            min_i = i;
        }
        if yv > max_v {
            max_v = yv;
            max_i = i;
        }
        col_x = xv;
        has = true;
    }
    if has {
        flush(&mut out, col_x, min_v, max_v, min_i, max_i);
    }
    out
}

/// The envelope of a stored trace over `view`, and whether it is the view's own: the store's
/// tile, read through `reader`, each pixel's least and greatest value at the pixel's middle in
/// the order that strokes it, evenly in log10 x on a decade axis. Only the tile's pixels that
/// reach the view are drawn, with one either side so the stroke enters and leaves the plot where
/// the data does. A tile not yet read draws the coarser one standing in for it, or nothing.
/// A curve no tile holds (one whose axis does not ascend, or a decade view reaching zero) is
/// reduced as one in memory is when the loaded results may hold it whole, read off the frame,
/// and is not drawn when they may not: the reason comes in its place.
fn stored_envelope(
    stored: super::spec::StoredSamples<'_>,
    view: TraceView,
    parametric: bool,
    shape: Option<&SweepShape>,
) -> (Arc<[[f64; 2]]>, StoredRead) {
    if view.columns == 0
        || !matches!(
            view.x1.partial_cmp(&view.x0),
            Some(std::cmp::Ordering::Greater)
        )
    {
        return (Arc::from([]), StoredRead::Read);
    }
    let whole = || match (stored.x.fetch_whole(), stored.y.fetch_whole()) {
        (Fetched::Ready(x), Fetched::Ready(y)) => {
            (reduce(&x, &y, view, parametric, shape), StoredRead::Read)
        }
        (Fetched::Pending, _) | (_, Fetched::Pending) => (Arc::from([]), StoredRead::Reading),
        (Fetched::Refused(reason), _) | (_, Fetched::Refused(reason)) => {
            (Arc::from([]), StoredRead::Refused(reason))
        }
    };
    if !drawn_from_tiles(parametric, shape) {
        return whole();
    }
    let log = view.x_scale == XScale::Log10;
    let tile = match stored
        .y
        .fetch_tile(stored.x, log, view.x0, view.x1, view.columns)
    {
        Fetched::Ready(tile) => tile,
        Fetched::Pending => return (Arc::from([]), StoredRead::Reading),
        Fetched::Refused(_) => return whole(),
    };
    let envelope = match tile.tile.as_ref() {
        ColumnTile::Samples {
            x,
            y,
            before,
            after,
        } => before
            .iter()
            .copied()
            .chain(x.iter().copied().zip(y.iter().copied()))
            .chain(after.iter().copied())
            .map(|(x, y)| [x, y])
            .collect(),
        ColumnTile::Envelope { min, max, touched } => {
            let pixels = min.len();
            // The pixels that reach the view, and one either side.
            let (u0, u1) = (tile.edge(0, pixels), tile.edge(pixels, pixels));
            let fraction = |x: f64| view.x_scale.normalize(x, u0, u1) * pixels as f64;
            let first = (fraction(view.x0).floor().max(0.0) as usize).saturating_sub(1);
            let last = ((fraction(view.x1).ceil().max(0.0) as usize).saturating_add(1)).min(pixels);
            let mut out = Vec::with_capacity(2 * last.saturating_sub(first));
            let mut previous = f64::NAN;
            for pixel in first..last {
                if !touched[pixel] {
                    continue;
                }
                let x = tile.middle(pixel, pixels);
                let (lo, hi) = (min[pixel], max[pixel]);
                if lo.is_nan() || hi.is_nan() {
                    out.push([x, f64::NAN]);
                    previous = f64::NAN;
                    continue;
                }
                let (first, second) = if (hi - previous).abs() < (lo - previous).abs() {
                    (hi, lo)
                } else {
                    (lo, hi)
                };
                out.push([x, first]);
                if second != first {
                    out.push([x, second]);
                }
                previous = second;
            }
            out.into()
        }
    };
    let read = if tile.exact {
        StoredRead::Read
    } else {
        StoredRead::Reading
    };
    (envelope, read)
}

/// Screen cell index of one sample under `view`'s projection.
///
/// Deliberately unclamped, so a sample outside the viewport keeps a distinct
/// cell and the path still enters and leaves the plot where the data does.
/// The normalized coordinate is bounded before the cast because an outlier
/// far beyond the window would otherwise overflow the index; anything that
/// far off screen is indistinguishable from anything else that far off.
fn screen_cell(x: f64, y: f64, view: TraceView) -> (i64, i64) {
    const LIMIT: f64 = 1.0e9;
    let column = (view
        .x_scale
        .normalize(x, view.x0, view.x1)
        .clamp(-LIMIT, LIMIT)
        * view.columns as f64) as i64;
    let row = (view
        .y_scale
        .normalize(y, view.y0, view.y1)
        .clamp(-LIMIT, LIMIT)
        * view.rows as f64) as i64;
    (column, row)
}

/// Reduce a parametric series — one whose X is not monotone — to at most a
/// few points per screen cell, in source order.
///
/// A locus (a Smith or Nyquist curve) revisits X values as the sweep runs, so
/// neither a binary search for the visible index window nor a per-X-column
/// min/max envelope describes it: the first assumes the visible samples are
/// contiguous in index order, and the second assumes one column holds one
/// span of the curve. A circle violates both, and the failure is silent —
/// whichever branch falls outside the contiguous window simply is not drawn.
///
/// This walks the samples in the order the sweep produced them, projects each
/// to an integer screen cell, and keeps a sample whenever the cell changes,
/// plus the last sample of the run it is leaving. The drawn path therefore
/// follows the sweep, every visible excursion survives, and the output is
/// bounded by the number of distinct cells the curve actually visits.
///
/// Non-finite samples pass through unchanged so `render`'s `finite_runs`
/// still splits the stroke exactly where the data stops.
pub fn decimate_pixel_cells(x: &[f64], y: &[f64], view: TraceView) -> Vec<[f64; 2]> {
    let n = x.len().min(y.len());
    if n == 0
        || view.columns == 0
        || view.rows == 0
        || !matches!(
            view.x1.partial_cmp(&view.x0),
            Some(std::cmp::Ordering::Greater)
        )
        || !matches!(
            view.y1.partial_cmp(&view.y0),
            Some(std::cmp::Ordering::Greater)
        )
    {
        return Vec::new();
    }

    let mut out: Vec<[f64; 2]> = Vec::new();
    let mut current: Option<(i64, i64)> = None;
    // The most recent sample of the cell run in progress. Emitting it as the
    // run ends keeps the segment leaving a cell anchored where the curve
    // actually was, not where it first arrived.
    let mut trailing: Option<[f64; 2]> = None;

    for index in 0..n {
        let (xv, yv) = (x[index], y[index]);
        if !xv.is_finite() || !yv.is_finite() {
            if let Some(point) = trailing.take() {
                out.push(point);
            }
            out.push([xv, yv]);
            current = None;
            continue;
        }
        let cell = screen_cell(xv, yv, view);
        if current == Some(cell) {
            trailing = Some([xv, yv]);
            continue;
        }
        if let Some(point) = trailing.take() {
            out.push(point);
        }
        out.push([xv, yv]);
        current = Some(cell);
    }
    if let Some(point) = trailing.take() {
        out.push(point);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_data_passes_through() {
        let x: Vec<f64> = (0..10).map(|i| i as f64).collect();
        let y: Vec<f64> = (0..10).map(|i| (i * i) as f64).collect();
        let env = decimate_minmax(
            &x,
            &y,
            0.0,
            9.0,
            XScale::Linear,
            100,
            XOrientation::Ascending,
        );
        assert_eq!(env.len(), 10);
    }

    #[test]
    fn dense_data_bounded_by_columns() {
        let n = 100_000;
        let x: Vec<f64> = (0..n).map(|i| i as f64 / n as f64).collect();
        let y: Vec<f64> = (0..n).map(|i| (i as f64 * 0.1).sin()).collect();
        let env = decimate_minmax(
            &x,
            &y,
            0.0,
            1.0,
            XScale::Linear,
            800,
            XOrientation::Ascending,
        );
        assert!(env.len() <= 800 * 2 + 4, "len = {}", env.len());
        // Envelope must preserve the global extremes.
        let max = env.iter().map(|p| p[1]).fold(f64::MIN, f64::max);
        assert!(max > 0.999);
    }

    #[test]
    fn interpolation() {
        let x = [0.0, 1.0, 2.0];
        let y = [0.0, 10.0, 20.0];
        assert!((sample_at(&x, &y, 0.5) - 5.0).abs() < 1e-12);
        assert!((sample_at(&x, &y, 5.0) - 20.0).abs() < 1e-12);
    }

    #[test]
    fn cursor_interpolation_modes_are_distinct_and_monotone_is_shape_preserving() {
        let x = [0.0, 1.0, 2.0, 3.0];
        let y = [0.0, 1.0, 1.5, 1.75];
        let nearest = sample_at_with(&x, &y, 1.25, SampleInterpolation::Nearest);
        let linear = sample_at_with(&x, &y, 1.25, SampleInterpolation::Linear);
        let cubic = sample_at_with(&x, &y, 1.25, SampleInterpolation::MonotoneCubic);
        assert_eq!(nearest, 1.0);
        assert_eq!(linear, 1.125);
        assert!((1.0..=1.5).contains(&cubic));
        assert_ne!(cubic, linear);
    }

    /// A Smith/Nyquist locus at a sweep density that decimates: 4001 samples
    /// around a circle, the shape `smith.rs` and `nyquist.rs` actually hand
    /// the renderer.
    fn locus(samples: usize) -> (Vec<f64>, Vec<f64>) {
        let angle = |i: usize| i as f64 / (samples - 1) as f64 * std::f64::consts::TAU;
        (
            (0..samples).map(|i| angle(i).cos() * 0.9).collect(),
            (0..samples).map(|i| angle(i).sin() * 0.9).collect(),
        )
    }

    fn locus_view(x0: f64, x1: f64) -> TraceView {
        TraceView {
            x0,
            x1,
            y0: -1.12,
            y1: 1.12,
            x_scale: XScale::Linear,
            y_scale: XScale::Linear,
            columns: 1216,
            rows: 704,
        }
    }

    #[test]
    fn a_zoomed_locus_keeps_every_branch_that_crosses_the_window() {
        // The defect this pins: the X-ordered reduction finds its visible
        // window with a binary search, so on a locus it returned one
        // contiguous index run and the other branch — half the curve — was
        // silently not drawn. Each of these windows is crossed twice.
        let (re, im) = locus(4001);
        for (x0, x1) in [(0.2, 0.5), (-0.6, -0.2), (0.0, 0.3)] {
            let drawn = decimate_pixel_cells(&re, &im, locus_view(x0, x1));
            let upper = drawn
                .iter()
                .filter(|point| (x0..=x1).contains(&point[0]) && point[1] > 0.0)
                .count();
            let lower = drawn
                .iter()
                .filter(|point| (x0..=x1).contains(&point[0]) && point[1] < 0.0)
                .count();
            assert!(
                upper > 0 && lower > 0,
                "window [{x0}, {x1}] drew upper={upper} lower={lower}"
            );
        }
    }

    #[test]
    fn a_locus_reduction_stays_bounded_and_ordered() {
        let (re, im) = locus(40_001);
        let view = locus_view(-1.12, 1.12);
        let drawn = decimate_pixel_cells(&re, &im, view);
        assert!(drawn.len() < re.len() / 4, "no reduction: {}", drawn.len());
        // Source order, not X order: consecutive output points must stay
        // within a cell step of each other, which an X-sorted reduction of a
        // circle could not satisfy.
        for pair in drawn.windows(2) {
            let (a, b) = (
                screen_cell(pair[0][0], pair[0][1], view),
                screen_cell(pair[1][0], pair[1][1], view),
            );
            assert!(
                (a.0 - b.0).abs() <= 1 && (a.1 - b.1).abs() <= 1,
                "path jumped from {a:?} to {b:?}"
            );
        }
    }

    #[test]
    fn a_locus_preserves_the_gaps_in_its_own_data() {
        let mut re = vec![0.0, 0.1, 0.2, 0.3, 0.4];
        let im = vec![0.0, 0.1, 0.2, 0.3, 0.4];
        re[2] = f64::NAN;
        let drawn = decimate_pixel_cells(&re, &im, locus_view(-1.12, 1.12));
        assert_eq!(
            drawn.iter().filter(|point| !point[0].is_finite()).count(),
            1,
            "the hole must survive so finite_runs can split the stroke"
        );
    }

    #[test]
    fn a_degenerate_locus_window_draws_nothing_rather_than_guessing() {
        let (re, im) = locus(64);
        let mut view = locus_view(0.0, 0.0);
        assert!(decimate_pixel_cells(&re, &im, view).is_empty());
        view = locus_view(-1.0, 1.0);
        view.rows = 0;
        assert!(decimate_pixel_cells(&re, &im, view).is_empty());
        assert!(decimate_pixel_cells(&[], &[], locus_view(-1.0, 1.0)).is_empty());
    }

    /// Oracle 1 (closed form): a descending sweep is the same curve as its
    /// ascending mirror, so it has to sample the same.
    #[test]
    fn a_descending_sweep_samples_the_mirror_of_its_ascending_twin() {
        let x = [2.0, 1.0, 0.0];
        let y = [20.0, 10.0, 0.0];
        assert_eq!(
            sample_at_with(&x, &y, 0.5, SampleInterpolation::Linear),
            5.0
        );
        assert_eq!(
            sample_at_with(&x, &y, 2.5, SampleInterpolation::Linear),
            20.0
        );
        assert_eq!(
            sample_at_with(&x, &y, -1.0, SampleInterpolation::Linear),
            0.0
        );
        assert_eq!(
            sample_at_with(&x, &y, 0.4, SampleInterpolation::Nearest),
            0.0
        );
    }

    /// An axis whose head is `-inf` is reachable: `log_frequency_axis` maps
    /// `f <= 0` there, and an imported Touchstone or CSV whose AC vector opens
    /// at `f = 0` produces exactly that. The first interval then spans an
    /// infinite width, and the interpolation fraction is `inf / inf` — NaN,
    /// which propagates into a margin, a crossing read, or a cursor readout
    /// with nothing to say it came from an unrepresentable abscissa.
    #[test]
    fn an_infinite_leading_interval_reads_the_finite_end_rather_than_nan() {
        let x = [f64::NEG_INFINITY, 1.0, 2.0];
        let y = [10.0, 20.0, 30.0];

        for mode in [
            SampleInterpolation::Linear,
            SampleInterpolation::Nearest,
            SampleInterpolation::MonotoneCubic,
        ] {
            let sampled = sample_at_with(&x, &y, 0.5, mode);
            assert!(
                sampled.is_finite(),
                "{mode:?} sampled an infinite leading interval as {sampled}"
            );
            assert_eq!(
                sampled, 20.0,
                "{mode:?} did not read the only bracketing sample that exists"
            );
        }

        // The mirror: a descending axis whose trailing sample is `-inf`.
        let x = [2.0, 1.0, f64::NEG_INFINITY];
        let y = [30.0, 20.0, 10.0];
        let sampled = sample_at_with(&x, &y, 0.5, SampleInterpolation::Linear);
        assert!(
            sampled.is_finite(),
            "a reversed infinite interval sampled as {sampled}"
        );
        assert_eq!(sampled, 20.0);
    }

    /// Oracle 1 (property): a reverse sweep is the mirror of its ascending
    /// twin, for every interpolation mode. Cubic is the one that matters —
    /// it pins the logical index map through three slope estimates and two
    /// endpoint rules, not just the bracket search.
    #[test]
    fn reversing_a_monotone_sweep_never_changes_what_it_samples() {
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        let mut random = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as f64 / (1_u64 << 53) as f64
        };
        for case in 0..40usize {
            let count = 3 + case % 17;
            let (mut x, mut y) = (Vec::new(), Vec::new());
            let mut cursor = -3.0;
            for _ in 0..count {
                cursor += 0.05 + random() * 2.0;
                x.push(cursor);
                y.push(random() * 10.0 - 5.0);
            }
            let reversed_x: Vec<f64> = x.iter().rev().copied().collect();
            let reversed_y: Vec<f64> = y.iter().rev().copied().collect();
            let (low, high) = (x[0] - 1.0, x[count - 1] + 1.0);
            for mode in [
                SampleInterpolation::Nearest,
                SampleInterpolation::Linear,
                SampleInterpolation::MonotoneCubic,
            ] {
                for step in 0..=60 {
                    let xq = low + (high - low) * f64::from(step) / 60.0;
                    assert_eq!(
                        sample_at_with(&x, &y, xq, mode),
                        sample_at_with(&reversed_x, &reversed_y, xq, mode),
                        "case {case} mode {mode:?} at {xq}"
                    );
                }
            }
        }
    }

    /// A zoomed window on a descending sweep still has a curve in it. The
    /// ascending-only binary search collapsed the window to one sample, and
    /// the trace vanished at exactly the zoom where it mattered.
    #[test]
    fn a_zoomed_descending_sweep_keeps_its_curve() {
        let n = 100_000;
        let x: Vec<f64> = (0..n).map(|i| 1.0 - i as f64 / n as f64).collect();
        let y: Vec<f64> = x.iter().map(|v| (v * 40.0).sin()).collect();
        let drawn = decimate_minmax(
            &x,
            &y,
            0.25,
            0.35,
            XScale::Linear,
            800,
            XOrientation::Descending,
        );
        assert!(drawn.len() >= 800, "drew {} points", drawn.len());
    }

    /// A hole in the data breaks the envelope exactly as it breaks a
    /// full-resolution stroke: the reduction must not bridge it.
    #[test]
    fn a_hole_breaks_the_decimated_envelope() {
        let n = 5_000;
        let x: Vec<f64> = (0..n).map(|i| i as f64 / n as f64).collect();
        let mut y: Vec<f64> = x.iter().map(|v| (v * 30.0).sin()).collect();
        y[2_500] = f64::NAN;
        let drawn = decimate_minmax(
            &x,
            &y,
            0.0,
            1.0,
            XScale::Linear,
            100,
            XOrientation::Ascending,
        );
        assert_eq!(
            drawn
                .iter()
                .filter(|point| !(point[0].is_finite() && point[1].is_finite()))
                .count(),
            1,
            "the hole must survive so finite_runs can split the stroke"
        );
    }

    /// A two-branch hysteresis sweep: up then back down, the shape a
    /// B-H loop or a latch transfer curve actually has.
    fn hysteresis(samples: usize) -> (Vec<f64>, Vec<f64>) {
        let half = samples / 2;
        let mut x = Vec::with_capacity(samples);
        let mut y = Vec::with_capacity(samples);
        for i in 0..half {
            let t = i as f64 / (half - 1) as f64;
            x.push(t);
            y.push(t * t);
        }
        for i in 0..half {
            let t = 1.0 - i as f64 / (half - 1) as f64;
            x.push(t);
            y.push(t * t + 0.5);
        }
        (x, y)
    }

    fn sweep_view(x0: f64, x1: f64) -> TraceView {
        TraceView {
            x0,
            x1,
            y0: -0.2,
            y1: 1.8,
            x_scale: XScale::Linear,
            y_scale: XScale::Linear,
            columns: 512,
            rows: 320,
        }
    }

    #[test]
    fn panning_after_a_cached_redraw_reuses_only_the_current_block_index() {
        let x: Vec<f64> = (0..32_768).map(f64::from).collect();
        let y: Vec<_> = x.iter().map(|x| (0.01 * x).sin()).collect();
        let shape = SweepShape::of(&x);
        let mut source = rspice_vocabulary::source_revision::SourceRevision::default();
        let mut cache = DecimationCache::default();
        cache.ensure_source(&source);
        let draw = |cache: &mut DecimationCache, trace, y: &[f64], x0| {
            let view = TraceView {
                columns: 64,
                ..sweep_view(x0, x0 + 20_000.0)
            };
            let drawn = cache.series(trace, &x, y, view, false, Some(&shape));
            assert_eq!(drawn, reduce(&x, y, view, false, Some(&shape)));
            Arc::clone(&cache.held.blocks[&trace].0)
        };
        cache.ensure_version(1);
        let first = draw(&mut cache, 1, &y, 0.0);
        draw(&mut cache, 2, &y, 0.0);
        // The next frame collects the tile or measurement and paints
        // the cached picture. Panning again needs its index.
        cache.ensure_version(1);
        cache.ensure_version(1);
        let second = draw(&mut cache, 1, &y, 100.0);
        assert!(Arc::ptr_eq(&first, &second), "pan rebuilt the entire trace");
        cache.ensure_version(1);
        assert_eq!(cache.held.blocks.len(), 1, "the removed trace expired");
        let replacement = vec![42.0; x.len()];
        let next = draw(&mut cache, 1, &replacement, 200.0);
        assert!(!Arc::ptr_eq(&first, &next));
        source.advance();
        cache.ensure_source(&source);
        assert!(cache.held.blocks.is_empty());
        draw(&mut cache, 1, &y, 0.0);
        cache.ensure_version(2);
        assert!(cache.held.blocks.is_empty());
        draw(&mut cache, 1, &y, 0.0);
        for _ in 0..256 {
            cache.ensure_version(2);
        }
        assert!(
            cache.held.blocks.is_empty(),
            "idle traces eventually expire"
        );
    }

    #[test]
    fn invalidating_retained_data_rebuilds_envelopes_without_resetting_the_budget() {
        let mut cache = DecimationCache::default();
        let budget = cache.byte_capacity;
        let x = [0.0, 1.0, 2.0];
        let first = cache.series(1, &x, &[0.0, 0.0, 0.0], sweep_view(0.0, 2.0), false, None);
        assert!(cache.resident_bytes > 0);
        cache.invalidate();
        assert_eq!(cache.resident_bytes, 0);
        assert_eq!(cache.byte_capacity, budget);
        let next = cache.series(1, &x, &[0.0, 1.0, 0.0], sweep_view(0.0, 2.0), false, None);
        assert!(first.iter().all(|point| point[1] == 0.0));
        assert!(next.iter().any(|point| point[1] == 1.0));
        assert_eq!(cache.resident_bytes, entry_bytes(next.len()));
    }

    /// A picture's kept envelopes lie end to end in blocks of 2 MiB, so
    /// letting a set go frees a block at a time rather than an envelope at a
    /// time; two runs' sets joined each read back their own points.
    #[test]
    fn kept_envelopes_lie_in_a_few_blocks_and_read_back_their_own_points() {
        let view = sweep_view(0.0, 2.0);
        let envelope = |trace: u64| -> Vec<[f64; 2]> {
            (0..1_000)
                .map(|point| [point as f64, trace as f64])
                .collect()
        };
        let own = |trace: u64| Envelope::Own(Arc::from(envelope(trace)));
        let (mut first, mut second) = (Kept::default(), Kept::default());
        for trace in 0..1_000 {
            let run = if trace < 600 { &mut first } else { &mut second };
            run.keep(EnvelopeKey::stored(trace, view, false, None), &own(trace));
        }
        first.fit();
        second.fit();
        first.extend(second);
        let points: usize = 1_000 * 1_000;
        assert!(
            first.blocks.len() <= points.div_ceil(BLOCK_POINTS) + 1,
            "{} blocks for {points} points",
            first.blocks.len()
        );
        let kept = Arc::new(first);
        for trace in [0, 599, 600, 999] {
            let read = Kept::get(&kept, EnvelopeKey::stored(trace, view, false, None));
            assert_eq!(read.as_deref(), Some(envelope(trace).as_slice()));
        }
    }

    /// A set reading again most of the envelopes a set before it kept shares
    /// that set's blocks, holding no second copy; one reading few of them
    /// copies those out, holding on to none of the other set's blocks.
    #[test]
    fn a_kept_set_shares_the_blocks_it_reads_most_of() {
        let view = sweep_view(0.0, 2.0);
        let mut before = Kept::default();
        for trace in 0..1_000 {
            let points: Vec<[f64; 2]> = (0..1_000).map(|point| [point as f64, 0.0]).collect();
            before.keep(
                EnvelopeKey::stored(trace, view, false, None),
                &Envelope::Own(Arc::from(points)),
            );
        }
        before.fit();
        let before = Arc::new(before);
        let again = |traces: std::ops::Range<u64>| {
            let mut kept = Kept::default();
            for trace in traces {
                let key = EnvelopeKey::stored(trace, view, false, None);
                if let Some(envelope) = Kept::get(&before, key) {
                    kept.keep(key, &envelope);
                }
            }
            kept.fit();
            kept
        };
        let shares = |kept: &Kept| {
            kept.blocks
                .iter()
                .filter(|block| before.blocks.iter().any(|old| Arc::ptr_eq(old, block)))
                .count()
        };
        let most = again(0..1_000);
        assert_eq!(shares(&most), before.blocks.len());
        assert!(
            most.blocks
                .iter()
                .all(|block| before.blocks.iter().any(|old| Arc::ptr_eq(old, block)))
        );
        let few = again(0..10);
        assert_eq!(shares(&few), 0);
        let few = Arc::new(few);
        let read = Kept::get(&few, EnvelopeKey::stored(9, view, false, None));
        assert_eq!(read.map(|envelope| envelope.len()), Some(1_000));
    }

    /// Oracle 6: a hysteresis trace through the cache reaches an
    /// order-agnostic reduction and both branches survive it. Before the
    /// routing existed this call reached the X-ordered envelope, which drew
    /// one branch and — in a debug build — tripped its own precondition.
    #[test]
    fn a_hysteresis_trace_through_the_cache_draws_both_branches() {
        let (x, y) = hysteresis(20_000);
        let shape = SweepShape::of(&x);
        assert_eq!(shape.class(), SweepClass::MultiBranch);
        let mut cache = DecimationCache::default();
        let drawn = cache.series(11, &x, &y, sweep_view(0.3, 0.6), false, Some(&shape));
        let lower = drawn
            .iter()
            .filter(|point| (0.3..=0.6).contains(&point[0]) && point[1] < 0.45)
            .count();
        let upper = drawn
            .iter()
            .filter(|point| (0.3..=0.6).contains(&point[0]) && point[1] > 0.55)
            .count();
        assert!(
            lower > 0 && upper > 0,
            "window drew lower={lower} upper={upper} of {} points",
            drawn.len()
        );
    }

    /// Oracle 6: a shaped descending trace, zoomed, still reduces to a
    /// pixel-dense curve rather than the single sample the ascending window
    /// search collapsed it to.
    #[test]
    fn a_shaped_descending_trace_survives_the_zoom_that_erased_it() {
        let n = 100_000;
        let x: Vec<f64> = (0..n).map(|i| 1.0 - f64::from(i) / f64::from(n)).collect();
        let y: Vec<f64> = x.iter().map(|value| (value * 40.0).sin()).collect();
        let shape = SweepShape::of(&x);
        assert_eq!(shape.class(), SweepClass::Descending);
        let view = sweep_view(0.25, 0.35);
        let mut cache = DecimationCache::default();
        let drawn = cache.series(5, &x, &y, view, false, Some(&shape));

        assert!(
            drawn.len() >= view.columns,
            "{} points for {} columns",
            drawn.len(),
            view.columns
        );
        assert!(drawn.len() <= view.columns * 2 + 4);
        assert!(
            drawn.iter().all(|point| (0.24..=0.36).contains(&point[0])),
            "reduction left the window"
        );
        // The same data read as ascending is a different reduction, so it
        // must not be served from this entry.
        let mistaken = cache.series(5, &x, &y, view, false, None);
        assert_ne!(drawn.as_ref(), mistaken.as_ref());
    }

    /// The cache's own contract: every input that changes the reduction has
    /// to be in the key. The axis scale changes every column boundary.
    #[test]
    fn a_scale_change_invalidates_the_cached_reduction() {
        let x: Vec<f64> = (1..=4_000).map(f64::from).collect();
        let y: Vec<f64> = x.iter().map(|value| value.ln()).collect();
        let mut cache = DecimationCache::default();
        let linear = sweep_view(1.0, 4_000.0);
        let logarithmic = TraceView {
            x_scale: XScale::Log10,
            ..linear
        };
        let first = cache.series(3, &x, &y, linear, false, None);
        let second = cache.series(3, &x, &y, logarithmic, false, None);

        assert_ne!(
            first.as_ref(),
            second.as_ref(),
            "a log reduction was served from the linear cache entry"
        );
    }

    /// One frame of `traces` curves at `view`, as the renderer asks for them.
    fn draw_frame(cache: &mut DecimationCache, traces: u64, x: &[f64], y: &[f64], view: TraceView) {
        cache.ensure_version(1);
        for trace in 0..traces {
            let _ = cache.series(trace, x, y, view, false, None);
        }
    }

    /// A frame that draws more curves than the stale bound keeps every
    /// envelope it drew. With a hard 256-entry bound, a 500-run family read in
    /// a cycle missed on every lookup: every repaint rebuilt every envelope.
    #[test]
    fn a_frame_drawing_more_traces_than_the_stale_bound_rebuilds_nothing_on_the_next() {
        let x: Vec<f64> = (0..2_000).map(f64::from).collect();
        let y: Vec<f64> = x.iter().map(|value| (value * 0.01).sin()).collect();
        let view = sweep_view(0.0, 1_999.0);
        let mut cache = DecimationCache::default();
        draw_frame(&mut cache, 500, &x, &y, view);
        assert_eq!(cache.work().rebuilds, 500);
        let first = cache.work();
        for _ in 0..3 {
            draw_frame(&mut cache, 500, &x, &y, view);
        }
        let steady = cache.work().since(first);
        assert_eq!(
            (steady.rebuilds, steady.evictions, steady.hits),
            (0, 0, 1_500),
            "a steady frame must reuse every envelope it drew on the frame before"
        );
    }

    /// A frame of more curves than the cache once counted keeps every
    /// envelope it drew while their bytes fit: a pane of twenty thousand
    /// ticked signals rebuilds none of them on the next frame.
    #[test]
    fn a_frame_of_twenty_thousand_short_curves_rebuilds_nothing_on_the_next() {
        let x = [0.0, 1.0, 2.0];
        let y = [0.0, 1.0, 0.0];
        let view = sweep_view(0.0, 2.0);
        let mut cache = DecimationCache::default();
        draw_frame(&mut cache, 20_000, &x, &y, view);
        let first = cache.work();
        draw_frame(&mut cache, 20_000, &x, &y, view);
        let steady = cache.work().since(first);
        assert_eq!((steady.rebuilds, steady.evictions), (0, 0));
    }

    /// A frame that reads more envelopes than the budget holds, in the same
    /// order each time, keeps the part it read first: the next frame finds
    /// that part, where evicting in order left it finding none.
    #[test]
    fn a_frame_reading_more_than_the_budget_holds_keeps_a_stable_part() {
        let x: Vec<f64> = (0..2_000).map(f64::from).collect();
        let y: Vec<f64> = x.iter().map(|value| (value * 0.01).sin()).collect();
        let view = sweep_view(0.0, 1_999.0);
        let mut cache = DecimationCache::default();
        draw_frame(&mut cache, 1, &x, &y, view);
        let one = cache.resident_bytes;
        cache.invalidate();
        // Room for a hundred of the thousand curves a frame draws.
        cache.byte_capacity = one * 100;
        draw_frame(&mut cache, 1_000, &x, &y, view);
        let first = cache.work();
        draw_frame(&mut cache, 1_000, &x, &y, view);
        let second = cache.work().since(first);
        assert_eq!(second.hits, 100, "the part the budget holds is found again");
        assert_eq!(second.rebuilds, 900);
        assert_eq!(second.evictions, 0, "nothing the frame drew gave way");
    }

    /// The stale bound still bounds what the reader has left: a view nobody
    /// draws any more gives way to the one on screen.
    #[test]
    fn envelopes_of_a_view_the_reader_left_are_bounded_by_the_stale_cap() {
        let x: Vec<f64> = (0..2_000).map(f64::from).collect();
        let y: Vec<f64> = x.iter().map(|value| (value * 0.01).sin()).collect();
        let mut cache = DecimationCache::default();
        draw_frame(&mut cache, 500, &x, &y, sweep_view(0.0, 1_999.0));
        assert_eq!(cache.held.map.len(), 500);
        draw_frame(&mut cache, 10, &x, &y, sweep_view(0.0, 999.0));
        assert!(
            cache.held.map.len() <= STALE_ENTRY_CAP,
            "{} entries survived a view change",
            cache.held.map.len()
        );
        // The ten curves the reader is looking at are all still there.
        let before = cache.work();
        draw_frame(&mut cache, 10, &x, &y, sweep_view(0.0, 999.0));
        assert_eq!(cache.work().since(before).rebuilds, 0);
    }

    fn member<'a>(x: &'a [f64], y: &'a [f64]) -> BandMember<'a> {
        BandMember {
            x,
            y,
            parametric: false,
            shape: None,
            stored: None,
        }
    }

    /// Every member's own envelope lies inside the band, column by column,
    /// and the band is no wider than the members reach in that column and
    /// its neighbours.
    #[test]
    fn a_band_holds_every_member_and_no_more() {
        let x: Vec<f64> = (0..20_000).map(|index| f64::from(index) * 1.0e-3).collect();
        let curves: Vec<Vec<f64>> = (0..5)
            .map(|phase| {
                x.iter()
                    .map(|value| (value + f64::from(phase) * 0.3).sin())
                    .collect()
            })
            .collect();
        let view = sweep_view(0.0, 19.999);
        let members: Vec<BandMember<'_>> = curves.iter().map(|y| member(&x, y)).collect();
        let (band, _) = band_columns(&members, view);
        assert_eq!(band.len(), view.columns);
        let column = |value: f64| {
            ((XScale::Linear.normalize(value, view.x0, view.x1) * view.columns as f64) as usize)
                .min(view.columns - 1)
        };
        let mut reach = vec![[f64::INFINITY, f64::NEG_INFINITY]; view.columns];
        for y in &curves {
            for point in decimate_minmax(
                &x,
                y,
                view.x0,
                view.x1,
                XScale::Linear,
                view.columns,
                XOrientation::Ascending,
            ) {
                let [low, high] = band[column(point[0])];
                assert!(
                    low <= point[1] && point[1] <= high,
                    "{point:?} outside [{low}, {high}]"
                );
            }
            for (&value, &sample) in x.iter().zip(y) {
                let cell = &mut reach[column(value)];
                cell[0] = cell[0].min(sample);
                cell[1] = cell[1].max(sample);
            }
        }
        for (index, [low, high]) in band.iter().enumerate() {
            let neighbours = &reach[index.saturating_sub(1)..(index + 2).min(view.columns)];
            let floor = neighbours
                .iter()
                .map(|cell| cell[0])
                .fold(f64::INFINITY, f64::min);
            let ceiling = neighbours
                .iter()
                .map(|cell| cell[1])
                .fold(f64::NEG_INFINITY, f64::max);
            assert!(
                floor <= *low && *high <= ceiling,
                "column {index} widened past its members"
            );
        }
    }

    /// Zoomed past one sample per column, a band still covers every column
    /// its members' strokes cross. Folding samples alone left it a row of
    /// isolated columns that never painted.
    #[test]
    fn a_band_zoomed_past_its_samples_stays_continuous() {
        let x: Vec<f64> = (0..11).map(f64::from).collect();
        let rising: Vec<f64> = x.clone();
        let falling: Vec<f64> = x.iter().map(|value| 10.0 - value).collect();
        let members = [member(&x, &rising), member(&x, &falling)];
        let (band, _) = band_columns(&members, sweep_view(0.0, 10.0));
        assert!(
            band.iter()
                .all(|[low, high]| low.is_finite() && high.is_finite())
        );
        // At the midpoint the two strokes cross at 5.
        let [low, high] = band[band.len() / 2];
        assert!(
            (low - 5.0).abs() < 0.05 && (high - 5.0).abs() < 0.05,
            "{low} {high}"
        );
        // A quarter of the way along they are 2.5 and 7.5.
        let [low, high] = band[band.len() / 4];
        assert!(
            (low - 2.5).abs() < 0.05 && (high - 7.5).abs() < 0.05,
            "{low} {high}"
        );
    }

    /// Where no member reaches, the band has nothing to say; a hole in a
    /// member breaks its stroke there and is not bridged.
    #[test]
    fn a_band_is_empty_where_no_member_strokes() {
        let x: Vec<f64> = (0..=50).map(f64::from).collect();
        let mut y: Vec<f64> = x.iter().map(|value| value.sin()).collect();
        y[20] = f64::NAN;
        let (band, _) = band_columns(&[member(&x, &y)], sweep_view(0.0, 100.0));
        let empty = |[low, high]: [f64; 2]| low.is_nan() && high.is_nan();
        assert!(band[band.len() * 3 / 4..].iter().copied().all(empty));
        // Columns strictly between samples 19 and 21 are left to nobody.
        let hole = (19.5 / 100.0 * band.len() as f64) as usize
            ..(20.5 / 100.0 * band.len() as f64) as usize;
        assert!(band[hole].iter().copied().all(empty));
        assert!(!empty(band[(10.0 / 100.0 * band.len() as f64) as usize]));
    }

    /// On a decade pane a value at or below zero has no place, and a stroke
    /// between two values is straight in log Y.
    #[test]
    fn a_decade_band_skips_what_a_decade_pane_cannot_show() {
        let x = [0.0, 1.0, 2.0];
        let y = [-1.0, 1.0, 100.0];
        let view = TraceView {
            y0: 0.1,
            y1: 1_000.0,
            y_scale: XScale::Log10,
            ..sweep_view(0.0, 2.0)
        };
        let (band, _) = band_columns(&[member(&x, &y)], view);
        assert!(
            band[..band.len() / 2 - 1]
                .iter()
                .all(|[low, _]| low.is_nan())
        );
        // Three quarters along, halfway between 1 and 100 in log Y is 10.
        let [low, high] = band[band.len() * 3 / 4];
        assert!(
            (low.log10() - 1.0).abs() < 0.01 && (high.log10() - 1.0).abs() < 0.01,
            "{low}"
        );
    }

    /// A band is cached under its member set: a second ask reads no samples.
    #[test]
    fn a_cached_band_is_served_without_reading_its_members() {
        let x: Vec<f64> = (0..2_000).map(f64::from).collect();
        let y: Vec<f64> = x.iter().map(|value| (value * 0.01).sin()).collect();
        let view = sweep_view(0.0, 1_999.0);
        let mut cache = DecimationCache::default();
        cache.ensure_version(1);
        assert!(cache.held_band(7, view).is_none(), "nothing is kept yet");
        let first = cache.band(7, &[member(&x, &y), member(&x, &y)], view);
        let before = cache.work();
        let again = cache.band(7, &[], view);
        assert!(Arc::ptr_eq(&first, &again));
        let held = cache.held_band(7, view).expect("the band is kept");
        assert!(Arc::ptr_eq(&first, &held));
        assert_eq!(cache.work().since(before).rebuilds, 0);
        // A trace with the same key is a different reduction.
        let trace = cache.series(7, &x, &y, view, false, None);
        assert!(!Arc::ptr_eq(&first, &trace));
    }

    /// At 2.5 device pixels per point a plot is reduced to 2.5 times the
    /// columns it is reduced to at 1: one per device pixel.
    #[test]
    fn two_and_a_half_pixels_per_point_ask_two_and_a_half_times_the_columns() {
        assert_eq!(display_columns(640.0, 1.0), 640);
        assert_eq!(display_columns(640.0, 2.5), 1600);
    }

    /// A run's axis and one of its series, kept by a store that tiles them
    /// from memory, as a segment's summaries would.
    struct Tiled {
        x: Arc<Vec<f64>>,
        y: Vec<f64>,
        axis: bool,
    }

    impl rspice_results::waveform::ColumnSource for Tiled {
        fn name(&self) -> &str {
            if self.axis { "time" } else { "V(out)" }
        }

        fn store(&self) -> String {
            "run.rsr".to_owned()
        }

        fn rows(&self) -> u64 {
            self.y.len() as u64
        }

        fn read(&self, first: u64, out: &mut [f64]) -> Result<(), String> {
            let first = first as usize;
            out.copy_from_slice(&self.y[first..first + out.len()]);
            Ok(())
        }

        fn ascending(&self) -> bool {
            self.axis && self.x.is_sorted()
        }

        fn tile(
            &self,
            rows: std::ops::Range<u64>,
            x0: f64,
            x1: f64,
            pixels: usize,
        ) -> Option<Result<ColumnTile, String>> {
            let mut min = vec![f64::NAN; pixels];
            let mut max = vec![f64::NAN; pixels];
            let mut touched = vec![false; pixels];
            for row in rows.start as usize..rows.end as usize {
                let at = self.x[row];
                if !(x0..=x1).contains(&at) {
                    continue;
                }
                let pixel = (((at - x0) / (x1 - x0) * pixels as f64) as usize).min(pixels - 1);
                touched[pixel] = true;
                min[pixel] = min[pixel].min(self.y[row]);
                max[pixel] = max[pixel].max(self.y[row]);
            }
            Some(Ok(ColumnTile::Envelope { min, max, touched }))
        }
    }

    fn tiled_sine(
        rows: usize,
    ) -> (
        rspice_results::waveform::WaveformValues,
        rspice_results::waveform::WaveformValues,
    ) {
        let x: Vec<f64> = (0..rows).map(|row| row as f64).collect();
        let y: Vec<f64> = x.iter().map(|at| (at * 0.01).sin()).collect();
        tiled(&x, y)
    }

    /// `y` against `x` as a results store keeps them.
    fn tiled(
        x: &[f64],
        y: Vec<f64>,
    ) -> (
        rspice_results::waveform::WaveformValues,
        rspice_results::waveform::WaveformValues,
    ) {
        use rspice_results::waveform::{StoredWindow, WaveformValues, WindowLead};
        let x = Arc::new(x.to_vec());
        let window = StoredWindow {
            first: 0,
            rows: x.len() as u64,
            lead: WindowLead::None,
        };
        let stored = |y: Vec<f64>, axis: bool| {
            let source = Arc::new(Tiled {
                x: Arc::clone(&x),
                y,
                axis,
            });
            WaveformValues::stored(source, window).expect("the window fits the column")
        };
        (stored(x.to_vec(), true), stored(y, false))
    }

    /// A reader service whose reads arrive only when the test lets them.
    #[derive(Default)]
    struct Patient {
        held: std::sync::Mutex<
            Vec<(
                rspice_results::waveform::Read,
                rspice_results::waveform::ReadValue,
            )>,
        >,
        asked: std::sync::Mutex<
            Vec<(
                rspice_results::waveform::WaveformValues,
                rspice_results::waveform::WaveformValues,
                rspice_results::waveform::Read,
            )>,
        >,
    }

    impl Patient {
        /// Every read asked for so far arrives.
        fn arrive(&self) {
            let asked = std::mem::take(&mut *self.asked.lock().unwrap());
            for (values, x, read) in asked {
                let value = rspice_results::waveform::perform(&values, &x, read);
                self.held.lock().unwrap().push((read, value));
            }
        }
    }

    impl rspice_results::waveform::ReadService for Patient {
        fn request(
            &self,
            run: u64,
            values: &rspice_results::waveform::WaveformValues,
            x: &rspice_results::waveform::WaveformValues,
            read: rspice_results::waveform::Read,
        ) -> Option<rspice_results::waveform::ReadValue> {
            if let Some(value) = self.held(run, values, read) {
                return Some(value);
            }
            let mut asked = self.asked.lock().unwrap();
            if !asked.iter().any(|(_, _, queued)| *queued == read) {
                asked.push((values.clone(), x.clone(), read));
            }
            None
        }

        fn held(
            &self,
            _run: u64,
            _values: &rspice_results::waveform::WaveformValues,
            read: rspice_results::waveform::Read,
        ) -> Option<rspice_results::waveform::ReadValue> {
            let held = self.held.lock().unwrap();
            held.iter()
                .find(|(kept, _)| *kept == read)
                .map(|(_, value)| value.clone())
        }
    }

    /// A stored sweep that falls, or turns round, is drawn as the same
    /// samples in memory are at every zoom, both branches of it, alone and in
    /// a band.
    #[test]
    fn a_stored_sweep_that_falls_or_turns_round_is_drawn_as_one_in_memory() {
        for x in [
            vec![5.0, 4.0, 3.0, 2.0, 1.0, 0.0],
            vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 4.0, 3.0, 2.0, 1.0, 0.0],
        ] {
            let y: Vec<f64> = (0..x.len()).map(|row| row as f64).collect();
            let shape = SweepShape::of(&x);
            let (stored_x, stored_y) = tiled(&x, y.clone());
            let stored = super::super::spec::StoredSamples {
                x: &stored_x,
                y: &stored_y,
            };
            for view in [sweep_view(0.0, 5.0), sweep_view(3.2, 4.2)] {
                let mut cache = DecimationCache::default();
                cache.ensure_version(1);
                let drawn = cache
                    .stored_series(Some(1), stored, view, false, Some(&shape))
                    .0;
                let held = cache.series(2, &x, &y, view, false, Some(&shape));
                assert!(!held.is_empty());
                assert_eq!(drawn, held, "{x:?} at {view:?}");

                let member = BandMember {
                    x: &x,
                    y: &y,
                    parametric: false,
                    shape: Some(&shape),
                    stored: None,
                };
                let kept = BandMember {
                    x: &[],
                    y: &[],
                    stored: Some(stored),
                    ..member
                };
                let columns = |member: BandMember<'_>| {
                    let columns = band_columns(&[member], view).0;
                    columns
                        .iter()
                        .map(|c| c.map(f64::to_bits))
                        .collect::<Vec<_>>()
                };
                assert_eq!(columns(kept), columns(member), "{x:?} at {view:?}");
            }
        }
    }

    /// A stored trace is drawn from what the reader holds: nothing before its
    /// first tile arrives, then that tile, kept; zoomed in, the coarser tile
    /// it already holds stands in, kept for no later frame, until the view's
    /// own arrives and sharpens it.
    #[test]
    fn a_tile_not_yet_read_draws_its_coarser_parent_and_refines() {
        let reader: &'static Patient = Box::leak(Box::default());
        let (x, y) = tiled_sine(100_000);
        let stored = super::super::spec::StoredSamples { x: &x, y: &y };
        let mut cache = DecimationCache::default();
        cache.ensure_version(1);
        rspice_results::waveform::read_through(reader, || {
            let whole = sweep_view(0.0, 99_999.0);
            assert!(
                cache
                    .stored_series(Some(1), stored, whole, false, None)
                    .0
                    .is_empty(),
                "nothing is drawn before a tile arrives"
            );
            reader.arrive();
            let first = cache.stored_series(Some(1), stored, whole, false, None).0;
            assert!(!first.is_empty(), "the arrived tile is drawn");
            let again = cache.stored_series(Some(1), stored, whole, false, None).0;
            assert!(Arc::ptr_eq(&first, &again), "the view's own tile is kept");

            let zoomed = sweep_view(10_000.0, 22_500.0);
            let in_view = |envelope: &[[f64; 2]]| {
                envelope
                    .iter()
                    .filter(|point| (zoomed.x0..=zoomed.x1).contains(&point[0]))
                    .count()
            };
            let standing_in = cache.stored_series(Some(1), stored, zoomed, false, None).0;
            assert!(
                in_view(&standing_in) > 0,
                "the coarser tile draws the zoomed view"
            );
            let still = cache.stored_series(Some(1), stored, zoomed, false, None).0;
            assert!(!Arc::ptr_eq(&standing_in, &still), "a stand-in is not kept");

            reader.arrive();
            let refined = cache.stored_series(Some(1), stored, zoomed, false, None).0;
            assert!(
                in_view(&refined) >= zoomed.columns,
                "the view's own tile has a pixel in every column: {} points",
                in_view(&refined)
            );
            assert!(in_view(&refined) > 4 * in_view(&standing_in));
            let kept = cache.stored_series(Some(1), stored, zoomed, false, None).0;
            assert!(Arc::ptr_eq(&refined, &kept), "the refined envelope is kept");
        });
    }
}
