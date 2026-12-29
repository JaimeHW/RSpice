//! Operating-point badges (design D1 section 8): plain text in `info` over a
//! knockout of the canvas, placed in world space beside what each one
//! annotates and decluttered greedily by priority, so a badge covers nothing
//! the canvas draws, stands where it can only be read as its own subject's,
//! and the kept set does not change as the view pans. A net's badge with no
//! room beside its net stands in the nearest free room and draws a thin
//! leader to it that crosses no text.

use super::super::{
    design_notes,
    design_view::DesignView,
    drawing::{ProbeVisualStatus, probe_flag_name},
    instance_text, net_labels,
    symbol_context::SchematicSymbolContext,
    viewport::Viewport,
};
use egui::{Painter, Pos2, Rect, Vec2};
use rspice_design::schematic::{
    component::Component,
    design_note::{DesignNote, DesignNoteKind},
    drawing_metrics::{BUS_WIDTH_WORLD, JUNCTION_RADIUS_WORLD, WIRE_WIDTH_WORLD},
    label_layout::{self, LayoutRect},
    net_label::NetLabel,
    probe::SchematicProbe,
    wire::Wire,
};
use rspice_design_model::Point;
use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::{Arc, Mutex, PoisonError};

/// What a badge annotates.
#[derive(Debug, Clone, PartialEq)]
pub enum BadgeSubject {
    /// A net at its representative point, with the net label on the active
    /// sheet that names it, if any, and the wires it owns there. A named
    /// net's value sits by its own name; anywhere else a badge names its
    /// net, and it may stand along any of the net's wires.
    Net {
        anchor: Point,
        label: Option<u64>,
        wires: Vec<u64>,
    },
    /// A device, by instance: its quantities form one block.
    Device { component: u64 },
}

/// One badge the host resolved from a run.
#[derive(Debug, Clone, PartialEq)]
pub struct OperatingPointCanvasAnnotation {
    pub subject: BadgeSubject,
    /// One line per quantity, in the host's order; at most four are drawn.
    pub lines: Vec<String>,
    /// Declutter priority: 0 for the selection or the hovered net or device
    /// (never dropped), 1 for nets with an authored name, 2 for device
    /// blocks, 3 for unnamed nets.
    pub class: u8,
    /// The stable order within a class: the net name, then the refdes.
    pub key: String,
    /// The selected device's current, lettered in Mono Medium.
    pub selected_current: bool,
}

/// Badge text in world units, under a 13-pt ceiling.
const BADGE_WORLD: f32 = 9.0;
const BADGE_CEILING_PT: f32 = 13.0;
const MAX_LINES: usize = 4;
/// The knockout stands this far outside the text, in points.
const KNOCKOUT_OUTSET: Vec2 = Vec2::new(1.5, 0.5);
const KNOCKOUT_ALPHA: f32 = 0.80;
/// How far a badge the drawing has moved on from fades toward the canvas.
const STALE_FADE: f32 = 0.5;
/// A candidate is rejected when it comes this close to anything, in points.
const CLEARANCE_PT: f32 = 2.0;
/// Gaps between a badge and its subject, in world units.
const LABEL_GAP_WU: f32 = 3.0;
const CORNER_OFFSET_WU: f32 = 4.0;
const BODY_GAP_WU: f32 = 4.0;
/// A net's badge within this gap of the net's wires, anchor or label reads
/// as that net's; one standing farther draws a leader to the net, in world
/// units. Every spot a net's badge is first offered lies within it.
const NEAR_RING_WU: f32 = 6.0;
/// How far a net's badge looks for a clear spot past the ones it is first
/// offered before it looks farther, in the badge's own heights.
const WIDE_REACH_HEIGHTS: f32 = 6.0;
/// A leader may pass this close inside a text's box, in world units: a
/// net label's box reaches down to the wire a leader ends on.
pub(super) const LEADER_TEXT_INSET_WU: f32 = 1.0;
/// How far a wire and a bus reach either side of their centrelines, in
/// world units.
const WIRE_REACH_WU: f32 = WIRE_WIDTH_WORLD * 0.5;
const BUS_REACH_WU: f32 = BUS_WIDTH_WORLD * 0.5;
/// How far a probe's dot and stem reach either side of the stem, in world
/// units: the dot's radius.
const PROBE_DOT_REACH_WU: f32 = 2.5;
/// A named net's first candidates stand by its label (after it, before it,
/// above it, under it) and letter its value alone; the rest name the net,
/// so none of them stands beside the label.
const BESIDE_LABEL_SPOTS: usize = 4;

/// Whose geometry an obstacle is. A badge may stand against its own
/// subject's, closer than the clearance, but never on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ObstacleOwner {
    Label(u64),
    Instance(u64),
    Wire(u64),
}

/// What an obstacle covers, in world units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ObstacleShape {
    /// A box: a body, a text.
    Box(Rect),
    /// A stroke from one point to another, reaching `half_width` either side.
    Stroke {
        from: Pos2,
        to: Pos2,
        half_width: f32,
    },
}

impl ObstacleShape {
    /// The box the shape stands in.
    pub fn bounds(&self) -> Rect {
        match *self {
            Self::Box(rect) => rect,
            Self::Stroke {
                from,
                to,
                half_width,
            } => Rect::from_two_pos(from, to).expand(half_width),
        }
    }

    /// Whether the shape meets `rect` at any point, or, when `strict`, over
    /// some area: a badge may abut its own subject's box. A stroke's reach
    /// is no edge to abut.
    pub(super) fn meets(&self, rect: Rect, strict: bool) -> bool {
        match *self {
            Self::Box(own) if strict => {
                own.min.x < rect.max.x
                    && rect.min.x < own.max.x
                    && own.min.y < rect.max.y
                    && rect.min.y < own.max.y
            }
            Self::Box(own) => own.intersects(rect),
            Self::Stroke {
                from,
                to,
                half_width,
            } => segment_meets(from, to, rect.expand(half_width)),
        }
    }

    /// How far the shape stands from `rect`, 0 where they meet: a stroke is
    /// measured to its centreline, as a net's own wires are.
    fn distance(&self, rect: Rect) -> f32 {
        match *self {
            Self::Box(own) => box_gap(own, rect),
            Self::Stroke { from, to, .. } => segment_distance(rect, from, to),
        }
    }

    /// How much of `rect` the shape covers, to rank spots that are all
    /// blocked.
    pub(super) fn covered(&self, rect: Rect) -> f32 {
        let shared = self.bounds().intersect(rect);
        if shared.is_positive() && self.meets(rect, false) {
            shared.area()
        } else {
            0.0
        }
    }
}

/// The gap between two boxes, 0 where they meet.
fn box_gap(one: Rect, other: Rect) -> f32 {
    let gap = |low: f32, high: f32| low.max(high).max(0.0);
    Vec2::new(
        gap(one.min.x - other.max.x, other.min.x - one.max.x),
        gap(one.min.y - other.max.y, other.min.y - one.max.y),
    )
    .length()
}

/// Whether the segment from `from` to `to` meets `rect`: the segment
/// clipped to the box (Liang and Barsky) is not empty.
pub(super) fn segment_meets(from: Pos2, to: Pos2, rect: Rect) -> bool {
    let delta = to - from;
    let (mut enter, mut leave) = (0.0_f32, 1.0_f32);
    for (toward, room) in [
        (-delta.x, from.x - rect.min.x),
        (delta.x, rect.max.x - from.x),
        (-delta.y, from.y - rect.min.y),
        (delta.y, rect.max.y - from.y),
    ] {
        if toward == 0.0 {
            if room < 0.0 {
                return false;
            }
        } else if toward < 0.0 {
            enter = enter.max(room / toward);
        } else {
            leave = leave.min(room / toward);
        }
    }
    enter <= leave
}

/// Something a badge must not cover, in world units, and whether it is a
/// text (a label, a name or value, a note, a probe's tag), which no leader
/// may cross either.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Obstacle {
    pub owner: Option<ObstacleOwner>,
    pub shape: ObstacleShape,
    pub text: bool,
}

/// One badge to place: its priority, stable key, candidate rects in order
/// of preference, its subject's own geometry, which it may stand against
/// but not on, and, for a net's badge, the net it is tied to.
#[derive(Debug, Clone, PartialEq)]
pub struct BadgeLayoutInput {
    pub class: u8,
    pub key: String,
    pub candidates: Vec<Rect>,
    pub own: Vec<ObstacleOwner>,
    pub tether: Option<Tether>,
    /// Whether its first [`BESIDE_LABEL_SPOTS`] candidates stand by its
    /// net's label, the first continuing the label's line of text, as a
    /// named net's do.
    pub by_label: bool,
}

