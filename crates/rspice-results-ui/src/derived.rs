//! Shared derived display columns and measurements for result viewers.
//! The host supplies source keys and decides when source changes require reset.

use rspice_results::waveform::{
    Fetched, HeldColumn, SharedWaveformValues, SharingKey, ValueExtent,
};

mod classifying;
mod extrema;
mod measuring;

pub use classifying::{Classification, FRAME_AXIS_SAMPLES, classifying_off_frame};
pub use extrema::{ExtremaIndex, Extremes};

/// Source key, interval endpoint bits and branch ordinal.
pub type WindowStatsKey = (u64, u64, u64, usize);
/// Exact interval measurement or its retained diagnostic.
pub type WindowStats = Result<
    rspice_results::measurements::IntervalStatistics,
    rspice_results::measurements::MeasurementError,
>;
type CachedWindowStats = ((u64, u64), WindowStats);

/// Cache of series derived from waveform data (dB conversions), cleared when
/// the simulation data version changes.
#[derive(Debug, Clone, Default)]
pub struct DerivedSeries {
    version: u64,
    map: std::collections::HashMap<u64, SharedWaveformValues>,
    /// Cached finite (min, max) per series key — axis autoranges must not
    /// rescan millions of samples per frame.
    ranges: std::collections::HashMap<u64, Option<(f64, f64)>>,
    /// Block extremes per series key, so a pane fits the X window it shows
    /// without reading every sample in it on every frame.
    extrema: std::collections::HashMap<u64, std::sync::Arc<ExtremaIndex>>,
    /// Gap-aware overview knots, bounded by the caller's drawing budget.
    overview_indices: std::collections::HashMap<u64, std::sync::Arc<Vec<usize>>>,
    /// A strip's overview miniature per trace and scale, read once per data
    /// version rather than on every frame the lane is drawn.
    overviews: std::collections::HashMap<u64, std::sync::Arc<OverviewMiniature>>,
    /// Cached windowed (min, max, rms) measurements, keyed by
    /// (series key, window-start bits, window-end bits).
    stats: std::collections::HashMap<(u64, usize), CachedWindowStats>,
    /// Cached monotone structure of a series' X column, per series key.
    ///
    /// Classifying costs one pass over the abscissa, and the renderer, the
    /// cursor readout and the marker hit test all need the same answer on
    /// every frame. It is held here rather than on the trace because only the
    /// cache knows when the data behind it changed.
    shapes: std::collections::HashMap<u64, std::sync::Arc<rspice_results::sampling::SweepShape>>,
    /// The curves' shapes before the data last changed, per series key: while an axis held in
    /// memory is classified away from the frame, its curve keeps the shape it had, when that
    /// shape still lies within the axis.
    shapes_before:
        std::collections::HashMap<u64, std::sync::Arc<rspice_results::sampling::SweepShape>>,
    /// The axes held in memory that builds handed away from the frame to classify.
    classifying: classifying::Classifying,
    /// The axes the build under way did without, each as it was classified away from the frame.
    unshaped: std::collections::HashMap<SharingKey, Classification>,
    /// How many samples of axes held in memory the build under way classified itself.
    classified_here: usize,
    /// The structure of each distinct X axis one build of the strips classified, with the axis,
    /// held so that its key names it while the build lasts: the curves of a run share its axis,
    /// which is classified once rather than once a curve.
    axis_shapes: std::collections::HashMap<
        SharingKey,
        (
            SharedWaveformValues,
            std::sync::Arc<rspice_results::sampling::SweepShape>,
        ),
    >,
    /// The stored columns the build under way did without, each still being read off the frame.
    unread: std::collections::HashMap<SharingKey, SharedWaveformValues>,
    /// How many times a build did without a column.
    misses: u64,
    /// An analysis' committed event history as lanes, per analysis key.
    /// Reading every point is a pass over the history, so it is done once per
    /// data version rather than each time the strips are rebuilt.
    event_lanes: std::collections::HashMap<u64, std::sync::Arc<crate::waves::logic::EventLanes>>,
    /// A bus word reassembled from its members, per bus row and reader, with
    /// the window its lanes were read over, so a reader's grouping is not
    /// reassembled on every frame it is drawn. A stored run's lanes are read a
    /// window at a time; the word over a window no longer shown is dropped
    /// when its row is read over another.
    bus_lanes:
        std::collections::HashMap<u64, (BusWindow, std::sync::Arc<crate::waves::logic::BusLane>)>,
    /// A curve paired with the abscissa its pane is drawn against, per pair
    /// identity: merging two grids is a pass over both, and the pane is drawn
    /// every frame.
    xy_curves: std::collections::HashMap<u64, XyCurveMemo>,
    /// The extent of a stored series over its whole record and over the last
    /// window asked of it, per series key: a steady view reads no tile for its
    /// fit.
    stored_extents: std::collections::HashMap<u64, StoredExtentMemo>,
    /// The stored extents a frame left to be measured away from it.
    measuring: measuring::Measuring,
    /// The Measurements table's measurements, the last finished and the one
    /// under way, each with what it measures; kept across data versions, as
    /// what it measures names the build of the models it was taken of.
    measurements: crate::waves::readout::MeasurementsMemo,
    /// What each pane's traces draw over their whole record and over the
    /// last window asked of it, per strip, for the strip's revision alone:
    /// a frame that changes neither the strip nor the data reads a pane's
    /// answer, not every trace of it.
    pane_extremes: std::collections::HashMap<u64, StripExtremesMemo>,
    /// How many times stored extents measured away from the frame have
    /// arrived: a pane's answer kept while some of its traces were being
    /// measured stands until more arrive.
    measured_arrivals: u64,
    /// Why the first column that could not be read could not be, until
    /// [`Self::take_refusal`] takes it.
    refusal: Option<String>,
}

