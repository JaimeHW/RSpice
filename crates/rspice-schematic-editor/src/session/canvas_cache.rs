//! Frame-Coherent Canvas Cache
//!
//! Derived geometry the schematic canvas needs every frame: the bounds of
//! its wires for viewport culling, and what lies near a place for hover
//! hit-tests. Rebuilt lazily when the drawing's content moves on; never
//! persisted, and deliberately reset (not copied) on clone — a clone
//! rebuilds its own on first use.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use rspice_design::fast_hash::FastSet;
use rspice_design::schematic::component_display::SchematicParameterLabelVisibility;
use rspice_design::schematic::net_label::Junction;
use rspice_design::schematic::wire::Wire;
use rspice_design_model::Point;
use rspice_design_model::design_management::SheetId;

use super::bins::Bins;
use crate::view::drawing::{ConductorInk, chain_conductors};

/// Which conductors a set of junction candidates was found among: the
/// active sheet and the catalog revision that records which objects it owns,
/// or `None` for a drawing with no sheet catalog.
pub type JunctionCandidateScope = Option<(Option<SheetId>, u64)>;

/// What the extent of a part follows besides the drawing: the revision of
/// the symbols it is drawn with, and which of its lettering shows.
pub type PartExtentInputs = (u64, SchematicParameterLabelVisibility);

/// Cached per-frame canvas geometry, valid for one content of the drawing.
#[derive(Debug, Default)]
pub struct CanvasCache {
    /// The stamp of the content this cache was built for; `None` = never
    /// built.
    stamp: Option<u64>,

    /// The wires, for viewport culling and for what lies near a place.
    pub(crate) wires: Bins,

    /// The parts, with what their extents were taken from. This and the two
    /// lists below are binned when first asked for: a drawing no pointer is
    /// over needs none of them.
    parts: Mutex<Option<(PartExtentInputs, Arc<Bins>)>>,
    labels: OnceLock<Bins>,
    probes: OnceLock<Bins>,

    /// Junction marker positions.
    pub junctions: FastSet<Point>,

    /// Where the Junction tool may place a junction: crossings of the active
    /// sheet's conductors, found once per content and sheet scope rather
    /// than once per hover frame. Behind a lock because the canvas reads the
    /// cache through a shared borrow.
    junction_candidates: Mutex<Option<(JunctionCandidateScope, Arc<Vec<Point>>)>>,

    /// The conductor chains last painted, with what they were chained from.
    conductor_chains: Mutex<Option<HeldConductorChains>>,
}

/// One frame's conductors to paint: per ink, in paint order, the indices of
/// the visible wires drawn in it.
pub type ConductorGroups = Vec<(ConductorInk, Vec<usize>)>;

/// Each ink's chained conductor paths, in paint order.
pub type ConductorChains = Arc<Vec<(ConductorInk, Vec<Vec<Point>>)>>;

/// Chains and everything they were chained from: the grouping, and every
/// grouped wire's points by content, so a wire moved without a topology
/// bump still chains afresh.
#[derive(Debug)]
struct HeldConductorChains {
    groups: ConductorGroups,
    lengths: Vec<usize>,
    points: Vec<Point>,
    chains: ConductorChains,
}

/// The points of the wires `indices` names, in order; a missing wire has
/// none.
fn wire_points<'a>(
    wires: &'a [Wire],
    indices: &'a [usize],
) -> impl Iterator<Item = &'a [Point]> + 'a {
    indices.iter().map(|index| {
        wires
            .get(*index)
            .map_or(&[][..], |wire| wire.points.as_slice())
    })
}

impl HeldConductorChains {
    /// Whether `groups` over `wires` is what these chains were built from.
    fn chained_from(&self, wires: &[Wire], groups: &ConductorGroups) -> bool {
        if self.groups != *groups {
            return false;
        }
        let mut lengths = self.lengths.iter();
        let mut points = self.points.as_slice();
        for wire in groups
            .iter()
            .flat_map(|(_, indices)| wire_points(wires, indices))
        {
            if lengths.next() != Some(&wire.len()) || !points.starts_with(wire) {
                return false;
            }
            points = &points[wire.len()..];
        }
        true
    }
}