/// The net a net's badge belongs to, in world units, and the badge's size
/// at a spot away from the net's label. A tied badge is never dropped:
/// with no clear candidate it takes the nearest clear spot, drawing a
/// leader to the net when that spot stands past the near ring.
#[derive(Debug, Clone, PartialEq)]
pub struct Tether {
    pub anchor: Pos2,
    /// The net's wire segments on the sheet.
    pub wires: Vec<(Pos2, Pos2)>,
    /// The bounds of the label that names the net there.
    pub label: Option<Rect>,
    pub size: Vec2,
}

impl Tether {
    /// How far `rect` stands from the net: its wires, anchor and label.
    fn distance(&self, rect: Rect) -> f32 {
        let label = self
            .label
            .map_or(f32::INFINITY, |label| box_gap(label, rect));
        self.wires
            .iter()
            .map(|&(from, to)| segment_distance(rect, from, to))
            .fold(rect.distance_to_pos(self.anchor).min(label), f32::min)
    }

    /// The spots of the tied badge's size whose gap to the net is past
    /// `inner` and within `outer`, nearest the net first: a lattice around
    /// the anchor and the label, `scale` badge heights across and half that
    /// down. Of spots equally near, the one after or under comes first.
    fn spots(&self, inner: f32, outer: f32, scale: f32) -> Vec<Rect> {
        let size = self.size;
        if !(size.x > 0.0 && size.y > 0.0 && size.is_finite()) {
            return Vec::new();
        }
        let step = Vec2::new(size.y, size.y * 0.5) * scale;
        let columns = ((outer + size.x * 0.5) / step.x).ceil() as i32;
        let rows = ((outer + size.y * 0.5) / step.y).ceil() as i32;
        // 0, 1, -1, 2, -2, ...: after and under before before and over.
        let outward =
            |count: i32| (0..=count).flat_map(|at| if at == 0 { vec![0] } else { vec![at, -at] });
        let mut spots: Vec<(f32, Rect)> = Vec::new();
        for centre in std::iter::once(self.anchor).chain(self.label.map(|label| label.center())) {
            for row in outward(rows) {
                for column in outward(columns) {
                    let rect = Rect::from_center_size(
                        centre + Vec2::new(column as f32 * step.x, row as f32 * step.y),
                        size,
                    );
                    let distance = self.distance(rect);
                    if distance > inner && distance <= outer {
                        spots.push((distance, rect));
                    }
                }
            }
        }
        spots.sort_by(|left, right| left.0.total_cmp(&right.0));
        spots.into_iter().map(|(_, rect)| rect).collect()
    }

    /// How far from the net a spot of the badge's size can stand and still
    /// meet `extent`, the drawing's bounds: past it every spot is free.
    fn farthest(&self, extent: Rect) -> f32 {
        if !extent.is_finite() || extent.is_negative() {
            return 0.0;
        }
        [
            extent.left_top(),
            extent.right_top(),
            extent.left_bottom(),
            extent.right_bottom(),
        ]
        .into_iter()
        .map(|corner| corner.distance(self.anchor))
        .fold(0.0, f32::max)
            + self.size.length()
    }

    /// The leader from a badge at `rect` to the net, when the badge stands
    /// past the near ring: from the badge's edge to the point of the net's
    /// wires or anchor nearest the badge's middle.
    fn leader(&self, rect: Rect) -> Option<(Pos2, Pos2)> {
        self.leader_where(rect, |_, _| true).flatten()
    }

    /// [`Self::leader`], to the nearest point of the net a line `clear`
    /// lets through reaches: `Some(None)` within the near ring, where no
    /// leader is drawn, and `None` when every line to the net is blocked.
    fn leader_where(
        &self,
        rect: Rect,
        clear: impl Fn(Pos2, Pos2) -> bool,
    ) -> Option<Option<(Pos2, Pos2)>> {
        if self.distance(rect) <= NEAR_RING_WU {
            return Some(None);
        }
        let middle = rect.center();
        let mut ends: Vec<Pos2> = std::iter::once(self.anchor)
            .chain(
                self.wires
                    .iter()
                    .map(|&(from, to)| nearest_on_segment(middle, from, to)),
            )
            .collect();
        ends.sort_by(|left, right| {
            left.distance_sq(middle)
                .total_cmp(&right.distance_sq(middle))
        });
        ends.into_iter()
            .map(|to| (rect.clamp(to), to))
            .find(|&(from, to)| clear(from, to))
            .map(Some)
    }
}

/// The point of the segment from `from` to `to` nearest `point`.
fn nearest_on_segment(point: Pos2, from: Pos2, to: Pos2) -> Pos2 {
    let along = to - from;
    let length_sq = along.length_sq();
    if length_sq <= f32::EPSILON {
        return from;
    }
    let t = ((point - from).dot(along) / length_sq).clamp(0.0, 1.0);
    from + along * t
}

/// How far `rect` stands from the segment from `from` to `to`: none where
/// they meet, else the least of the segment's ends to the box and the
/// box's corners to the segment.
fn segment_distance(rect: Rect, from: Pos2, to: Pos2) -> f32 {
    if segment_meets(from, to, rect) {
        return 0.0;
    }
    [
        rect.left_top(),
        rect.right_top(),
        rect.left_bottom(),
        rect.right_bottom(),
    ]
    .into_iter()
    .map(|corner| corner.distance(nearest_on_segment(corner, from, to)))
    .fold(
        rect.distance_to_pos(from).min(rect.distance_to_pos(to)),
        f32::min,
    )
}

/// Where a badge landed: the index of its input, which of its candidates
/// (one past the last for a spot found farther out), its rect, and the
/// leader it draws to its net from its edge, if it stands past the near
/// ring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlacedBadge {
    pub index: usize,
    pub candidate: usize,
    pub rect: Rect,
    pub leader: Option<(Pos2, Pos2)>,
}

/// Rects bucketed by a uniform grid, so a candidate is tested against what
/// stands near it rather than against everything on the sheet. A rect is
/// listed in every cell it reaches, so a query may meet it more than once.
pub(super) struct Grid {
    cell: f32,
    buckets: HashMap<(i32, i32), Vec<usize>>,
}

impl Grid {
    pub(super) fn new(cell: f32) -> Self {
        Self {
            cell,
            buckets: HashMap::new(),
        }
    }

    fn span(&self, rect: Rect) -> (RangeInclusive<i32>, RangeInclusive<i32>) {
        let at = |value: f32| (value / self.cell).floor() as i32;
        (
            at(rect.min.x)..=at(rect.max.x),
            at(rect.min.y)..=at(rect.max.y),
        )
    }

    /// List `index` under `rect`; a rect that is not finite stands nowhere.
    pub(super) fn insert(&mut self, rect: Rect, index: usize) {
        if !rect.is_finite() {
            return;
        }
        let (columns, rows) = self.span(rect);
        for row in rows {
            for column in columns.clone() {
                self.buckets.entry((column, row)).or_default().push(index);
            }
        }
    }

    /// Everything listed in the cells `rect` reaches (a finite rect).
    pub(super) fn near(&self, rect: Rect) -> impl Iterator<Item = usize> + '_ {
        let (columns, rows) = self.span(rect);
        rows.flat_map(move |row| columns.clone().map(move |column| (column, row)))
            .filter_map(|cell| self.buckets.get(&cell))
            .flatten()
            .copied()
    }
}

/// A grid cell as wide as the middle obstacle is long, so most obstacles
/// stand in a cell or two and a spot meets a handful of them.
pub(super) fn grid_cell(obstacles: &[Obstacle]) -> f32 {
    let mut extents: Vec<f32> = obstacles
        .iter()
        .map(|obstacle| {
            let bounds = obstacle.shape.bounds();
            bounds.width().max(bounds.height())
        })
        .filter(|extent| extent.is_finite())
        .collect();
    if extents.is_empty() {
        return 1.0;
    }
    let middle = extents.len() / 2;
    let (_, median, _) = extents.select_nth_unstable_by(middle, f32::total_cmp);
    // One world unit is the drawing's own resolution: no cell is finer.
    median.max(1.0)
}

/// Place badges greedily: by class, then key, each takes its first
/// candidate that, grown by `clearance`, meets no obstacle and no badge
/// already placed, and that does not lie on its own subject's geometry. A
/// spot that continues its label's line grows only along the line: above
/// and below, it stands as near its neighbours as the label's lettering
/// does, so only what it would cover refuses it. A spot by a label reads as
/// that label's only when its own net is clearly the nearest, nearer by the
/// clearance than any other net's wire or label; one that names the net
/// never stands beside the label, which already names it. A
/// tied badge (a net's) with no clear candidate takes the nearest clear
/// spot, looking twice as far each time out to the drawing's edge, with a
/// leader to its net past the near ring; a spot whose every leader would
/// cross a text or a placed badge is not clear. A badge still without a
/// spot is dropped only if it is untied (a device's) and of class 1 to 3. Any
/// other takes the candidate that overlaps least, of those in `view` for a
/// class-0 badge, and draws over what it covers; it covers its own subject's
/// lettering only when every candidate does.
pub fn layout_badges(
    badges: &[BadgeLayoutInput],
    obstacles: &[Obstacle],
    clearance: f32,
    view: Rect,
) -> Vec<PlacedBadge> {
    layout_badges_reading_view(badges, obstacles, clearance, view).0
}