/// Which pane an answer is of: its strip, the strip's revision, and a digest
/// of the traces the pane draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PaneOf {
    pub(crate) strip: u64,
    pub(crate) revision: u64,
    pub(crate) traces: u64,
}

/// The answers of a strip's panes, for one revision of the strip.
#[derive(Debug, Clone, Default)]
struct StripExtremesMemo {
    revision: u64,
    panes: std::collections::HashMap<u64, PaneExtremesMemo>,
}

/// A pane's extremes over its whole record, and over the last window asked
/// of it by its bounds' bits.
#[derive(Debug, Clone, Default)]
struct PaneExtremesMemo {
    whole: Option<KeptExtremes>,
    window: Option<((u64, u64), KeptExtremes)>,
    /// How its traces stand among one another, with the traces selected it
    /// was worked out for, and [`KeptExtremes::measuring`]'s count.
    standing: Option<(u64, Option<u64>, crate::waves::standing::Standing)>,
}

/// A pane's extremes as kept, and, when some of its traces were still being
/// measured away from the frame, how many measurements had arrived then.
#[derive(Debug, Clone, Copy)]
struct KeptExtremes {
    extremes: Extremes,
    measuring: Option<u64>,
}

/// A stored series' extent over its whole record, and over the last window
/// asked of it by its bounds' bits. A pane asks both on every frame, whether
/// it draws anything over the whole record and its fit over the window it
/// shows, so each is kept beside the other rather than in its place.
#[derive(Debug, Clone, Copy, Default)]
struct StoredExtentMemo {
    whole: Option<Option<rspice_results::waveform::ValueExtent>>,
    window: Option<((u64, u64), Option<rspice_results::waveform::ValueExtent>)>,
}

/// How many unmeasured stored series a frame measures itself: each reads a
/// tile of its store, tens of microseconds, so about this many fill a
/// sixtieth of a second. The rest are measured away from the frame; the page
/// has one thread, and measures them all.
pub const FRAME_EXTENTS: usize = if cfg!(target_arch = "wasm32") {
    usize::MAX
} else {
    256
};

/// A stored series' extent as a frame has it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StoredExtent {
    /// Measured: `None` when the series cannot tile.
    Measured(Option<ValueExtent>),
    /// Being measured away from the frame. Meanwhile, the extent last
    /// measured of the series over another window, or its whole record's,
    /// if either has been.
    Measuring(Option<ValueExtent>),
}

/// What a strip's overview lane draws of its trace: the vertical fit and the
/// gap-separated segments of the miniature.
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewMiniature {
    pub range: Option<(f64, f64)>,
    pub segments: Vec<Vec<(f64, f64)>>,
}