impl Clone for CanvasCache {
    /// Cloning a schematic must not copy derived caches.
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl CanvasCache {
    /// The cache, if it was built for the content `stamp` names; `None` means
    /// callers must fall back to scanning live data.
    pub fn fresh(&self, stamp: u64) -> Option<&Self> {
        (self.stamp == Some(stamp)).then_some(self)
    }

    pub(super) fn rebuild(&mut self, wires: &[Wire], junctions: &[Junction], stamp: u64) {
        let extent = |wire: &Wire| {
            let mut min = Point::new(i32::MAX, i32::MAX);
            let mut max = Point::new(i32::MIN, i32::MIN);
            for point in &wire.points {
                min.x = min.x.min(point.x);
                min.y = min.y.min(point.y);
                max.x = max.x.max(point.x);
                max.y = max.y.max(point.y);
            }
            if let Some(bridge) = wire.drawn_bridge() {
                let ([low_x, low_y], [high_x, high_y]) = bridge.stroke_bounds();
                let first = wire.points[0];
                min.x = min.x.min(first.x + low_x.floor() as i32);
                min.y = min.y.min(first.y + low_y.floor() as i32);
                max.x = max.x.max(first.x + high_x.ceil() as i32);
                max.y = max.y.max(first.y + high_y.ceil() as i32);
            }
            (min, max)
        };
        *self = Self {
            stamp: Some(stamp),
            wires: wires.iter().map(extent).collect(),
            junctions: junctions.iter().map(|junction| junction.pos).collect(),
            ..Self::default()
        };
    }

    /// Each wire's bounds as (min, max), parallel to the schematic's wire
    /// list.
    pub fn wire_bounds(&self) -> &[(Point, Point)] {
        self.wires.bounds()
    }

    /// Wire-list indices, in list order, whose bounds may intersect a world
    /// rectangle.
    pub fn wire_indices_in_world_rect(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> Vec<usize> {
        let place = |x: f32, y: f32| Point::new(x.floor() as i32, y.floor() as i32);
        self.wires
            .near(place(x0.min(x1), y0.min(y1)), place(x0.max(x1), y0.max(y1)))
    }

    /// The junction candidates found among the conductors of `scope`, found
    /// by `find` only if none are held for exactly that scope.
    pub fn junction_candidates(
        &self,
        scope: JunctionCandidateScope,
        find: impl FnOnce() -> Vec<Point>,
    ) -> Arc<Vec<Point>> {
        let mut held = self
            .junction_candidates
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((held_scope, candidates)) = held.as_ref()
            && *held_scope == scope
        {
            return Arc::clone(candidates);
        }
        let candidates = Arc::new(find());
        *held = Some((scope, Arc::clone(&candidates)));
        candidates
    }

    /// The chained paths of `groups` over `wires`: the held ones when the
    /// grouping and every grouped wire's points are what they were chained
    /// from, else chained afresh and held. A steady frame then only compares;
    /// chaining copies every wire and indexes every end.
    pub fn conductor_chains(&self, wires: &[Wire], groups: ConductorGroups) -> ConductorChains {
        let mut held = self
            .conductor_chains
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(held) = held.as_ref()
            && held.chained_from(wires, &groups)
        {
            return Arc::clone(&held.chains);
        }
        let grouped = || {
            groups
                .iter()
                .flat_map(|(_, indices)| wire_points(wires, indices))
        };
        let chains: ConductorChains = Arc::new(
            groups
                .iter()
                .map(|(ink, indices)| (*ink, chain_conductors(wire_points(wires, indices))))
                .collect(),
        );
        *held = Some(HeldConductorChains {
            lengths: grouped().map(<[Point]>::len).collect(),
            points: grouped().flatten().copied().collect(),
            groups,
            chains: Arc::clone(&chains),
        });
        chains
    }

    /// Wire-list candidates for an exact authored grid point, in list order.
    pub fn wire_indices_at_point(&self, point: Point) -> Vec<usize> {
        self.wires.near(point, point)
    }

    /// The bins of the parts: the held ones while their extents were taken
    /// from `inputs`, else those `bin` makes, which are then held.
    pub(crate) fn part_bins(
        &self,
        inputs: PartExtentInputs,
        bin: impl FnOnce() -> Bins,
    ) -> Arc<Bins> {
        let mut held = self.parts.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((held_inputs, bins)) = held.as_ref()
            && *held_inputs == inputs
        {
            return Arc::clone(bins);
        }
        let bins = Arc::new(bin());
        *held = Some((inputs, Arc::clone(&bins)));
        bins
    }

    /// The bins of the net labels, made by `bin` when first asked for.
    pub(crate) fn label_bins(&self, bin: impl FnOnce() -> Bins) -> &Bins {
        self.labels.get_or_init(bin)
    }

    /// The bins of the probes, made by `bin` when first asked for.
    pub(crate) fn probe_bins(&self, bin: impl FnOnce() -> Bins) -> &Bins {
        self.probes.get_or_init(bin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corner_wires() -> Vec<Wire> {
        vec![
            Wire::new(1, vec![Point::new(0, 0), Point::new(40, 0)]),
            Wire::new(2, vec![Point::new(40, 0), Point::new(40, 40)]),
            Wire::new(3, vec![Point::new(0, 80), Point::new(40, 80)]),
        ]
    }

    fn chained_afresh(
        wires: &[Wire],
        groups: &ConductorGroups,
    ) -> Vec<(ConductorInk, Vec<Vec<Point>>)> {
        groups
            .iter()
            .map(|(ink, indices)| (*ink, chain_conductors(wire_points(wires, indices))))
            .collect()
    }

    /// The parts' bins are held while the symbols and the lettering they were
    /// taken from stand, and made again when either changes.
    #[test]
    fn held_part_bins_follow_the_symbols_and_the_lettering() {
        use SchematicParameterLabelVisibility::{Hidden, NamesAndValues};
        let cache = CanvasCache::default();
        let bin = |x: i32| {
            move || {
                [(Point::new(x, 0), Point::new(x + 10, 10))]
                    .into_iter()
                    .collect()
            }
        };
        let left = |inputs, x| cache.part_bins(inputs, bin(x)).bounds()[0].0.x;
        assert_eq!(left((1, NamesAndValues), 1), 1);
        assert_eq!(left((1, NamesAndValues), 2), 1, "nothing changed");
        assert_eq!(left((2, NamesAndValues), 3), 3, "the symbols did");
        assert_eq!(left((2, Hidden), 4), 4, "the lettering did");
    }

    /// The held chains are reused for the same grouping over the same
    /// wires, and chained afresh when the grouping changes (an ink, a wire
    /// added, dropped or reordered) or when a grouped wire's points change
    /// with the grouping unchanged, which no topology counter has to report.
    #[test]
    fn held_conductor_chains_follow_their_grouping_and_wires() {
        type Inputs = (Vec<Wire>, ConductorGroups);
        let base: Inputs = (
            corner_wires(),
            vec![
                (ConductorInk::Plain, vec![0, 1]),
                (ConductorInk::Selected, vec![2]),
            ],
        );
        type Change = (&'static str, fn(&mut Inputs));
        let changes: [Change; 6] = [
            ("ink", |inputs| inputs.1[1].0 = ConductorInk::Highlighted),
            ("wire added", |inputs| inputs.1[1].1.insert(0, 1)),
            ("wire dropped", |inputs| inputs.1[0].1.truncate(1)),
            ("order", |inputs| inputs.1[0].1.reverse()),
            ("a point moved", |inputs| {
                inputs.0[1].points[1] = Point::new(80, 40)
            }),
            ("a vertex added", |inputs| {
                inputs.0[0].points.insert(1, Point::new(20, 0));
            }),
        ];
        for (input, change) in changes {
            let cache = CanvasCache::default();
            let held = cache.conductor_chains(&base.0, base.1.clone());
            assert!(Arc::ptr_eq(
                &held,
                &cache.conductor_chains(&base.0, base.1.clone())
            ));
            let mut changed = base.clone();
            change(&mut changed);
            let fresh = cache.conductor_chains(&changed.0, changed.1.clone());
            assert!(!Arc::ptr_eq(&held, &fresh), "{input}: chained afresh");
            assert_eq!(*fresh, chained_afresh(&changed.0, &changed.1), "{input}");
        }

        // A rebuild for a new topology drops what was held.
        let mut cache = CanvasCache::default();
        let held = cache.conductor_chains(&base.0, base.1.clone());
        cache.rebuild(&base.0, &[], 2);
        assert!(!Arc::ptr_eq(
            &held,
            &cache.conductor_chains(&base.0, base.1.clone())
        ));
    }
}