/// [`layout_badges`], and whether its outcome read `view` at all: only a
/// class-0 badge with no clear candidate consults it, and whether a
/// candidate is clear does not depend on the view.
fn layout_badges_reading_view(
    badges: &[BadgeLayoutInput],
    obstacles: &[Obstacle],
    clearance: f32,
    view: Rect,
) -> (Vec<PlacedBadge>, bool) {
    let mut read_view = false;
    let mut order: Vec<usize> = (0..badges.len()).collect();
    order.sort_by(|&left, &right| {
        (badges[left].class, &badges[left].key, left).cmp(&(
            badges[right].class,
            &badges[right].key,
            right,
        ))
    });
    let cell = grid_cell(obstacles);
    let mut fixed = Grid::new(cell);
    let mut extent = Rect::NOTHING;
    for (index, obstacle) in obstacles.iter().enumerate() {
        let bounds = obstacle.shape.bounds();
        fixed.insert(bounds, index);
        if bounds.is_finite() {
            extent = extent.union(bounds);
        }
    }
    let mut taken = Grid::new(cell);
    let mut placed: Vec<PlacedBadge> = Vec::new();
    for index in order {
        let badge = &badges[index];
        let mut own = badge.own.clone();
        own.sort_unstable();
        let is_own = |owner: Option<ObstacleOwner>| {
            owner.is_some_and(|owner| own.binary_search(&owner).is_ok())
        };
        // Its own subject blocks a spot only by lying under it; anything
        // else blocks it by coming within the clearance.
        let blocks = |obstacle: &Obstacle, rect: Rect, grown: Rect| {
            if is_own(obstacle.owner) {
                obstacle.shape.meets(rect, true)
            } else {
                obstacle.shape.meets(grown, false)
            }
        };
        let clear_grown = |rect: Rect, grown: Rect| {
            grown.is_finite()
                && !fixed
                    .near(grown)
                    .any(|at| blocks(&obstacles[at], rect, grown))
                && !taken
                    .near(grown)
                    .any(|at| placed[at].rect.intersects(grown))
        };
        let clear = |rect: Rect| clear_grown(rect, rect.expand(clearance));
        let clear_at = |candidate: usize, rect: Rect| {
            if candidate == 0 && badge.by_label {
                clear_grown(rect, rect.expand2(Vec2::new(clearance, 0.0)))
            } else {
                clear(rect)
            }
        };
        // Whether a spot by the label stands nearer its own net than any
        // other net's wire, wire end or label, by the clearance. The spot
        // after the label continues the label's line, so another net's wire
        // or label that runs as near the label as it runs past the spot is
        // the label's neighbour too, and leaves the spot the label's.
        let own_nearest = |candidate: usize, rect: Rect| {
            let Some(tether) = badge.tether.as_ref() else {
                return true;
            };
            let reach = tether.distance(rect) + clearance;
            let in_line = candidate == 0;
            !fixed.near(rect.expand(reach)).any(|at| {
                let obstacle = &obstacles[at];
                let gap = obstacle.shape.distance(rect);
                matches!(
                    obstacle.owner,
                    Some(ObstacleOwner::Label(_) | ObstacleOwner::Wire(_))
                ) && !is_own(obstacle.owner)
                    && gap < reach
                    && !(in_line
                        && tether
                            .label
                            .is_some_and(|label| obstacle.shape.distance(label) <= gap + clearance))
            })
        };
        // Whether a spot that names the net stands beside its label.
        let beside_label = |rect: Rect| {
            badge.by_label
                && badge
                    .tether
                    .as_ref()
                    .and_then(|tether| tether.label)
                    .is_some_and(|label| box_gap(label, rect) <= NEAR_RING_WU)
        };
        let reads_as_its_own = |candidate: usize, rect: Rect| {
            if badge.by_label && candidate < BESIDE_LABEL_SPOTS {
                own_nearest(candidate, rect)
            } else {
                !beside_label(rect)
            }
        };
        // A leader crosses no text and no badge already placed.
        let line_clear = |from: Pos2, to: Pos2| {
            let reach = Rect::from_two_pos(from, to);
            !fixed.near(reach).any(|at| {
                let obstacle = &obstacles[at];
                obstacle.text
                    && segment_meets(
                        from,
                        to,
                        obstacle.shape.bounds().shrink(LEADER_TEXT_INSET_WU),
                    )
            }) && !taken
                .near(reach)
                .any(|at| segment_meets(from, to, placed[at].rect))
        };
        let led = |rect: Rect| match badge.tether.as_ref() {
            Some(tether) => tether.leader_where(rect, line_clear),
            None => Some(None),
        };
        let chosen = badge
            .candidates
            .iter()
            .copied()
            .enumerate()
            .filter(|&(candidate, rect)| {
                clear_at(candidate, rect) && reads_as_its_own(candidate, rect)
            })
            .find_map(|(candidate, rect)| Some((candidate, rect, led(rect)?)))
            .or_else(|| {
                let farther = badge.candidates.len();
                let tether = badge.tether.as_ref()?;
                let farthest = tether.farthest(extent);
                let (mut inner, mut outer, mut scale) =
                    (-1.0, WIDE_REACH_HEIGHTS * tether.size.y, 1.0);
                loop {
                    let found = tether
                        .spots(inner, outer, scale)
                        .into_iter()
                        .filter(|&rect| clear(rect) && reads_as_its_own(farther, rect))
                        .find_map(|rect| Some((farther, rect, led(rect)?)));
                    if found.is_some() || !(outer > 0.0 && outer < farthest) {
                        break found;
                    }
                    (inner, outer, scale) = (outer, outer * 2.0, scale * 2.0);
                }
            });
        let chosen = chosen.or_else(|| {
            let overlap = |rect: Rect| -> f32 {
                let grown = rect.expand(clearance);
                let fixed: f32 = obstacles
                    .iter()
                    .map(|obstacle| {
                        if is_own(obstacle.owner) {
                            obstacle.shape.covered(rect)
                        } else {
                            obstacle.shape.covered(grown)
                        }
                    })
                    .sum();
                let taken: f32 = placed
                    .iter()
                    .map(|placed| ObstacleShape::Box(placed.rect).covered(grown))
                    .sum();
                fixed + taken
            };
            // Whether a spot covers its own subject's lettering: the badge
            // must not hide which part or net it is for.
            let on_own_text = |rect: Rect| {
                obstacles.iter().any(|obstacle| {
                    obstacle.text && is_own(obstacle.owner) && obstacle.shape.meets(rect, true)
                })
            };
            let least = |in_view: bool| {
                badge
                    .candidates
                    .iter()
                    .copied()
                    .enumerate()
                    .filter(|&(candidate, rect)| {
                        (!in_view || rect.intersects(view)) && reads_as_its_own(candidate, rect)
                    })
                    .min_by(|(_, left), (_, right)| {
                        on_own_text(*left)
                            .cmp(&on_own_text(*right))
                            .then_with(|| overlap(*left).total_cmp(&overlap(*right)))
                    })
                    .or_else(|| badge.candidates.first().map(|rect| (0, *rect)))
                    .map(|(candidate, rect)| {
                        let leader = badge.tether.as_ref().and_then(|tether| tether.leader(rect));
                        (candidate, rect, leader)
                    })
            };
            if badge.class == 0 {
                read_view = true;
                least(true)
            } else if badge.tether.is_some() {
                least(false)
            } else {
                None
            }
        });
        if let Some((candidate, rect, leader)) = chosen {
            taken.insert(rect, placed.len());
            placed.push(PlacedBadge {
                index,
                candidate,
                rect,
                leader,
            });
        }
    }
    (placed, read_view)
}

/// Everything [`layout_badges`] reads, held by content: a badge list, an
/// obstacle or a clearance that differs in any way is a different layout.
/// The view is held only when the layout read it.
#[derive(Debug, Clone, PartialEq)]
struct BadgeLayoutKey {
    badges: Vec<BadgeLayoutInput>,
    obstacles: Vec<Obstacle>,
    clearance: f32,
    view: Option<Rect>,
}

/// The last badge layout and what it was placed from, so a steady frame
/// reuses it. Placing tests every candidate against what stands near it;
/// recognising the same inputs is linear.
///
/// Behind a lock because the canvas paints through shared borrows. A clone
/// holds nothing, so a copied session never paints another's layout.
#[derive(Debug, Default)]
pub struct BadgeLayoutMemo {
    held: Mutex<Option<(BadgeLayoutKey, Arc<Vec<PlacedBadge>>)>>,
}