/// The bits of the window a bus word's lanes were read over; `None` for lanes
/// that hold every point.
pub type BusWindow = Option<(u64, u64)>;

type XyCurveMemo = Result<std::sync::Arc<crate::waves::xy::XyCurve>, crate::waves::xy::XyRefusal>;

impl DerivedSeries {
    /// Observe the bounded measurement cache in application integration tests.
    #[cfg(feature = "test-support")]
    pub fn window_stats_count(&self) -> usize {
        self.stats.len()
    }

    /// The Measurements table's measurements between frames.
    pub(crate) fn measurements_mut(&mut self) -> &mut crate::waves::readout::MeasurementsMemo {
        &mut self.measurements
    }

    /// Discard derived values when the host supplies a different data version.
    pub fn ensure_version(&mut self, version: u64) {
        if self.version != version {
            self.map.clear();
            self.ranges.clear();
            self.extrema.clear();
            self.overview_indices.clear();
            self.overviews.clear();
            self.stats.clear();
            self.shapes_before = std::mem::take(&mut self.shapes);
            self.classifying.keep_under_way();
            self.axis_shapes.clear();
            self.unread.clear();
            self.unshaped.clear();
            self.event_lanes.clear();
            self.bus_lanes.clear();
            self.xy_curves.clear();
            self.stored_extents.clear();
            self.measuring.forget();
            self.pane_extremes.clear();
            self.version = version;
        }
    }

    pub fn overview_indices_or(
        &mut self,
        key: u64,
        build: impl FnOnce() -> Vec<usize>,
    ) -> std::sync::Arc<Vec<usize>> {
        std::sync::Arc::clone(
            self.overview_indices
                .entry(key)
                .or_insert_with(|| std::sync::Arc::new(build())),
        )
    }

    /// The overview miniature held under `key`, if one was kept.
    pub fn overview(&self, key: u64) -> Option<std::sync::Arc<OverviewMiniature>> {
        self.overviews.get(&key).cloned()
    }

    /// Keep `miniature` under `key` until the data version changes.
    pub fn keep_overview(
        &mut self,
        key: u64,
        miniature: OverviewMiniature,
    ) -> std::sync::Arc<OverviewMiniature> {
        let miniature = std::sync::Arc::new(miniature);
        self.overviews
            .insert(key, std::sync::Arc::clone(&miniature));
        miniature
    }

    /// The monotone structure of `x`, a curve's X axis, kept under the curve's `key`. An axis its
    /// run checked ascends is not read. Any other is classified once for all the curves of a
    /// build that share it: from its samples in memory, or once the reader service holds it
    /// whole, as it reads a stored axis off the frame. `None` while that read is on its way, or
    /// was refused, keeping nothing: a build after it has arrived asks again. While an axis held
    /// in memory is classified away from the frame, the curve keeps the shape it had before the
    /// data changed, when that shape lies within the axis, and has none otherwise: a running
    /// transient's axis grown by a tick draws what it drew until its new shape arrives. `held`
    /// as for [`Self::axis_shape`].
    pub fn axis_shape_or(
        &mut self,
        key: u64,
        x: &SharedWaveformValues,
        held: bool,
    ) -> Option<std::sync::Arc<rspice_results::sampling::SweepShape>> {
        if let Some(hit) = self.shapes.get(&key) {
            return Some(std::sync::Arc::clone(hit));
        }
        let Some(shape) = self.axis_shape(x, held) else {
            if x.is_stored() {
                return None;
            }
            return self
                .shapes_before
                .get(&key)
                .filter(|shape| shape.runs().iter().all(|run| run.end <= x.len()))
                .cloned();
        };
        self.shapes.insert(key, std::sync::Arc::clone(&shape));
        Some(shape)
    }

    /// The monotone structure of `x`, a curve's X axis, as
    /// [`Self::axis_shape_or`] finds it, kept for the build alone: every
    /// curve of the build that shares the axis shares its structure. An axis
    /// held in memory is classified here while the build has classified fewer
    /// than [`FRAME_AXIS_SAMPLES`], and past them on a thread, `None` until it
    /// has arrived, when it is `held`, a column of the run, the same from one
    /// build to the next, so that a later build finds its shape, and at least
    /// a block of the store long. An axis a build projects is new to every
    /// build, as are the short columns of the sheets that derive an analysis
    /// as they draw it: each is classified where it is met.
    pub fn axis_shape(
        &mut self,
        x: &SharedWaveformValues,
        held: bool,
    ) -> Option<std::sync::Arc<rspice_results::sampling::SweepShape>> {
        use rspice_results::sampling::SweepShape;
        let sharing = x.sharing_key();
        if let Some((_, shape)) = self.axis_shapes.get(&sharing) {
            return Some(std::sync::Arc::clone(shape));
        }
        let shape = if x.is_ascending_axis() {
            std::sync::Arc::new(SweepShape::ascending(x.len()))
        } else if let Some(samples) = x.in_memory() {
            if let Some(shape) = self.classifying.arrived(x) {
                shape
            } else {
                let away = held
                    && samples.len() >= rspice_results::waveform::BLOCK_SAMPLES
                    && self.classified_here + samples.len() > FRAME_AXIS_SAMPLES;
                if let Some(classification) = away.then(|| self.classifying.ask(x)).flatten() {
                    self.unshaped.insert(sharing, classification);
                    return None;
                }
                self.classified_here += samples.len();
                std::sync::Arc::new(SweepShape::of(samples))
            }
        } else {
            std::sync::Arc::new(SweepShape::of(&self.whole(x)?))
        };
        self.axis_shapes
            .insert(sharing, (x.clone(), std::sync::Arc::clone(&shape)));
        Some(shape)
    }

    /// Let go of the axes a build of the strips classified.
    pub fn forget_build_axes(&mut self) {
        self.axis_shapes.clear();
        self.classified_here = 0;
    }

    /// The axes held in memory that builds did without since they were last taken: a build after
    /// one has arrived gives the curves on it their shape. One that arrived while its build went
    /// on is among them, as that build drew its curves without it.
    pub(crate) fn take_unshaped(&mut self) -> Vec<Classification> {
        self.unshaped.drain().map(|(_, axis)| axis).collect()
    }

    /// Fetch or classify the monotone structure of a series' X column.
    pub fn shape_or(
        &mut self,
        key: u64,
        build: impl FnOnce() -> rspice_results::sampling::SweepShape,
    ) -> std::sync::Arc<rspice_results::sampling::SweepShape> {
        if let Some(hit) = self.shapes.get(&key) {
            return std::sync::Arc::clone(hit);
        }
        let shape = std::sync::Arc::new(build());
        self.shapes.insert(key, std::sync::Arc::clone(&shape));
        shape
    }

    /// Fetch or read an analysis' event history as lanes.
    pub fn event_lanes_or(
        &mut self,
        key: u64,
        build: impl FnOnce() -> crate::waves::logic::EventLanes,
    ) -> std::sync::Arc<crate::waves::logic::EventLanes> {
        std::sync::Arc::clone(
            self.event_lanes
                .entry(key)
                .or_insert_with(|| std::sync::Arc::new(build())),
        )
    }

    /// Fetch the bus word kept under `key` over `window`, or reassemble it,
    /// replacing the word kept for another window.
    pub fn bus_lane_or(
        &mut self,
        key: u64,
        window: BusWindow,
        build: impl FnOnce() -> crate::waves::logic::BusLane,
    ) -> std::sync::Arc<crate::waves::logic::BusLane> {
        if let Some((held, lane)) = self.bus_lanes.get(&key)
            && *held == window
        {
            return std::sync::Arc::clone(lane);
        }
        let lane = std::sync::Arc::new(build());
        self.bus_lanes
            .insert(key, (window, std::sync::Arc::clone(&lane)));
        lane
    }

    /// How many bus words are kept.
    #[cfg(any(test, feature = "test-support"))]
    pub fn bus_lane_count(&self) -> usize {
        self.bus_lanes.len()
    }

    /// Fetch or pair one curve with its pane's abscissa.
    /// The pairing memoised under `key`, if one is.
    pub fn xy_curve(&self, key: u64) -> Option<XyCurveMemo> {
        self.xy_curves.get(&key).cloned()
    }

    pub fn xy_curve_or(
        &mut self,
        key: u64,
        build: impl FnOnce() -> Result<crate::waves::xy::XyCurve, crate::waves::xy::XyRefusal>,
    ) -> XyCurveMemo {
        self.xy_curves
            .entry(key)
            .or_insert_with(|| build().map(std::sync::Arc::new))
            .clone()
    }