impl Clone for BadgeLayoutMemo {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl BadgeLayoutMemo {
    /// The layout of these inputs: the held one if they are the inputs it
    /// was placed from, else placed afresh and held.
    pub fn layout(
        &self,
        badges: Vec<BadgeLayoutInput>,
        obstacles: Vec<Obstacle>,
        clearance: f32,
        view: Rect,
    ) -> Arc<Vec<PlacedBadge>> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((key, placed)) = held.as_ref()
            && key.clearance == clearance
            && key.view.is_none_or(|held_view| held_view == view)
            && key.badges == badges
            && key.obstacles == obstacles
        {
            return Arc::clone(placed);
        }
        let (placed, read_view) = layout_badges_reading_view(&badges, &obstacles, clearance, view);
        let placed = Arc::new(placed);
        let key = BadgeLayoutKey {
            badges,
            obstacles,
            clearance,
            view: read_view.then_some(view),
        };
        *held = Some((key, Arc::clone(&placed)));
        placed
    }
}

fn world_pos(point: Point) -> Pos2 {
    Pos2::new(point.x as f32, point.y as f32)
}

fn world_rect((min, max): (Point, Point)) -> Rect {
    Rect::from_min_max(world_pos(min), world_pos(max))
}

fn layout_rect(rect: LayoutRect) -> Rect {
    Rect::from_min_max(
        Pos2::new(rect.min.x, rect.min.y),
        Pos2::new(rect.max.x, rect.max.y),
    )
}

/// The world boxes an instance's name and value take as the canvas letters
/// them.
fn lettering_boxes(
    component: &Component,
    view: &DesignView<'_>,
    symbols: &SchematicSymbolContext,
) -> Vec<Rect> {
    instance_text::lettering_boxes(component, symbols, view.parameter_labels)
        .into_iter()
        .map(layout_rect)
        .collect()
}

/// The box a note's text takes. A property display's fields are read only
/// when it is drawn, so its box is its source text's, not the widest its
/// fields could letter.
fn note_bounds(note: &DesignNote) -> Rect {
    world_rect(match note.kind {
        DesignNoteKind::PropertyDisplay => design_notes::world_bounds(note, &note.text),
        _ => design_notes::conservative_world_bounds(note),
    })
}

/// A badge's knockout in world units: as the host lettered it, and, for a
/// net with a label, with the label's name before its value, for the spots
/// away from the label where the value alone would not say which net it is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BadgeSize {
    pub lettered: Vec2,
    pub named: Option<Vec2>,
}

/// The drawing a placement reads, indexed once per placement.
struct Drawing<'a> {
    view: &'a DesignView<'a>,
    symbols: &'a SchematicSymbolContext,
    labels: HashMap<u64, &'a NetLabel>,
    wires: HashMap<u64, &'a Wire>,
    components: HashMap<u64, &'a Component>,
}

impl<'a> Drawing<'a> {
    fn new(view: &'a DesignView<'a>, symbols: &'a SchematicSymbolContext) -> Self {
        let document = view.document;
        Self {
            view,
            symbols,
            labels: document
                .net_labels
                .iter()
                .map(|label| (label.id, label))
                .collect(),
            wires: document.wires.iter().map(|wire| (wire.id, wire)).collect(),
            components: document
                .components
                .iter()
                .map(|component| (component.id, component))
                .collect(),
        }
    }
}

/// Spots along a wire segment, the label gap clear of it: above and below a
/// run, right and left of a rise, each at its start, middle and end, or at
/// its middle only where the segment is shorter than the badge.
fn along_segment(from: Point, to: Point, size: Vec2) -> Vec<Rect> {
    let (from, to) = (world_pos(from), world_pos(to));
    let at = |x: f32, y: f32| Rect::from_min_size(Pos2::new(x, y), size);
    // Where a badge `extent` long stands along a span from `low` to `high`.
    let stations = |low: f32, high: f32, extent: f32| {
        let middle = (low + high - extent) * 0.5;
        if high - low < extent + 2.0 * CORNER_OFFSET_WU {
            vec![middle]
        } else {
            vec![
                low + CORNER_OFFSET_WU,
                middle,
                high - CORNER_OFFSET_WU - extent,
            ]
        }
    };
    if from.y == to.y {
        let xs = stations(from.x.min(to.x), from.x.max(to.x), size.x);
        [from.y - LABEL_GAP_WU - size.y, from.y + LABEL_GAP_WU]
            .into_iter()
            .flat_map(|y| xs.iter().map(move |&x| at(x, y)))
            .collect()
    } else if from.x == to.x {
        let ys = stations(from.y.min(to.y), from.y.max(to.y), size.y);
        [from.x + LABEL_GAP_WU, from.x - LABEL_GAP_WU - size.x]
            .into_iter()
            .flat_map(|x| ys.iter().map(move |&y| at(x, y)))
            .collect()
    } else {
        Vec::new()
    }
}

/// The candidates for a badge of world `size` on `subject`, in order.
fn candidates(subject: &BadgeSubject, size: BadgeSize, drawing: &Drawing<'_>) -> Vec<Rect> {
    let at = |min: Pos2, size: Vec2| Rect::from_min_size(min, size);
    match subject {
        BadgeSubject::Net {
            anchor,
            label,
            wires,
        } => {
            let anchor = world_pos(*anchor);
            let mut spots = Vec::new();
            let label = label.and_then(|id| drawing.labels.get(&id));
            let away = match (label, size.named) {
                (Some(label), Some(named)) => {
                    // The label's bounds reach past a connector's tab and
                    // down to the wire it hangs from, so its text's middle
                    // is read off the text, not the bounds.
                    let bounds = world_rect(net_labels::world_bounds(label));
                    let text = label_layout::net_label_layout(label);
                    let middle = text.corner.y - text.font_size * label_layout::LINE_BOX_EM * 0.5;
                    let beside = size.lettered;
                    // Over and under the label, flush with its name's first
                    // letter, not with the point it hangs from; under it,
                    // clear of the wire it hangs from.
                    let name_left = if text.upward {
                        bounds.min.x
                    } else {
                        text.corner.x
                    };
                    spots.extend([
                        at(
                            Pos2::new(bounds.max.x + LABEL_GAP_WU, middle - beside.y * 0.5),
                            beside,
                        ),
                        at(
                            Pos2::new(
                                bounds.min.x - LABEL_GAP_WU - beside.x,
                                middle - beside.y * 0.5,
                            ),
                            beside,
                        ),
                        at(
                            Pos2::new(name_left, bounds.min.y - LABEL_GAP_WU - beside.y),
                            beside,
                        ),
                        at(Pos2::new(name_left, bounds.max.y + LABEL_GAP_WU), beside),
                    ]);
                    named
                }
                _ => size.lettered,
            };
            spots.extend([
                at(
                    Pos2::new(
                        anchor.x + CORNER_OFFSET_WU,
                        anchor.y - CORNER_OFFSET_WU - away.y,
                    ),
                    away,
                ),
                at(
                    Pos2::new(anchor.x + CORNER_OFFSET_WU, anchor.y + CORNER_OFFSET_WU),
                    away,
                ),
                at(
                    Pos2::new(
                        anchor.x - CORNER_OFFSET_WU - away.x,
                        anchor.y - CORNER_OFFSET_WU - away.y,
                    ),
                    away,
                ),
                at(
                    Pos2::new(
                        anchor.x - CORNER_OFFSET_WU - away.x,
                        anchor.y + CORNER_OFFSET_WU,
                    ),
                    away,
                ),
            ]);
            // Then along the net's own wires, nearest the anchor first: a
            // badge beside a wire reads as that wire's.
            let mut along: Vec<Rect> = wires
                .iter()
                .filter_map(|id| drawing.wires.get(id))
                .flat_map(|wire| wire.points.windows(2))
                .flat_map(|pair| along_segment(pair[0], pair[1], away))
                .collect();
            along.sort_by(|left, right| {
                left.center()
                    .distance_sq(anchor)
                    .total_cmp(&right.center().distance_sq(anchor))
            });
            spots.extend(along);
            spots
        }
        BadgeSubject::Device { component } => {
            let Some(component) = drawing.components.get(component) else {
                return Vec::new();
            };
            let size = size.lettered;
            let body = world_rect(drawing.symbols.component_bounds(component));
            let mut spots = Vec::with_capacity(9);
            // Under the instance's own name and value when they stand beside
            // the body, aligned with them.
            let texts = lettering_boxes(component, drawing.view, drawing.symbols);
            let lettering = texts
                .iter()
                .copied()
                .reduce(|left, right| left.union(right));
            if let Some(lettering) = lettering {
                if lettering.min.x >= body.max.x {
                    spots.push(at(Pos2::new(lettering.min.x, lettering.max.y), size));
                } else if lettering.max.x <= body.min.x {
                    spots.push(at(
                        Pos2::new(lettering.max.x - size.x, lettering.max.y),
                        size,
                    ));
                }
            }
            spots.extend([
                at(Pos2::new(body.max.x + BODY_GAP_WU, body.min.y), size),
                at(
                    Pos2::new(body.min.x - BODY_GAP_WU - size.x, body.min.y),
                    size,
                ),
                at(Pos2::new(body.min.x, body.max.y + BODY_GAP_WU), size),
                at(
                    Pos2::new(body.min.x, body.min.y - BODY_GAP_WU - size.y),
                    size,
                ),
            ]);
            // Then past its own name and value, on whichever side of the body
            // one takes the spot against it.
            let row = body.min.y..body.min.y + size.y;
            let column = body.min.x..body.min.x + size.x;
            let beside = texts
                .iter()
                .filter(|text| text.min.y < row.end && text.max.y > row.start);
            let along = texts
                .iter()
                .filter(|text| text.min.x < column.end && text.max.x > column.start);
            let right = beside
                .clone()
                .map(|text| text.max.x)
                .fold(body.max.x, f32::max);
            let left = beside.map(|text| text.min.x).fold(body.min.x, f32::min);
            let low = along
                .clone()
                .map(|text| text.max.y)
                .fold(body.max.y, f32::max);
            let high = along.map(|text| text.min.y).fold(body.min.y, f32::min);
            if right > body.max.x {
                spots.push(at(Pos2::new(right + BODY_GAP_WU, row.start), size));
            }
            if left < body.min.x {
                spots.push(at(Pos2::new(left - BODY_GAP_WU - size.x, row.start), size));
            }
            if low > body.max.y {
                spots.push(at(Pos2::new(column.start, low), size));
            }
            if high < body.min.y {
                spots.push(at(Pos2::new(column.start, high - size.y), size));
            }
            spots
        }
    }
}

/// Whether the subject's first candidates stand by its label: a named
/// net's, whose value stands right after its label when it can.
fn by_label(subject: &BadgeSubject, size: BadgeSize, drawing: &Drawing<'_>) -> bool {
    match subject {
        BadgeSubject::Net {
            label: Some(id), ..
        } => size.named.is_some() && drawing.labels.contains_key(id),
        _ => false,
    }
}

/// The net a net's badge is tied to; none for a device's.
fn tether(subject: &BadgeSubject, size: BadgeSize, drawing: &Drawing<'_>) -> Option<Tether> {
    let BadgeSubject::Net {
        anchor,
        label,
        wires,
    } = subject
    else {
        return None;
    };
    let label = label.and_then(|id| drawing.labels.get(&id));
    Some(Tether {
        anchor: world_pos(*anchor),
        wires: wires
            .iter()
            .filter_map(|id| drawing.wires.get(id))
            .flat_map(|wire| wire.points.windows(2))
            .map(|pair| (world_pos(pair[0]), world_pos(pair[1])))
            .collect(),
        label: label.map(|label| world_rect(net_labels::world_bounds(label))),
        size: match (label, size.named) {
            (Some(_), Some(named)) => named,
            _ => size.lettered,
        },
    })
}

/// What a badge or a probe's flag must not cover on the active sheet, in
/// world units: every net label, instance body, name and value, wire,
/// junction dot, bus, note and probe flag the canvas draws there, a flag's
/// tag lettering `flag_characters` of its probe.
pub(super) fn obstacles(
    view: &DesignView<'_>,
    symbols: &SchematicSymbolContext,
    flag_characters: &dyn Fn(&SchematicProbe) -> usize,
) -> Vec<Obstacle> {
    let document = view.document;
    let mut obstacles = Vec::new();
    let mut add = |owner: Option<ObstacleOwner>, shape: ObstacleShape, text: bool| {
        obstacles.push(Obstacle { owner, shape, text });
    };
    let stroke = |pair: &[Point], half_width: f32| ObstacleShape::Stroke {
        from: world_pos(pair[0]),
        to: world_pos(pair[1]),
        half_width,
    };
    for label in document
        .net_labels
        .iter()
        .filter(|label| view.object_is_visible(label.id))
    {
        add(
            Some(ObstacleOwner::Label(label.id)),
            ObstacleShape::Box(world_rect(net_labels::world_bounds(label))),
            true,
        );
    }
    for component in document
        .components
        .iter()
        .filter(|component| view.object_is_visible(component.id))
    {
        let owner = Some(ObstacleOwner::Instance(component.id));
        add(
            owner,
            ObstacleShape::Box(world_rect(symbols.component_bounds(component))),
            false,
        );
        for rect in lettering_boxes(component, view, symbols) {
            add(owner, ObstacleShape::Box(rect), true);
        }
    }
    // A junction dot belongs to the wires that meet at it, which are all on
    // one net.
    let mut wire_at = HashMap::new();
    for wire in document
        .wires
        .iter()
        .filter(|wire| view.object_is_visible(wire.id))
    {
        let owner = Some(ObstacleOwner::Wire(wire.id));
        for &point in &wire.points {
            wire_at.entry(point).or_insert(wire.id);
        }
        for pair in wire.points.windows(2) {
            add(owner, stroke(pair, WIRE_REACH_WU), false);
        }
    }
    for junction in document
        .junctions
        .iter()
        .filter(|junction| view.object_is_visible(junction.id))
    {
        add(
            wire_at.get(&junction.pos).copied().map(ObstacleOwner::Wire),
            ObstacleShape::Box(Rect::from_center_size(
                world_pos(junction.pos),
                Vec2::splat(2.0 * JUNCTION_RADIUS_WORLD),
            )),
            false,
        );
    }
    for bus in document
        .buses
        .iter()
        .filter(|bus| view.object_is_visible(bus.id))
    {
        for pair in bus.points.windows(2) {
            add(None, stroke(pair, BUS_REACH_WU), false);
        }
    }
    for note in document
        .design_notes
        .iter()
        .filter(|note| view.object_is_visible(note.id))
    {
        add(None, ObstacleShape::Box(note_bounds(note)), true);
    }
    for probe in document
        .probes
        .iter()
        .filter(|probe| view.object_is_visible(probe.id))
    {
        // The tag is text; the dot and the stem to it are a mark.
        let dot = world_pos(probe.position);
        add(
            None,
            ObstacleShape::Box(layout_rect(probe.flag_tag(flag_characters(probe)))),
            true,
        );
        add(
            None,
            ObstacleShape::Stroke {
                from: dot,
                to: dot + Vec2::new(probe.flag_stem.x as f32, probe.flag_stem.y as f32),
                half_width: PROBE_DOT_REACH_WU,
            },
            false,
        );
    }
    obstacles
}

/// The letters a probe's flag shows: its name and any status after it.
pub(super) fn flag_characters(probe: &SchematicProbe, status: ProbeVisualStatus) -> usize {
    probe_flag_name(probe).chars().count() + status.suffix().chars().count()
}

/// The subject's own geometry, which its badge may stand against: for a
/// net, its wires and every label on the sheet that names it.
fn own(subject: &BadgeSubject, drawing: &Drawing<'_>) -> Vec<ObstacleOwner> {
    match subject {
        BadgeSubject::Net { label, wires, .. } => {
            let name = label
                .and_then(|id| drawing.labels.get(&id))
                .map(|label| label.name.as_str());
            let mut own = label
                .map(ObstacleOwner::Label)
                .into_iter()
                .chain(
                    drawing
                        .labels
                        .values()
                        .filter(|other| {
                            Some(other.id) != *label
                                && name.is_some_and(|name| other.name.eq_ignore_ascii_case(name))
                        })
                        .map(|other| ObstacleOwner::Label(other.id)),
                )
                .chain(wires.iter().copied().map(ObstacleOwner::Wire))
                .collect::<Vec<_>>();
            // In one order whatever order the labels were read in: the
            // layout is held while its inputs stay equal.
            own.sort_unstable();
            own
        }
        BadgeSubject::Device { component } => vec![ObstacleOwner::Instance(*component)],
    }
}

fn world_to_screen(viewport: &Viewport, world: Pos2) -> Pos2 {
    viewport.bounds.min + viewport.offset.to_vec2() + world.to_vec2() * viewport.zoom
}

fn screen_to_world(viewport: &Viewport, screen: Pos2) -> Pos2 {
    ((screen - viewport.bounds.min - viewport.offset.to_vec2()) / viewport.zoom.max(f32::EPSILON))
        .to_pos2()
}