    /// Fetch or compute the cached finite (min, max) of a series.
    /// The extent of the stored series under `key` over `window`, or over its
    /// whole record when there is none: the whole record's built once per
    /// data version, a window's when it differs from the last window asked of
    /// the key.
    pub fn stored_extent_or(
        &mut self,
        key: u64,
        window: Option<(f64, f64)>,
        build: impl FnOnce() -> Option<rspice_results::waveform::ValueExtent>,
    ) -> Option<rspice_results::waveform::ValueExtent> {
        let memo = self.stored_extents.entry(key).or_default();
        let Some((x0, x1)) = window else {
            return *memo.whole.get_or_insert_with(build);
        };
        let bits = (x0.to_bits(), x1.to_bits());
        if let Some((held, extent)) = memo.window
            && held == bits
        {
            return extent;
        }
        let extent = build();
        memo.window = Some((bits, extent));
        extent
    }

    /// The extent of the stored series `key`, `y` against `x`, over `window`,
    /// or over its whole record when there is none, kept as
    /// [`Self::stored_extent_or`] keeps it. One not kept nor asked for is
    /// measured here while `here` lasts, taking one from it, and asked for
    /// away from the frame after; [`Self::measure_asked_extents`] sends what
    /// was asked.
    pub fn stored_extent(
        &mut self,
        key: u64,
        window: Option<(f64, f64)>,
        (x, y): (&SharedWaveformValues, &SharedWaveformValues),
        here: &mut usize,
    ) -> StoredExtent {
        let memo = self.stored_extents.get(&key).copied().unwrap_or_default();
        let kept = match measuring::bits(window) {
            None => memo.whole,
            Some(bits) => memo
                .window
                .filter(|(held, _)| *held == bits)
                .map(|(_, extent)| extent),
        };
        if let Some(extent) = kept {
            return StoredExtent::Measured(extent);
        }
        let asked = self.measuring.asked_for(key, window);
        if !asked && *here > 0 {
            *here -= 1;
            return StoredExtent::Measured(
                self.stored_extent_or(key, window, || y.extent_over(x, window)),
            );
        }
        if !asked {
            self.measuring.ask(key, window, (x, y));
        }
        StoredExtent::Measuring(match window {
            None => None,
            Some(_) => memo
                .window
                .and_then(|(_, extent)| extent)
                .or(memo.whole.flatten()),
        })
    }

    /// Keep the stored extents measured away from the frame that have
    /// arrived.
    pub fn keep_measured_extents(&mut self) {
        let arrived = self.measuring.arrived();
        if !arrived.is_empty() {
            self.measured_arrivals = self.measured_arrivals.wrapping_add(1);
        }
        for (key, bits, extent) in arrived {
            let memo = self.stored_extents.entry(key).or_default();
            match bits {
                None => memo.whole = Some(extent),
                Some(bits) => memo.window = Some((bits, extent)),
            }
        }
    }

    /// What the pane `pane` drew over `window`, or over its whole record
    /// when there is none, as last kept for the strip's revision. An answer
    /// kept while traces were being measured stands until measurements
    /// arrive.
    pub(crate) fn pane_extremes(
        &self,
        pane: PaneOf,
        window: Option<(f64, f64)>,
    ) -> Option<Extremes> {
        let strip = self
            .pane_extremes
            .get(&pane.strip)
            .filter(|strip| strip.revision == pane.revision)?;
        let memo = strip.panes.get(&pane.traces)?;
        let kept = match measuring::bits(window) {
            None => memo.whole,
            Some(bits) => memo
                .window
                .filter(|(held, _)| *held == bits)
                .map(|(_, kept)| kept),
        }?;
        kept.measuring
            .is_none_or(|arrivals| arrivals == self.measured_arrivals)
            .then_some(kept.extremes)
    }

    /// Keep what the pane `pane` drew over `window`, `measuring` when some
    /// of its traces were still being measured. An answer of an earlier
    /// revision of the strip is let go.
    pub(crate) fn keep_pane_extremes(
        &mut self,
        pane: PaneOf,
        window: Option<(f64, f64)>,
        (extremes, measuring): (Extremes, bool),
    ) {
        let kept = KeptExtremes {
            extremes,
            measuring: measuring.then_some(self.measured_arrivals),
        };
        let memo = self.pane_memo(pane);
        match measuring::bits(window) {
            None => memo.whole = Some(kept),
            Some(bits) => memo.window = Some((bits, kept)),
        }
    }