/// What placing a set of badges reads besides the memo.
pub struct BadgePlacement<'a> {
    pub view: &'a DesignView<'a>,
    pub symbols: &'a SchematicSymbolContext,
    pub annotations: &'a [OperatingPointCanvasAnnotation],
    /// Each annotation's knockout sizes, in world units.
    pub sizes: &'a [BadgeSize],
    pub zoom: f32,
    /// The visible world rect.
    pub world_view: Rect,
    /// What each probe's flag says beside its name, which its tag holds.
    pub probe_status: &'a dyn Fn(&SchematicProbe) -> ProbeVisualStatus,
}

/// Where each badge lands, in world units: read from `layout` when it holds
/// the layout of exactly these inputs, else placed afresh (and held there).
/// The candidates and obstacles are gathered every call, which is linear;
/// only the placement is reused.
pub fn place_badges(
    placement: &BadgePlacement<'_>,
    layout: Option<&BadgeLayoutMemo>,
) -> Arc<Vec<PlacedBadge>> {
    let BadgePlacement {
        view,
        symbols,
        annotations,
        sizes,
        zoom,
        world_view,
        probe_status,
    } = *placement;
    let drawing = Drawing::new(view, symbols);
    let inputs: Vec<BadgeLayoutInput> = annotations
        .iter()
        .zip(sizes)
        .map(|(annotation, size)| BadgeLayoutInput {
            class: annotation.class,
            key: annotation.key.clone(),
            candidates: candidates(&annotation.subject, *size, &drawing),
            own: own(&annotation.subject, &drawing),
            tether: tether(&annotation.subject, *size, &drawing),
            by_label: by_label(&annotation.subject, *size, &drawing),
        })
        .collect();
    let obstacles = obstacles(view, symbols, &|probe| {
        flag_characters(probe, probe_status(probe))
    });
    let clearance = CLEARANCE_PT / zoom;
    match layout {
        Some(memo) => memo.layout(inputs, obstacles, clearance, world_view),
        None => Arc::new(layout_badges(&inputs, &obstacles, clearance, world_view)),
    }
}

/// A solved quantity as an operating-point badge reads it: four significant
/// digits, then the SI prefix joined to its unit, with micro spelled `µ`, so
/// a badge reads `912.4 mV` or `21.4 µA`, never `912.430m V`.
#[must_use]
pub fn badge_quantity(value: f64, unit: &str) -> String {
    use rspice_vocabulary::quantity::engineering::{
        EngineeringPrecision, format_engineering_display_with,
    };

    // The mantissa decides how many decimals make four digits.
    let fixed = format_engineering_display_with(value, EngineeringPrecision::Fixed(3));
    let mantissa = fixed
        .trim_end_matches(char::is_alphabetic)
        .parse::<f64>()
        .unwrap_or(0.0)
        .abs();
    let decimals = if mantissa > 0.0 {
        (3.0 - mantissa.log10().floor()).clamp(0.0, 3.0) as u8
    } else {
        0
    };
    let text = format_engineering_display_with(value, EngineeringPrecision::UpTo(decimals));
    if unit.is_empty() {
        return text;
    }
    let digits = text.trim_end_matches(char::is_alphabetic);
    let prefix = &text[digits.len()..];
    if prefix.is_empty() {
        format!("{digits} {unit}")
    } else {
        format!("{digits} {prefix}{unit}")
    }
}

/// Where a badge stands on a drawing nobody is looking at yet.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StandingBadge {
    /// The annotation it letters.
    pub index: usize,
    /// It stands away from its net's label, so it has to name the net.
    pub names_net: bool,
    /// Where its first letter stands on the baseline, in world units.
    pub at: Pos2,
}

/// Where each badge stands with the whole drawing in view at its own size,
/// as a page shows it. `letters` is how many letters the longest line of
/// each badge has, without and with its net's name before it.
#[must_use]
pub fn standing_badges(
    view: &DesignView<'_>,
    symbols: &SchematicSymbolContext,
    annotations: &[OperatingPointCanvasAnnotation],
    letters: &[(usize, Option<usize>)],
) -> Vec<StandingBadge> {
    // Both monospaced faces are 0.6 em wide, and a line is 1.2 em high.
    let sizes: Vec<BadgeSize> = annotations
        .iter()
        .zip(letters)
        .map(|(annotation, (lettered, named))| {
            let height = annotation.lines.len().max(1) as f32 * BADGE_WORLD * 1.2;
            let sized = |letters: usize| {
                Vec2::new(letters as f32 * BADGE_WORLD * 0.6, height) + 2.0 * KNOCKOUT_OUTSET
            };
            BadgeSize {
                lettered: sized(*lettered),
                named: named.map(sized),
            }
        })
        .collect();
    let placed = place_badges(
        &BadgePlacement {
            view,
            symbols,
            annotations,
            sizes: &sizes,
            zoom: 1.0,
            world_view: Rect::EVERYTHING,
            probe_status: &|_| ProbeVisualStatus::Hidden,
        },
        None,
    );
    placed
        .iter()
        .map(|placed| StandingBadge {
            index: placed.index,
            names_net: placed.candidate >= BESIDE_LABEL_SPOTS
                && sizes[placed.index].named.is_some(),
            at: placed.rect.min + KNOCKOUT_OUTSET + Vec2::new(0.0, BADGE_WORLD * 0.95),
        })
        .collect()
}