    /// How the traces of the pane `pane` stand among one another with
    /// `selected` selected, as last kept; it stands as long as
    /// [`Self::pane_extremes`]'s answer does.
    pub(crate) fn pane_standing(
        &self,
        pane: PaneOf,
        selected: u64,
    ) -> Option<crate::waves::standing::Standing> {
        let strip = self
            .pane_extremes
            .get(&pane.strip)
            .filter(|strip| strip.revision == pane.revision)?;
        let (of, measuring, standing) = strip.panes.get(&pane.traces)?.standing.as_ref()?;
        (*of == selected && measuring.is_none_or(|arrivals| arrivals == self.measured_arrivals))
            .then(|| standing.clone())
    }

    /// Keep how the traces of the pane `pane` stand with `selected`
    /// selected, `measuring` when some were still being measured.
    pub(crate) fn keep_pane_standing(
        &mut self,
        pane: PaneOf,
        (selected, measuring): (u64, bool),
        standing: crate::waves::standing::Standing,
    ) {
        let measuring = measuring.then_some(self.measured_arrivals);
        self.pane_memo(pane).standing = Some((selected, measuring, standing));
    }

    /// The answers kept for the pane `pane`. Those of an earlier revision of
    /// its strip are let go.
    fn pane_memo(&mut self, pane: PaneOf) -> &mut PaneExtremesMemo {
        let strip = self.pane_extremes.entry(pane.strip).or_default();
        if strip.revision != pane.revision {
            strip.panes.clear();
            strip.revision = pane.revision;
        }
        strip.panes.entry(pane.traces).or_default()
    }

    /// Whether stored extents asked for are still to be measured.
    pub(crate) fn measuring_extents(&self) -> bool {
        self.measuring.under_way()
    }

    /// Send the stored extents asked for to be measured away from the frame,
    /// unless some already are.
    pub fn measure_asked_extents(&mut self) {
        self.measuring.send();
    }

    /// Wake `ctx` when stored extents measured, or axes classified, away from
    /// the frame arrive.
    pub fn wake_on_measured_extents(&mut self, ctx: &egui::Context) {
        self.measuring.wake(ctx);
        self.classifying.wake(ctx);
    }

    pub fn range_or(
        &mut self,
        key: u64,
        build: impl FnOnce() -> Option<(f64, f64)>,
    ) -> Option<(f64, f64)> {
        *self.ranges.entry(key).or_insert_with(build)
    }

    /// Fetch or build the block extremes of `values` under `key`. A key
    /// whose summary was built from other values is rebuilt, so a reused key
    /// can never answer for a different series. `note_samples` hears how
    /// many samples a build read.
    pub fn extrema_or(
        &mut self,
        key: u64,
        values: &[f64],
        note_samples: impl FnOnce(usize),
    ) -> std::sync::Arc<ExtremaIndex> {
        if let Some(hit) = self.extrema.get(&key)
            && hit.describes(values)
        {
            return std::sync::Arc::clone(hit);
        }
        note_samples(values.len());
        let index = std::sync::Arc::new(ExtremaIndex::build(values));
        self.extrema.insert(key, std::sync::Arc::clone(&index));
        // The pass that built the summary read the whole-record range too,
        // and a reader of `range_or` under the same key (the shared X axis'
        // overview) need not make another.
        self.ranges
            .entry(key)
            .or_insert_with(|| index.whole().range());
        index
    }

    /// Keep one interval per source/branch. Cursor dragging must not retain a
    /// new measurement for every historical pointer position.
    pub fn stats_or(
        &mut self,
        key: WindowStatsKey,
        build: impl FnOnce() -> WindowStats,
    ) -> WindowStats {
        let (source, a, b, branch) = key;
        let window = (a, b);
        if let Some(&(cached_window, value)) = self.stats.get(&(source, branch))
            && cached_window == window
        {
            return value;
        }
        let value = build();
        self.stats.insert((source, branch), (window, value));
        value
    }

    /// Fetch or build a derived series under `key`.
    pub fn get_or(
        &mut self,
        key: u64,
        build: impl FnOnce() -> SharedWaveformValues,
    ) -> SharedWaveformValues {
        if let Some(hit) = self.map.get(&key) {
            return hit.clone();
        }
        let series = build();
        self.map.insert(key, series.clone());
        series
    }

    /// Every sample of `values`. A stored column is read off the frame: until it has arrived a
    /// build does without it, and [`Self::take_unread`] names it, so that a build is made again
    /// once it is there.
    pub fn whole(&mut self, values: &SharedWaveformValues) -> Option<HeldColumn> {
        match values.fetch_whole() {
            Fetched::Ready(samples) => Some(samples),
            Fetched::Pending => {
                self.misses = self.misses.wrapping_add(1);
                self.unread
                    .entry(values.sharing_key())
                    .or_insert_with(|| values.clone());
                None
            }
            Fetched::Refused(reason) => {
                self.refusal.get_or_insert(reason);
                None
            }
        }
    }

    /// Why a column a build asked for since this was last taken could not be read, if one could
    /// not: the first one's reason.
    pub(crate) fn take_refusal(&mut self) -> Option<String> {
        self.refusal.take()
    }

    /// How many times a build did without a column so far: what was made while this grew waits
    /// for one.
    pub(crate) fn misses(&self) -> u64 {
        self.misses
    }

    /// The columns builds did without since they were last taken.
    pub(crate) fn take_unread(&mut self) -> Vec<SharedWaveformValues> {
        self.unread.drain().map(|(_, values)| values).collect()
    }

    /// The series `build` makes of the columns it reads, kept under `key` once it has them all:
    /// a series kept needs its columns no more, so builds made as columns arrive come to an end
    /// however few of them the reader service holds at once.
    pub(crate) fn kept_or(
        &mut self,
        key: u64,
        build: impl FnOnce(&mut Self) -> Option<SharedWaveformValues>,
    ) -> Option<SharedWaveformValues> {
        if let Some(hit) = self.map.get(&key) {
            return Some(hit.clone());
        }
        let series = build(self)?;
        self.map.insert(key, series.clone());
        Some(series)
    }

    /// The samples of `values` at `rows`, kept under `key`.
    pub(crate) fn rows_or(
        &mut self,
        key: u64,
        values: &SharedWaveformValues,
        rows: &[usize],
    ) -> Option<SharedWaveformValues> {
        self.kept_or(key, |derived| {
            let held = derived.whole(values)?;
            rows.iter()
                .map(|&row| held.get(row).copied())
                .collect::<Option<Vec<f64>>>()
                .map(Into::into)
        })
    }

    /// The series `build` makes of every sample of `source`, cached under `key`. A stored source
    /// is read off the frame: until it has arrived the series is empty and is not kept.
    fn derive(
        &mut self,
        key: u64,
        source: &SharedWaveformValues,
        build: impl FnOnce(&[f64]) -> Vec<f64>,
    ) -> SharedWaveformValues {
        self.kept_or(key, |derived| {
            derived.whole(source).map(|samples| build(&samples).into())
        })
        .unwrap_or_default()
    }

    /// 20·log₁₀ of a linear-magnitude series, cached under `key`.
    pub fn db(&mut self, key: u64, magnitude: &SharedWaveformValues) -> SharedWaveformValues {
        self.derive(key, magnitude, |magnitude| {
            magnitude.iter().map(|&m| 20.0 * m.log10()).collect()
        })
    }

    /// Key-space bit separating unwrapped-phase entries from the dB entries,
    /// which share the `(analysis << 32 | waveform)` key convention.
    const UNWRAP_KEY_BIT: u64 = 1 << 62;

    /// Key-space bit for nV/√Hz noise-density projections of retained
    /// V²/Hz PSD series, sharing the same key convention.
    const NOISE_DENSITY_KEY_BIT: u64 = 1 << 61;

    /// nV/√Hz spectral density of a retained V²/Hz PSD series, cached
    /// under `key` like `db`.
    pub fn noise_density_nv(
        &mut self,
        key: u64,
        psd_v2_per_hz: &SharedWaveformValues,
    ) -> SharedWaveformValues {
        self.derive(Self::NOISE_DENSITY_KEY_BIT | key, psd_v2_per_hz, |psd| {
            psd.iter().copied().map(density_nv).collect()
        })
    }