pub(super) fn draw_operating_point_annotations(
    painter: &Painter,
    available: Rect,
    viewport: &Viewport,
    view: &DesignView<'_>,
    symbols: &SchematicSymbolContext,
    overlays: &super::SceneOverlays<'_>,
) {
    use rspice_ui_kit::theme::{self, FontWeight};

    let annotations = overlays.operating_point.as_slice();
    let layout = overlays.operating_point_layout;
    if annotations.is_empty() {
        return;
    }
    let ppp = painter.pixels_per_point();
    let zoom = viewport.zoom.max(f32::EPSILON);
    // Below the annotation floor no badge and no greeking.
    let Some(size_pt) = super::super::lod::annotation_size(BADGE_WORLD, zoom, ppp) else {
        return;
    };
    let size_pt = size_pt.min(BADGE_CEILING_PT);
    let palette = rspice_ui_kit::tokens::Tokens::get(painter.ctx()).color;
    // Values the drawing has moved on from read half as bright, text and
    // leaders alike, until the next run replaces them.
    let ink = if overlays.operating_point_stale {
        theme::mix(palette.info, palette.canvas_bg, STALE_FADE)
    } else {
        palette.info
    };
    let named_by_label = annotations
        .iter()
        .any(|annotation| matches!(annotation.subject, BadgeSubject::Net { label: Some(_), .. }));
    let labels: HashMap<u64, &NetLabel> = if named_by_label {
        view.document
            .net_labels
            .iter()
            .map(|label| (label.id, label))
            .collect()
    } else {
        HashMap::new()
    };
    // Each badge as the host lettered it, and a named net's with its name
    // before its value, for a spot away from its label.
    let galleys: Vec<_> = annotations
        .iter()
        .map(|annotation| {
            let weight = if annotation.selected_current {
                FontWeight::Medium
            } else {
                FontWeight::Regular
            };
            let mut shown = annotation
                .lines
                .iter()
                .take(MAX_LINES)
                .map(|line| line.replace('\u{03bc}', "\u{00b5}"))
                .collect::<Vec<_>>();
            // A badge cut short says so rather than passing for the whole.
            if annotation.lines.len() > MAX_LINES
                && let Some(last) = shown.last_mut()
            {
                last.push_str(" \u{2026}");
            }
            let text = shown.join("\n");
            let letter = |text: &str| {
                painter.fonts_mut(|fonts| {
                    rspice_ui_kit::text::layout_no_wrap(
                        fonts,
                        text,
                        theme::mono(size_pt, weight),
                        ink,
                    )
                })
            };
            let named = match &annotation.subject {
                BadgeSubject::Net {
                    label: Some(id), ..
                } => labels.get(id).map(|label| {
                    letter(&format!(
                        "{} {text}",
                        label_layout::net_label_display_name(label)
                    ))
                }),
                _ => None,
            };
            (letter(&text), named)
        })
        .collect();
    let knockout = |size: Vec2| (size + 2.0 * KNOCKOUT_OUTSET) / zoom;
    let sizes: Vec<BadgeSize> = galleys
        .iter()
        .map(|(lettered, named)| BadgeSize {
            lettered: knockout(lettered.size()),
            named: named.as_ref().map(|named| knockout(named.size())),
        })
        .collect();
    let world_view = Rect::from_min_max(
        screen_to_world(viewport, available.min),
        screen_to_world(viewport, available.max),
    );
    let placed = place_badges(
        &BadgePlacement {
            view,
            symbols,
            annotations,
            sizes: &sizes,
            zoom,
            world_view,
            probe_status: overlays.probe_status,
        },
        layout,
    );
    // A badge standing away from its net draws a thin leader to it first,
    // so the badge's knockout covers the leader's end.
    for (from, to) in placed.iter().filter_map(|placed| placed.leader) {
        painter.line_segment(
            [
                world_to_screen(viewport, from),
                world_to_screen(viewport, to),
            ],
            egui::Stroke::new(1.0, ink),
        );
    }
    for placed in placed.iter() {
        let min = world_to_screen(viewport, placed.rect.min);
        let galley = match &galleys[placed.index] {
            (_, Some(named)) if placed.candidate >= BESIDE_LABEL_SPOTS => named,
            (lettered, _) => lettered,
        };
        let knockout = Rect::from_min_size(min, galley.size() + 2.0 * KNOCKOUT_OUTSET);
        if !knockout.intersects(available) {
            continue;
        }
        painter.rect_filled(
            knockout,
            0.0,
            palette.canvas_bg.gamma_multiply(KNOCKOUT_ALPHA),
        );
        painter.galley(min + KNOCKOUT_OUTSET, galley.clone(), ink);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn badge(class: u8, key: &str, candidates: &[Rect]) -> BadgeLayoutInput {
        BadgeLayoutInput {
            class,
            key: key.to_owned(),
            candidates: candidates.to_vec(),
            own: Vec::new(),
            tether: None,
            by_label: false,
        }
    }

    fn obstacle(rect: Rect) -> Obstacle {
        Obstacle {
            owner: None,
            shape: ObstacleShape::Box(rect),
            text: false,
        }
    }

    fn rect(x: f32, y: f32) -> Rect {
        Rect::from_min_size(Pos2::new(x, y), Vec2::new(20.0, 6.0))
    }

    const VIEW: Rect = Rect {
        min: Pos2::new(-1000.0, -1000.0),
        max: Pos2::new(1000.0, 1000.0),
    };

    /// Two badges that want the same spot: the higher priority keeps it and
    /// the other takes its next candidate; nothing overlaps.
    #[test]
    fn competing_badges_take_their_next_candidate() {
        let placed = layout_badges(
            &[
                badge(3, "n2", &[rect(0.0, 0.0), rect(0.0, 20.0)]),
                badge(1, "OUT", &[rect(0.0, 0.0), rect(0.0, 40.0)]),
            ],
            &[],
            1.0,
            VIEW,
        );
        assert_eq!(placed.len(), 2);
        let named = placed.iter().find(|badge| badge.index == 1).expect("named");
        let unnamed = placed
            .iter()
            .find(|badge| badge.index == 0)
            .expect("unnamed");
        assert_eq!(named.rect, rect(0.0, 0.0), "class 1 places first");
        assert_eq!(unnamed.rect, rect(0.0, 20.0));
        assert!(!named.rect.expand(1.0).intersects(unnamed.rect));
    }

    /// An obstacle (a label, a name, a body) rejects a candidate; a badge of
    /// class 1 to 3 with every candidate blocked is dropped, a class-0 badge
    /// is kept on its least-covered candidate.
    #[test]
    fn blocked_badges_drop_unless_they_annotate_the_selection() {
        let obstacles = [
            obstacle(Rect::from_min_size(
                Pos2::new(-5.0, -5.0),
                Vec2::new(30.0, 10.0),
            )),
            obstacle(Rect::from_min_size(
                Pos2::new(-5.0, 35.0),
                Vec2::new(30.0, 4.0),
            )),
        ];
        let candidates = [rect(0.0, 0.0), rect(0.0, 36.0)];
        assert!(layout_badges(&[badge(2, "R1", &candidates)], &obstacles, 1.0, VIEW).is_empty());
        let kept = layout_badges(&[badge(0, "R1", &candidates)], &obstacles, 1.0, VIEW);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].rect, rect(0.0, 36.0), "the least covered candidate");
    }

    /// The wire from (0, 0) to (100, 0), as the canvas draws it.
    const WIRE: Obstacle = Obstacle {
        owner: Some(ObstacleOwner::Wire(1)),
        shape: ObstacleShape::Stroke {
            from: Pos2::ZERO,
            to: Pos2::new(100.0, 0.0),
            half_width: WIRE_REACH_WU,
        },
        text: false,
    };

    /// A net's badge tied to [`WIRE`], its own, offered `candidates`.
    fn tied(candidates: &[Rect]) -> BadgeLayoutInput {
        BadgeLayoutInput {
            own: vec![ObstacleOwner::Wire(1)],
            tether: Some(Tether {
                anchor: Pos2::ZERO,
                wires: vec![(Pos2::ZERO, Pos2::new(100.0, 0.0))],
                label: None,
                size: Vec2::new(20.0, 6.0),
            }),
            ..badge(3, "n1", candidates)
        }
    }

    /// The badge rect's gap to the wire it is tied to.
    fn gap_to_wire(rect: Rect) -> f32 {
        segment_distance(rect, Pos2::ZERO, Pos2::new(100.0, 0.0))
    }

    /// A net's badge whose offered spots are all taken looks wider and
    /// stands at the nearest clear spot; one still beside its net draws no
    /// leader.
    #[test]
    fn a_net_badge_with_its_spots_taken_stands_at_the_nearest_clear_one() {
        let over = rect(0.0, -9.0);
        let placed = layout_badges(&[tied(&[over])], &[WIRE, obstacle(over)], 1.0, VIEW);
        assert_eq!(placed.len(), 1, "a net's badge is never dropped");
        let badge = placed[0];
        assert_eq!(badge.candidate, 1, "a spot past its candidates");
        assert!(!badge.rect.expand(1.0).intersects(over));
        let gap = gap_to_wire(badge.rect);
        assert!(
            gap > 0.0 && gap <= NEAR_RING_WU,
            "beside its own wire, not on it: {:?}",
            badge.rect
        );
        assert_eq!(badge.leader, None, "beside its net it needs no leader");
    }

    /// With nothing clear near its net, a net's badge stands at the nearest
    /// clear spot farther out and draws a leader from its own edge to the
    /// net's wire.
    #[test]
    fn a_net_badge_with_nothing_near_clear_draws_a_leader_to_its_net() {
        // A part over the whole wire and 12 units either side of it.
        let crowd = Rect::from_min_max(Pos2::new(-30.0, -12.0), Pos2::new(130.0, 12.0));
        let placed = layout_badges(
            &[tied(&[rect(0.0, -9.0)])],
            &[WIRE, obstacle(crowd)],
            1.0,
            VIEW,
        );
        assert_eq!(placed.len(), 1, "a net's badge is never dropped");
        let badge = placed[0];
        assert!(!badge.rect.expand(1.0).intersects(crowd));
        let gap = gap_to_wire(badge.rect);
        assert!(gap > NEAR_RING_WU, "past the near ring: {:?}", badge.rect);
        assert!(gap <= 12.0 + 1.0 + 3.0, "as near as it fits: {gap}");
        let (from, to) = badge
            .leader
            .expect("a badge away from its net draws a leader");
        assert!(
            to.y == 0.0 && (0.0..=100.0).contains(&to.x),
            "the leader ends on the net's wire: {to:?}"
        );
        assert!(
            badge.rect.distance_to_pos(from) < 1e-3 && !badge.rect.shrink(1e-3).contains(from),
            "the leader starts on the badge's edge: {from:?} {:?}",
            badge.rect
        );
    }

    /// A net's badge with no room near its net stands in the nearest free
    /// room past it, looking farther out to the drawing's edge, with a
    /// leader across what lies between. Where every leader would cross
    /// text, it is still drawn, on its least-covered candidate, where a
    /// device's is dropped.
    #[test]
    fn a_net_badge_with_no_clear_spot_in_reach_is_kept() {
        let wall = Rect::from_min_max(Pos2::new(-500.0, -500.0), Pos2::new(500.0, 500.0));
        let candidates = [rect(0.0, -9.0), rect(0.0, 3.0)];
        let partly = obstacle(Rect::from_min_size(
            Pos2::new(0.0, -9.0),
            Vec2::new(20.0, 6.0),
        ));
        let placed = layout_badges(
            &[tied(&candidates)],
            &[WIRE, obstacle(wall), partly],
            1.0,
            VIEW,
        );
        assert_eq!(placed.len(), 1, "a net's badge is never dropped");
        assert!(
            !placed[0].rect.expand(1.0).intersects(wall),
            "past the body, in free room: {:?}",
            placed[0].rect
        );
        assert!(placed[0].leader.is_some(), "with a leader to its net");

        let text_wall = Obstacle {
            text: true,
            ..obstacle(wall)
        };
        let placed = layout_badges(&[tied(&candidates)], &[WIRE, text_wall, partly], 1.0, VIEW);
        assert_eq!(placed.len(), 1, "a net's badge is never dropped");
        assert_eq!(
            placed[0].rect,
            rect(0.0, 3.0),
            "the least covered candidate"
        );
        assert_eq!(placed[0].leader, None);
        assert!(
            layout_badges(
                &[badge(2, "R1", &candidates)],
                &[obstacle(wall), partly],
                1.0,
                VIEW
            )
            .is_empty(),
            "a device's badge with no room drops"
        );
    }

    /// A net's badge away from its net takes the nearest spot whose leader
    /// crosses no text: a spot nearer the net whose every leader would run
    /// through a part's value is passed over, and the leader drawn crosses
    /// no text at all.
    #[test]
    fn a_net_badge_leader_crosses_no_text() {
        // A body over the wire and down below it, and a part's value lying
        // along its top edge.
        let body = obstacle(Rect::from_min_max(
            Pos2::new(-30.0, -12.0),
            Pos2::new(130.0, 40.0),
        ));
        let value = Rect::from_min_max(Pos2::new(-30.0, -24.0), Pos2::new(130.0, -13.0));
        let as_text = Obstacle {
            text: true,
            ..obstacle(value)
        };
        let placed = layout_badges(
            &[tied(&[rect(0.0, -9.0)])],
            &[WIRE, body, as_text],
            1.0,
            VIEW,
        );
        assert_eq!(placed.len(), 1, "a net's badge is never dropped");
        let badge = placed[0];
        let (from, to) = badge
            .leader
            .expect("a badge away from its net draws a leader");
        assert!(
            !segment_meets(from, to, value.shrink(LEADER_TEXT_INSET_WU)),
            "the leader crosses no text: {from:?} {to:?}"
        );
        assert!(!badge.rect.expand(1.0).intersects(value));
        // Were the value a body, the spot just above it, nearer the net,
        // would do: the leader rule is what moved the badge.
        let above = layout_badges(
            &[tied(&[rect(0.0, -9.0)])],
            &[WIRE, body, obstacle(value)],
            1.0,
            VIEW,
        )[0];
        assert!(above.rect.max.y < value.min.y, "above the value: {above:?}");
        assert!(
            gap_to_wire(badge.rect) > gap_to_wire(above.rect),
            "the text pushed it to the next nearest spot: {:?} vs {:?}",
            badge.rect,
            above.rect
        );
    }

    /// A badge stands against its own subject (the gap to its own label or
    /// body is less than the clearance at low zoom) but not against anyone
    /// else's, and never on it.
    #[test]
    fn a_badge_is_not_blocked_by_its_own_subject() {
        let body = Rect::from_min_size(Pos2::new(-20.0, -10.0), Vec2::new(18.0, 20.0));
        let own = Obstacle {
            owner: Some(ObstacleOwner::Instance(7)),
            shape: ObstacleShape::Box(body),
            text: false,
        };
        let candidates = [rect(0.0, -10.0)];
        let mine = BadgeLayoutInput {
            own: vec![ObstacleOwner::Instance(7)],
            ..badge(2, "R7", &candidates)
        };
        assert_eq!(
            layout_badges(std::slice::from_ref(&mine), &[own], 4.0, VIEW).len(),
            1
        );
        let on_it = BadgeLayoutInput {
            candidates: vec![rect(-10.0, -10.0)],
            ..mine
        };
        assert!(layout_badges(&[on_it], &[own], 4.0, VIEW).is_empty());
        let theirs = BadgeLayoutInput {
            own: vec![ObstacleOwner::Instance(8)],
            ..badge(2, "R8", &candidates)
        };
        assert!(layout_badges(&[theirs], &[own], 4.0, VIEW).is_empty());
    }

    /// The outcome depends on the badges, not on the order the host lists
    /// them in, so the kept set does not flicker.
    #[test]
    fn layout_is_independent_of_input_order() {
        let badges = vec![
            badge(1, "A", &[rect(0.0, 0.0), rect(30.0, 0.0)]),
            badge(1, "B", &[rect(0.0, 0.0), rect(60.0, 0.0)]),
            badge(3, "c", &[rect(0.0, 0.0), rect(30.0, 0.0), rect(90.0, 0.0)]),
        ];
        let forward = layout_badges(&badges, &[], 1.0, VIEW);
        let mut reversed_input = badges.clone();
        reversed_input.reverse();
        let reversed = layout_badges(&reversed_input, &[], 1.0, VIEW);
        let rects = |placed: &[PlacedBadge], input: &[BadgeLayoutInput]| {
            let mut rects: Vec<(String, [f32; 2])> = placed
                .iter()
                .map(|badge| {
                    (
                        input[badge.index].key.clone(),
                        [badge.rect.min.x, badge.rect.min.y],
                    )
                })
                .collect();
            rects.sort_by(|left, right| left.0.cmp(&right.0));
            rects
        };
        assert_eq!(rects(&forward, &badges), rects(&reversed, &reversed_input));
        assert_eq!(forward.len(), 3);
    }

    /// The held layout is reused only for the inputs it was placed from:
    /// each input changed on its own places afresh, and the fresh layout is
    /// the one a direct placement gives. The view is an input only while a
    /// class-0 badge fell back on it.
    #[test]
    fn a_held_layout_follows_every_input() {
        type Inputs = (Vec<BadgeLayoutInput>, Vec<Obstacle>, f32, Rect);
        let base: Inputs = (
            vec![
                badge(1, "OUT", &[rect(0.0, 0.0), rect(0.0, 40.0)]),
                badge(3, "n2", &[rect(0.0, 0.0), rect(0.0, 20.0)]),
            ],
            vec![Obstacle {
                owner: Some(ObstacleOwner::Label(4)),
                shape: ObstacleShape::Box(Rect::from_min_size(
                    Pos2::new(100.0, 0.0),
                    Vec2::new(30.0, 10.0),
                )),
                text: true,
            }],
            1.0,
            VIEW,
        );
        type Change = (&'static str, fn(&mut Inputs));
        let changes: [Change; 10] = [
            ("class", |inputs| inputs.0[1].class = 2),
            ("key", |inputs| inputs.0[0].key = "OUTP".to_owned()),
            ("candidate", |inputs| {
                inputs.0[1].candidates[1] = rect(0.0, 24.0)
            }),
            ("owner", |inputs| {
                inputs.0[0].own = vec![ObstacleOwner::Label(4)];
            }),
            ("badge added", |inputs| {
                inputs.0.push(badge(2, "R1", &[rect(50.0, 50.0)]));
            }),
            ("obstacle rect", |inputs| {
                inputs.1[0].shape = ObstacleShape::Box(Rect::from_min_size(
                    Pos2::new(-5.0, -5.0),
                    Vec2::new(30.0, 10.0),
                ));
            }),
            ("obstacle owner", |inputs| {
                inputs.1[0].owner = Some(ObstacleOwner::Instance(4));
            }),
            ("obstacle added", |inputs| {
                inputs.1.push(obstacle(rect(0.0, 40.0)))
            }),
            ("clearance", |inputs| inputs.2 = 3.0),
            ("tether", |inputs| {
                inputs.0[1].tether = tied(&[]).tether;
            }),
        ];
        for (input, change) in changes {
            let memo = BadgeLayoutMemo::default();
            let place = |(badges, obstacles, clearance, view): &Inputs| {
                memo.layout(badges.clone(), obstacles.clone(), *clearance, *view)
            };
            let held = place(&base);
            assert!(Arc::ptr_eq(&held, &place(&base)), "{input}: steady");
            let mut changed = base.clone();
            change(&mut changed);
            let fresh = place(&changed);
            assert!(!Arc::ptr_eq(&held, &fresh), "{input}: placed afresh");
            assert_eq!(
                *fresh,
                layout_badges(&changed.0, &changed.1, changed.2, changed.3),
                "{input}"
            );
        }

        // No badge fell back on the view, so panning reuses the layout.
        let memo = BadgeLayoutMemo::default();
        let held = memo.layout(base.0.clone(), base.1.clone(), base.2, base.3);
        let panned = base.3.translate(Vec2::new(500.0, 0.0));
        assert!(Arc::ptr_eq(
            &held,
            &memo.layout(base.0.clone(), base.1.clone(), base.2, panned)
        ));

        // A blocked class-0 badge takes its least-covered candidate in view,
        // so then the view is an input like any other.
        let blocked = vec![badge(0, "R1", &[rect(0.0, 0.0), rect(400.0, 0.0)])];
        let walls = vec![obstacle(rect(0.0, 0.0)), obstacle(rect(400.0, 0.0))];
        let near = Rect::from_min_size(Pos2::new(-50.0, -50.0), Vec2::new(100.0, 100.0));
        let far = near.translate(Vec2::new(400.0, 0.0));
        let held = memo.layout(blocked.clone(), walls.clone(), 1.0, near);
        let moved = memo.layout(blocked.clone(), walls.clone(), 1.0, far);
        assert!(!Arc::ptr_eq(&held, &moved));
        assert_eq!(held[0].rect, rect(0.0, 0.0));
        assert_eq!(moved[0].rect, rect(400.0, 0.0), "the candidate in view");
    }
}