    /// Continuous (unwrapped) copy of a ±180°-wrapped phase-degree series,
    /// cached under `key` like `db`.
    pub fn unwrapped(
        &mut self,
        key: u64,
        phase_deg: &SharedWaveformValues,
    ) -> SharedWaveformValues {
        self.derive(
            Self::UNWRAP_KEY_BIT | key,
            phase_deg,
            rspice_results::calculator::functions::unwrap_phase_deg,
        )
    }
}

/// The density in nV/√Hz of the power density `psd` in V²/Hz. A negative
/// one clamps to zero rather than inventing a NaN the plot would silently
/// drop.
pub(crate) fn density_nv(psd: f64) -> f64 {
    if psd.is_finite() {
        1.0e9 * psd.max(0.0).sqrt()
    } else {
        f64::NAN
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_transforms_preserve_gaps_and_restart_phase_after_them() {
        let mut derived = DerivedSeries::default();
        let values = SharedWaveformValues::from(vec![1.0, f64::NAN, 4.0]);
        assert!(derived.db(1, &values).in_memory().unwrap()[1].is_nan());
        let noise = derived.noise_density_nv(1, &values);
        assert!(noise.in_memory().unwrap()[1].is_nan());
        assert_eq!(noise.in_memory().unwrap()[2], 2.0e9);
        let phase = derived.unwrapped(
            1,
            &SharedWaveformValues::from(vec![170.0, -170.0, f64::NAN, -170.0, 170.0]),
        );
        assert_eq!(&phase.in_memory().unwrap()[..2], &[170.0, 190.0]);
        assert!(phase.in_memory().unwrap()[2].is_nan());
        assert_eq!(&phase.in_memory().unwrap()[3..], &[-170.0, -190.0]);
    }
}

#[cfg(test)]
mod stored_extent_tests {
    use super::DerivedSeries;
    use rspice_results::waveform::ValueExtent;

    /// A pane asks a stored curve's extent over its whole record and over the
    /// window it shows on every frame: neither answer is read again while the
    /// view stands, and a new window is read once.
    #[test]
    fn a_curves_whole_and_windowed_extents_are_each_read_once_while_the_view_stands() {
        let mut derived = DerivedSeries::default();
        let reads = std::cell::Cell::new(0);
        let extent = |min: f64| ValueExtent {
            min,
            max: min + 1.0,
            min_positive: min + 1.0,
        };
        let read = |min: f64| {
            reads.set(reads.get() + 1);
            Some(extent(min))
        };
        for _frame in 0..5 {
            assert_eq!(
                derived.stored_extent_or(7, None, || read(0.0)),
                Some(extent(0.0))
            );
            assert_eq!(
                derived.stored_extent_or(7, Some((1.0, 2.0)), || read(5.0)),
                Some(extent(5.0))
            );
        }
        assert_eq!(
            reads.get(),
            2,
            "one read each for the whole record and the window"
        );
        assert_eq!(
            derived.stored_extent_or(7, Some((1.0, 3.0)), || read(6.0)),
            Some(extent(6.0))
        );
        assert_eq!(
            derived.stored_extent_or(7, None, || read(9.0)),
            Some(extent(0.0)),
            "the whole record's extent outlives a change of window"
        );
        assert_eq!(reads.get(), 3);
    }
}

#[cfg(test)]
mod bus_word_tests {
    use super::DerivedSeries;
    use crate::waves::logic::BusLane;

    /// A user bus's word read over window after window, as a stored run's
    /// lanes are while the reader pans, keeps only the word over the window
    /// the reader is shown.
    #[test]
    fn a_bus_word_over_a_window_no_longer_shown_is_dropped() {
        let mut derived = DerivedSeries::default();
        let builds = std::cell::Cell::new(0);
        let build = || {
            builds.set(builds.get() + 1);
            BusLane::from_logic_lanes("bus1".to_owned(), &[])
        };
        for window in 0..20_u64 {
            let _ = derived.bus_lane_or(7, Some((window, window + 1)), build);
        }
        assert_eq!(derived.bus_lane_count(), 1);
        let _ = derived.bus_lane_or(7, Some((19, 20)), build);
        assert_eq!(builds.get(), 20, "the word over the window shown is kept");
    }
}
