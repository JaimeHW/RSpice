//! Operating-point badges (design D1 section 8): plain text in `info` over a
//! knockout of the canvas, placed in world space beside what each one
//! annotates and decluttered greedily by priority, so a badge covers nothing
//! the canvas draws and stands where it can only be read as its own
//! subject's. A net's badge stands beside its net, or a little farther out
//! with a thin leader to it; a net with no room that near shows no value
//! until it is selected or pointed at. Only what stands in or near the
//! window is placed, and while the zoom moves the badges keep the places
//! they have.

use super::super::{
    design_notes,
    design_view::DesignView,
    drawing::{ProbeVisualStatus, probe_flag_name},
    instance_text, net_labels,
    pointer_target::PointerTarget,
    symbol_context::SchematicSymbolContext,
    viewport::Viewport,
};
use super::{KeptScene, still::Letters};
use crate::session::drawing_inputs::DrawingInputs;
use egui::{Color32, Galley, Painter, Pos2, Rect, Vec2};
use rspice_design::schematic::{
    component::Component,
    component_display::SchematicParameterLabelVisibility,
    design_note::{DesignNote, DesignNoteKind},
    drawing_metrics::{BUS_WIDTH_WORLD, JUNCTION_RADIUS_WORLD, WIRE_WIDTH_WORLD},
    label_layout::{self, LayoutPoint, LayoutRect},
    net_label::NetLabel,
    off_sheet_references::PartnerReference,
    probe::SchematicProbe,
    sheet_values::{SHEET_VALUE_GROUND, SHEET_VALUE_WORLD, SheetValue},
    wire::Wire,
};
use rspice_design_model::Point;
use std::cell::OnceCell;
use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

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
    /// Declutter priority: 0 for the selection (never dropped), 1 for nets
    /// with an authored name, 2 for device blocks, 3 for unnamed nets.
    pub class: u8,
    /// The stable order within a class: the net name, then the refdes.
    pub key: String,
    /// The selected device's current, lettered in Mono Medium.
    pub selected_current: bool,
}

/// The values of a run on the sheet in front, as the host read them. A net's
/// value or a device's is known by its place: the nets first, then the
/// devices. Handing them on copies none.
#[derive(Debug, Clone, Default)]
pub struct SolvedValues {
    /// Every net's.
    pub nets: Arc<Vec<OperatingPointCanvasAnnotation>>,
    /// The net among them whose wire is selected, which stands with the
    /// selection as one lit from the navigator does.
    pub selected_net: Option<usize>,
    /// Every selected device's.
    pub devices: Arc<Vec<OperatingPointCanvasAnnotation>>,
}

impl SolvedValues {
    /// `values`, each with its own class.
    #[must_use]
    pub fn of(values: Vec<OperatingPointCanvasAnnotation>) -> Self {
        Self {
            nets: Arc::new(values),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nets.is_empty() && self.devices.is_empty()
    }

    /// Whether `other` is these same values, handed on.
    fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.nets, &other.nets)
            && Arc::ptr_eq(&self.devices, &other.devices)
            && self.selected_net == other.selected_net
    }

    fn get(&self, index: usize) -> Option<&OperatingPointCanvasAnnotation> {
        let device = || self.devices.get(index - self.nets.len());
        self.nets.get(index).or_else(device)
    }

    fn at(&self, index: usize) -> &OperatingPointCanvasAnnotation {
        self.get(index).expect("a value the sheet was given")
    }

    /// Its priority among the others; see
    /// [`OperatingPointCanvasAnnotation::class`].
    fn class(&self, index: usize) -> u8 {
        if self.selected_net == Some(index) {
            0
        } else {
            self.at(index).class
        }
    }

    fn iter(&self) -> impl Iterator<Item = &OperatingPointCanvasAnnotation> {
        self.nets.iter().chain(self.devices.iter())
    }

    /// Each value on its own, in the class it stands in.
    #[must_use]
    pub fn to_vec(&self) -> Vec<OperatingPointCanvasAnnotation> {
        let mut values: Vec<_> = self.iter().cloned().collect();
        if let Some(net) = self.selected_net {
            values[net].class = 0;
        }
        values
    }
}

/// Whether the values are lettered at `zoom`; farther out they would be too
/// small to read, and the sheet shows none.
#[must_use]
pub fn values_are_lettered(zoom: f32, pixels_per_point: f32) -> bool {
    let zoom = zoom.max(f32::EPSILON);
    super::super::lod::annotation_size(SHEET_VALUE_WORLD, zoom, pixels_per_point).is_some()
}

/// Badge text is held under this, in points.
const BADGE_CEILING_PT: f32 = 13.0;
const MAX_LINES: usize = 4;
/// The knockout stands this far outside the text, in points.
const KNOCKOUT_OUTSET: Vec2 = Vec2::new(SHEET_VALUE_GROUND.0, SHEET_VALUE_GROUND.1);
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
/// How far past the near ring a net's badge may stand, in its own heights:
/// a longer leader reads as a wire, so a net with no clear spot this near
/// shows no value.
const LEADER_REACH_HEIGHTS: f32 = 2.0;
/// How long the zoom stands still before the badges are placed again, in
/// seconds: past the gap between two notches of a turning wheel.
const ZOOM_SETTLES_S: f64 = 0.15;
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

/// Whether the segment from `a` to `b` meets the one from `c` to `d`.
fn segments_cross(a: Pos2, b: Pos2, c: Pos2, d: Pos2) -> bool {
    let side = |from: Pos2, to: Pos2, at: Pos2| {
        let (along, off) = (to - from, at - from);
        along.x * off.y - along.y * off.x
    };
    let apart = |one: f32, other: f32| one * other > 0.0;
    !apart(side(a, b, c), side(a, b, d))
        && !apart(side(c, d, a), side(c, d, b))
        && Rect::from_two_pos(a, b).intersects(Rect::from_two_pos(c, d))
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

/// One badge to place: which of the caller's badges it is, its priority,
/// stable key, candidate rects in order of preference, its subject's own
/// geometry, which it may stand against but not on, and, for a net's badge,
/// the net it is tied to.
#[derive(Debug, Clone, PartialEq)]
pub struct BadgeLayoutInput {
    pub index: usize,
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
/// at a spot away from the net's label. With no clear candidate a tied
/// badge takes the nearest clear spot in reach of its net, drawing a leader
/// to the net when that spot stands past the near ring.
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

    /// The spots of the tied badge's size in reach of the net, nearest it
    /// first: a lattice around the anchor and the label, a badge's height
    /// across and half that down. Of spots equally near, the one after or
    /// under comes first.
    fn spots(&self) -> Vec<Rect> {
        let size = self.size;
        if !(size.x > 0.0 && size.y > 0.0 && size.is_finite()) {
            return Vec::new();
        }
        let reach = NEAR_RING_WU + LEADER_REACH_HEIGHTS * size.y;
        let step = Vec2::new(size.y, size.y * 0.5);
        let columns = ((reach + size.x * 0.5) / step.x).ceil() as i32;
        let rows = ((reach + size.y * 0.5) / step.y).ceil() as i32;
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
                    if distance <= reach {
                        spots.push((distance, rect));
                    }
                }
            }
        }
        spots.sort_by(|left, right| left.0.total_cmp(&right.0));
        spots.into_iter().map(|(_, rect)| rect).collect()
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

/// Where a badge landed: which of the caller's badges it is, which of its
/// candidates it took (one past the last for a spot found farther out), its
/// rect, and the leader it draws to its net from its edge, if it stands
/// past the near ring.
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
/// spot within [`LEADER_REACH_HEIGHTS`] of its net, with a leader to the
/// net past the near ring; a spot whose every leader would cross a text,
/// another net's wire or a placed badge is not clear. A badge with no clear
/// spot is dropped, unless it is of class 0: that one stands in `view` when
/// its subject is there, on a clear spot if one is in view and else on the
/// candidate that overlaps least, drawing over what it covers; it covers
/// its own subject's lettering only when every candidate does.
///
/// Says too what of `view` the outcome rests on.
fn layout_badges(
    badges: &[BadgeLayoutInput],
    obstacles: &[Obstacle],
    clearance: f32,
    view: Rect,
) -> (Vec<PlacedBadge>, ViewRead) {
    let mut order: Vec<&BadgeLayoutInput> = badges.iter().collect();
    order.sort_by(|left, right| {
        (left.class, &left.key, left.index).cmp(&(right.class, &right.key, right.index))
    });
    let mut layout = Layout::new(obstacles, clearance, view);
    for badge in order {
        layout.place(badge);
    }
    (layout.placed, layout.read)
}

/// `badge`, of class 0, placed over a finished layout, which it leaves as
/// it is. One that does not stand by its label counts its spots after those
/// by a label, so it letters its net's name.
fn place_over(
    placed: &[PlacedBadge],
    badge: &BadgeLayoutInput,
    obstacles: &[Obstacle],
    clearance: f32,
    view: Rect,
) -> Option<PlacedBadge> {
    let mut layout = Layout::new(obstacles, clearance, view);
    for held in placed {
        layout.hold(*held);
    }
    layout.place(badge);
    layout.placed.get(placed.len()).map(|&over| PlacedBadge {
        candidate: if badge.by_label {
            over.candidate
        } else {
            over.candidate + BESIDE_LABEL_SPOTS
        },
        ..over
    })
}

/// What a layout read of the view, and so what it stands for. Only a class-0
/// badge reads the view at all.
#[derive(Debug, Clone, PartialEq, Default)]
struct ViewRead {
    /// The badges that took their first clear spot because it is in view.
    seen: Vec<Rect>,
    /// The view, once a badge took its spot by what else the view holds.
    exact: Option<Rect>,
}

impl ViewRead {
    /// Whether a layout that read this is the layout for `view` too.
    fn holds(&self, view: Rect) -> bool {
        self.exact.is_none_or(|held| held == view)
            && self.seen.iter().all(|rect| view.contains_rect(*rect))
    }
}

/// Where a badge can stand: which candidate, its rect and its leader.
type Spot = (usize, Rect, Option<(Pos2, Pos2)>);

/// A layout under way: what the badges must not cover, bucketed, and those
/// placed so far.
struct Layout<'a> {
    obstacles: &'a [Obstacle],
    clearance: f32,
    view: Rect,
    fixed: Grid,
    taken: Grid,
    placed: Vec<PlacedBadge>,
    read: ViewRead,
}

impl<'a> Layout<'a> {
    fn new(obstacles: &'a [Obstacle], clearance: f32, view: Rect) -> Self {
        let cell = grid_cell(obstacles);
        let mut fixed = Grid::new(cell);
        for (index, obstacle) in obstacles.iter().enumerate() {
            fixed.insert(obstacle.shape.bounds(), index);
        }
        Self {
            obstacles,
            clearance,
            view,
            fixed,
            taken: Grid::new(cell),
            placed: Vec::new(),
            read: ViewRead::default(),
        }
    }

    fn hold(&mut self, badge: PlacedBadge) {
        self.taken.insert(badge.rect, self.placed.len());
        self.placed.push(badge);
    }

    /// Place `badge` clear of everything placed so far, or drop it.
    fn place(&mut self, badge: &BadgeLayoutInput) {
        let (chosen, by_view) = self.spot(badge);
        let Some((candidate, rect, leader)) = chosen else {
            return;
        };
        if by_view {
            self.read.exact = Some(self.view);
        } else if badge.class == 0 {
            self.read.seen.push(rect);
        }
        self.hold(PlacedBadge {
            index: badge.index,
            candidate,
            rect,
            leader,
        });
    }

    /// Where `badge` stands, and whether that was decided by what the view
    /// holds.
    fn spot(&self, badge: &BadgeLayoutInput) -> (Option<Spot>, bool) {
        let Self {
            obstacles,
            clearance,
            view,
            ref fixed,
            ref taken,
            ref placed,
            ..
        } = *self;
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
        // A leader crosses no text, no badge already placed and no wire or
        // bus of another net, which it would seem to join.
        let line_clear = |from: Pos2, to: Pos2| {
            let reach = Rect::from_two_pos(from, to);
            !fixed.near(reach).any(|at| {
                let obstacle = &obstacles[at];
                match obstacle.shape {
                    ObstacleShape::Stroke {
                        from: start,
                        to: end,
                        ..
                    } => !is_own(obstacle.owner) && segments_cross(from, to, start, end),
                    ObstacleShape::Box(own) => {
                        obstacle.text && segment_meets(from, to, own.shrink(LEADER_TEXT_INSET_WU))
                    }
                }
            }) && !taken
                .near(reach)
                .any(|at| segment_meets(from, to, placed[at].rect))
        };
        let led = |rect: Rect| match badge.tether.as_ref() {
            Some(tether) => tether.leader_where(rect, line_clear),
            None => Some(None),
        };
        // The first clear spot `wanted` lets through: one it is offered, else
        // the nearest in reach of its net.
        let clear_spot = |wanted: &dyn Fn(Rect) -> bool| -> Option<Spot> {
            badge
                .candidates
                .iter()
                .copied()
                .enumerate()
                .filter(|&(candidate, rect)| {
                    wanted(rect) && clear_at(candidate, rect) && reads_as_its_own(candidate, rect)
                })
                .find_map(|(candidate, rect)| Some((candidate, rect, led(rect)?)))
                .or_else(|| {
                    let farther = badge.candidates.len();
                    badge
                        .tether
                        .as_ref()?
                        .spots()
                        .into_iter()
                        .filter(|&rect| {
                            wanted(rect) && clear(rect) && reads_as_its_own(farther, rect)
                        })
                        .find_map(|rect| Some((farther, rect, led(rect)?)))
                })
        };
        let first = clear_spot(&|_| true);
        if badge.class != 0 {
            return (first, false);
        }
        let seen = |rect: Rect| view.contains_rect(rect);
        if first.is_some_and(|(_, rect, _)| seen(rect)) {
            return (first, false);
        }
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
        // Whether a spot covers its own subject's lettering: the badge must
        // not hide which part or net it is for.
        let on_own_text = |rect: Rect| {
            obstacles.iter().any(|obstacle| {
                obstacle.text && is_own(obstacle.owner) && obstacle.shape.meets(rect, true)
            })
        };
        let with_leader = |(candidate, rect): (usize, Rect)| {
            let leader = badge.tether.as_ref().and_then(|tether| tether.leader(rect));
            (candidate, rect, leader)
        };
        let least = |wanted: &dyn Fn(Rect) -> bool| {
            badge
                .candidates
                .iter()
                .copied()
                .enumerate()
                .filter(|&(candidate, rect)| wanted(rect) && reads_as_its_own(candidate, rect))
                .min_by(|(_, left), (_, right)| {
                    on_own_text(*left)
                        .cmp(&on_own_text(*right))
                        .then_with(|| overlap(*left).total_cmp(&overlap(*right)))
                })
                .map(with_leader)
        };
        let chosen = clear_spot(&seen)
            .or_else(|| least(&seen))
            .or(first)
            .or_else(|| least(&|_| true))
            .or_else(|| badge.candidates.first().map(|&rect| with_leader((0, rect))));
        (chosen, true)
    }
}

/// Everything [`layout_badges`] reads, held by content: a badge list, an
/// obstacle or a clearance that differs in any way is a different layout,
/// and so is a view that changes what the layout read of it.
#[derive(Debug, Clone, PartialEq)]
struct BadgeLayoutKey {
    badges: Vec<BadgeLayoutInput>,
    obstacles: Vec<Obstacle>,
    clearance: f32,
    view: ViewRead,
}

/// The badge added for what the pointer is on: what that is, the view it was
/// placed in, and where it stands, if anywhere.
#[derive(Debug)]
struct PointedBadge {
    target: PointerTarget,
    view: Rect,
    placed: Option<PlacedBadge>,
}

/// A badge as the host letters it, and a named net's with its name before its
/// value, for a spot away from its label.
#[derive(Debug, Clone)]
struct Lettered {
    plain: Arc<Galley>,
    named: Option<Arc<Galley>>,
}

impl Lettered {
    /// The knockouts it takes at `zoom`.
    fn size(&self, zoom: f32) -> BadgeSize {
        let knockout = |galley: &Galley| (galley.size() + 2.0 * KNOCKOUT_OUTSET) / zoom;
        BadgeSize {
            lettered: knockout(&self.plain),
            named: self.named.as_deref().map(knockout),
        }
    }

    /// What it shows where `badge` stands.
    fn shown(&self, badge: &PlacedBadge) -> &Arc<Galley> {
        (self.named.as_ref())
            .filter(|_| badge.candidate >= BESIDE_LABEL_SPOTS)
            .unwrap_or(&self.plain)
    }
}

/// The badges in and near the window as they are lettered, by their place
/// among the values.
type Lettering = Arc<HashMap<usize, Lettered>>;

/// What the badges were lettered and placed from, by what tells that it
/// changed: while none of it does, the drawing is not asked again. The window
/// is in it only by the part of the sheet that has its badges placed.
#[derive(Debug)]
struct BadgeSources {
    values: SolvedValues,
    drawing: Option<DrawingInputs>,
    parameter_labels: SchematicParameterLabelVisibility,
    references: Arc<HashMap<u64, PartnerReference>>,
    probes: Vec<ProbeVisualStatus>,
    letters: Letters,
    ink: Color32,
    pixels_per_point: f32,
    zoom: f32,
    region: Rect,
}

impl BadgeSources {
    fn are(&self, now: &Self) -> bool {
        self.values.is(&now.values)
            && self.drawing == now.drawing
            && self.parameter_labels == now.parameter_labels
            && Arc::ptr_eq(&self.references, &now.references)
            && self.probes == now.probes
            && self.letters == now.letters
            && self.ink == now.ink
            && self.pixels_per_point == now.pixels_per_point
            && self.zoom == now.zoom
            && self.region == now.region
    }
}

/// The zoom the badges were placed at, the zoom last drawn, and when that
/// last moved.
#[derive(Debug, Clone, Copy)]
struct ZoomSeen {
    placed_at: f32,
    last: f32,
    moved_at: f64,
}

#[derive(Debug, Default)]
struct HeldLayout {
    /// What the layout was gathered from, and its badges' letters.
    lettered: Option<(BadgeSources, Lettering)>,
    layout: Option<(BadgeLayoutKey, Arc<Vec<PlacedBadge>>)>,
    pointed: Option<PointedBadge>,
    zoom: Option<ZoomSeen>,
}

/// The last badge layout and what it was placed from, so a steady frame
/// reuses it. A frame in which nothing it was gathered from changed gathers
/// nothing. After an edit its inputs are gathered again, which is linear, and
/// placed again only if they differ: placing tests every candidate against
/// what stands near it.
///
/// Behind a lock because the canvas paints through shared borrows. A clone
/// holds nothing, so a copied session never paints another's layout.
#[derive(Debug, Default)]
pub struct BadgeLayoutMemo {
    held: Mutex<HeldLayout>,
}

impl Clone for BadgeLayoutMemo {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl BadgeLayoutMemo {
    /// The layout of these inputs: the held one if they are the inputs it
    /// was placed from, else placed afresh and held.
    fn layout(
        &self,
        badges: Vec<BadgeLayoutInput>,
        obstacles: Vec<Obstacle>,
        clearance: f32,
        view: Rect,
    ) -> Arc<Vec<PlacedBadge>> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((key, placed)) = held.layout.as_ref()
            && key.clearance == clearance
            && key.view.holds(view)
            && key.badges == badges
            && key.obstacles == obstacles
        {
            return Arc::clone(placed);
        }
        let (placed, read) = layout_badges(&badges, &obstacles, clearance, view);
        let placed = Arc::new(placed);
        let key = BadgeLayoutKey {
            badges,
            obstacles,
            clearance,
            view: read,
        };
        held.layout = Some((key, Arc::clone(&placed)));
        held.pointed = None;
        placed
    }

    /// The badges and their letters as they stand in `view`, when they were
    /// lettered and placed from just `sources`.
    fn standing(
        &self,
        sources: &BadgeSources,
        view: Rect,
    ) -> Option<(Arc<Vec<PlacedBadge>>, Lettering)> {
        let held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let (from, lettering) = held.lettered.as_ref()?;
        let (key, badges) = held.layout.as_ref()?;
        (from.are(sources) && key.view.holds(view))
            .then(|| (Arc::clone(badges), Arc::clone(lettering)))
    }

    /// Note what the layout now held was gathered from, and its letters.
    fn lettered(&self, sources: BadgeSources, lettering: Lettering) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        held.lettered = Some((sources, lettering));
    }

    /// Where the badge for `target`, which the pointer is on, stands over the
    /// held layout: placed once for each thing pointed at, from what `input`
    /// makes of the badges that stand.
    fn pointed(
        &self,
        target: PointerTarget,
        view: Rect,
        input: impl FnOnce(&[PlacedBadge]) -> Option<BadgeLayoutInput>,
    ) -> Option<PlacedBadge> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(pointed) = &held.pointed
            && pointed.view == view
            && pointed.target == target
        {
            return pointed.placed;
        }
        let (key, layout) = held.layout.as_ref()?;
        let placed = input(layout)
            .and_then(|input| place_over(layout, &input, &key.obstacles, key.clearance, view));
        held.pointed = Some(PointedBadge {
            target,
            view,
            placed,
        });
        placed
    }

    /// Note that the badges now stand as placed for `zoom`.
    fn placed_at(&self, zoom: f32, now: f64) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        held.zoom = Some(ZoomSeen {
            placed_at: zoom,
            last: zoom,
            moved_at: now,
        });
    }

    /// The badges where they stand, while the zoom moves away from the one
    /// they were placed at, and how long until they are to be placed again;
    /// `None` when they are to be placed now. `hover` is what the pointer is
    /// on.
    fn while_zooming(
        &self,
        annotations: &SolvedValues,
        hover: Option<PointerTarget>,
        zoom: f32,
        now: f64,
    ) -> Option<(PlacedBadges, Duration)> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let seen = held.zoom.as_mut()?;
        if seen.last != zoom {
            seen.last = zoom;
            seen.moved_at = now;
        }
        let still = now - seen.moved_at;
        if seen.placed_at == zoom || !(0.0..ZOOM_SETTLES_S).contains(&still) {
            return None;
        }
        let (key, badges) = held.layout.as_ref()?;
        // The places are the held badges': another selection or another run
        // is placed at once.
        let same = key.badges.iter().all(|badge| {
            annotations.get(badge.index).is_some_and(|annotation| {
                annotations.class(badge.index) == badge.class && annotation.key == badge.key
            })
        });
        same.then(|| {
            let placed = PlacedBadges {
                badges: Arc::clone(badges),
                pointed: held
                    .pointed
                    .as_ref()
                    .filter(|held| Some(held.target) == hover)
                    .and_then(|held| held.placed),
            };
            (placed, Duration::from_secs_f64(ZOOM_SETTLES_S - still))
        })
    }
}

/// Where the badges stand, and where the one added for what the pointer is
/// on does.
struct PlacedBadges {
    badges: Arc<Vec<PlacedBadge>>,
    pointed: Option<PlacedBadge>,
}

impl PlacedBadges {
    fn iter(&self) -> impl Iterator<Item = &PlacedBadge> {
        self.badges.iter().chain(&self.pointed)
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

/// The drawing a placement reads, each kind of object indexed when it is
/// first looked up.
struct Drawing<'a> {
    view: &'a DesignView<'a>,
    symbols: &'a SchematicSymbolContext,
    labels: ById<'a, NetLabel>,
    wires: ById<'a, Wire>,
    components: ById<'a, Component>,
    named: OnceCell<HashMap<(String, bool), Vec<u64>>>,
}

type ById<'a, T> = OnceCell<HashMap<u64, &'a T>>;

fn look_up<'a, T>(
    index: &ById<'a, T>,
    objects: &'a [T],
    id: impl Fn(&T) -> u64,
    wanted: u64,
) -> Option<&'a T> {
    let index = index.get_or_init(|| objects.iter().map(|object| (id(object), object)).collect());
    index.get(&wanted).copied()
}

impl<'a> Drawing<'a> {
    fn new(view: &'a DesignView<'a>, symbols: &'a SchematicSymbolContext) -> Self {
        Self {
            view,
            symbols,
            labels: OnceCell::new(),
            wires: OnceCell::new(),
            components: OnceCell::new(),
            named: OnceCell::new(),
        }
    }

    fn label(&self, id: u64) -> Option<&'a NetLabel> {
        let labels = &self.view.document.net_labels;
        look_up(&self.labels, labels, |label| label.id, id)
    }

    fn wire(&self, id: u64) -> Option<&'a Wire> {
        look_up(&self.wires, &self.view.document.wires, |wire| wire.id, id)
    }

    fn component(&self, id: u64) -> Option<&'a Component> {
        let components = &self.view.document.components;
        look_up(&self.components, components, |part| part.id, id)
    }

    /// Every label that says the name `label` does and reaches as far, by id:
    /// a local name is another net than a global one spelled the same.
    fn named_as(&self, label: &NetLabel) -> &[u64] {
        let said = |label: &NetLabel| {
            let global = label.global_declaration().is_some();
            (label.name.to_ascii_lowercase(), global)
        };
        let named = self.named.get_or_init(|| {
            let mut named: HashMap<_, Vec<u64>> = HashMap::new();
            for label in &self.view.document.net_labels {
                named.entry(said(label)).or_default().push(label.id);
            }
            named
        });
        named.get(&said(label)).map_or(&[], Vec::as_slice)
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
            let label = label.and_then(|id| drawing.label(id));
            let away = match (label, size.named) {
                (Some(label), Some(named)) => {
                    // The label's bounds reach down to the wire it hangs
                    // from, so its text's middle is read off the text, not
                    // the bounds.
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
                .filter_map(|id| drawing.wire(*id))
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
            let Some(component) = drawing.component(*component) else {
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
        } => size.named.is_some() && drawing.label(*id).is_some(),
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
    let label = label.and_then(|id| drawing.label(id));
    Some(Tether {
        anchor: world_pos(*anchor),
        wires: wires
            .iter()
            .filter_map(|id| drawing.wire(*id))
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
/// world units: every net label, connector's reference, instance body, name
/// and value, wire, junction dot, bus, note and probe flag the canvas draws
/// there, a flag's tag lettering `flag_characters` of its probe.
pub(super) fn obstacles(
    view: &DesignView<'_>,
    symbols: &SchematicSymbolContext,
    references: &HashMap<u64, PartnerReference>,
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
        // No net's own: a connector's badge stands off its reference too.
        if let Some(reference) = references.get(&label.id)
            && let Some(area) =
                label_layout::partner_reference_box(label, &reference.text, reference.place)
        {
            add(None, ObstacleShape::Box(layout_rect(area)), true);
        }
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

/// The net labels of the sheet in front by where they stand, to find the one
/// that names a net there. Two nets may show the same letters, as a supply
/// symbol `VDD` and a label `VDD` do, so a label is found by the net it stands
/// on and not by what it says.
pub struct LabelsInPlace<'a> {
    /// Each with its place in the drawing's order.
    at: HashMap<Point, Vec<(usize, &'a NetLabel)>>,
    on_wire: HashMap<u64, Vec<(usize, &'a NetLabel)>>,
}

impl<'a> LabelsInPlace<'a> {
    #[must_use]
    pub fn new(view: &DesignView<'a>) -> Self {
        let mut labels = Self {
            at: HashMap::new(),
            on_wire: HashMap::new(),
        };
        let shown = view.document.net_labels.iter().enumerate();
        for (place, label) in shown.filter(|(_, label)| view.object_is_visible(label.id)) {
            let at = labels.at.entry(label.pos).or_default();
            at.push((place, label));
            if let Some(wire) = view.active_wire_at(label.pos) {
                let on = labels.on_wire.entry(wire).or_default();
                on.push((place, label));
            }
        }
        labels
    }

    /// The label on the net `net` that holds `points` and `wires`: the first
    /// that says its name, or else the first on it.
    pub fn naming<'p>(
        &self,
        net: &str,
        points: impl IntoIterator<Item = &'p Point>,
        wires: &[u64],
    ) -> Option<&'a NetLabel> {
        let at = points.into_iter().filter_map(|point| self.at.get(point));
        let on = wires.iter().filter_map(|wire| self.on_wire.get(wire));
        let says = |label: &NetLabel| {
            let global = label.global_declaration();
            global
                .as_deref()
                .unwrap_or(&label.name)
                .eq_ignore_ascii_case(net)
                || label.name.eq_ignore_ascii_case(net)
        };
        at.chain(on)
            .flatten()
            .min_by_key(|(place, label)| (!says(label), *place))
            .map(|(_, label)| *label)
    }
}

/// The subject's own geometry, which its badge may stand against: for a
/// net, its wires and every label on the sheet that names it.
fn own(subject: &BadgeSubject, drawing: &Drawing<'_>) -> Vec<ObstacleOwner> {
    match subject {
        BadgeSubject::Net { label, wires, .. } => {
            let named = label.map(|id| match drawing.label(id) {
                Some(label) => drawing.named_as(label).to_vec(),
                None => vec![id],
            });
            let named = named.into_iter().flatten().map(ObstacleOwner::Label);
            let wires = wires.iter().copied().map(ObstacleOwner::Wire);
            let mut own = named.chain(wires).collect::<Vec<_>>();
            // In one order: the layout is held while its inputs stay equal.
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

/// The part of the sheet whose badges are placed for a window that shows
/// `view`: as much again on every side, out to lines half a window apart.
/// A pan inside it places nothing again.
fn placed_region(view: Rect) -> Rect {
    let step = view.size() * 0.5;
    if !(step.x > 0.0 && step.y > 0.0 && view.is_finite()) {
        return Rect::EVERYTHING;
    }
    let grown = view.expand2(view.size());
    Rect::from_min_max(
        Pos2::new(
            (grown.min.x / step.x).floor() * step.x,
            (grown.min.y / step.y).floor() * step.y,
        ),
        Pos2::new(
            (grown.max.x / step.x).ceil() * step.x,
            (grown.max.y / step.y).ceil() * step.y,
        ),
    )
}

/// Whether any of what `subject` names is drawn within `region`.
fn stands_in(subject: &BadgeSubject, region: Rect, drawing: &Drawing<'_>) -> bool {
    match subject {
        BadgeSubject::Net {
            anchor,
            label,
            wires,
        } => {
            region.contains(world_pos(*anchor))
                || label.and_then(|id| drawing.label(id)).is_some_and(|label| {
                    region.intersects(world_rect(net_labels::world_bounds(label)))
                })
                || wires
                    .iter()
                    .filter_map(|id| drawing.wire(*id))
                    .flat_map(|wire| wire.points.windows(2))
                    .any(|pair| {
                        region
                            .intersects(Rect::from_two_pos(world_pos(pair[0]), world_pos(pair[1])))
                    })
        }
        BadgeSubject::Device { component } => {
            drawing.component(*component).is_some_and(|component| {
                region.intersects(world_rect(drawing.symbols.component_bounds(component)))
            })
        }
    }
}

/// The net under the pointer: which annotation is its, and where on it the
/// pointer is, which is where its value is wanted.
struct PointedNet {
    index: usize,
    at: BadgeSubject,
}

impl PointedNet {
    /// The net `target` belongs to, if one of `annotations` is its.
    fn find(
        target: PointerTarget,
        annotations: &SolvedValues,
        drawing: &Drawing<'_>,
    ) -> Option<Self> {
        let of_wire = |id: u64| {
            annotations.iter().position(|annotation| {
                matches!(&annotation.subject, BadgeSubject::Net { wires, .. } if wires.contains(&id))
            })
        };
        // Beside the wire pointed at, wherever the net's own spot is; there
        // the value goes with the net's name.
        let on_wire = |wire: &Wire, anchor: Point| BadgeSubject::Net {
            anchor,
            label: None,
            wires: vec![wire.id],
        };
        match target {
            PointerTarget::Wire(id) => {
                let wire = drawing.wire(id)?;
                Some(Self {
                    index: of_wire(id)?,
                    at: on_wire(wire, *wire.points.first()?),
                })
            }
            PointerTarget::Junction(point) => drawing
                .view
                .document
                .wires
                .iter()
                .filter(|wire| wire.points.contains(&point))
                .find_map(|wire| {
                    Some(Self {
                        index: of_wire(wire.id)?,
                        at: on_wire(wire, point),
                    })
                }),
            PointerTarget::NetLabel(id) => {
                let label = drawing.label(id)?;
                let index = annotations.iter().position(|annotation| {
                    matches!(&annotation.subject, BadgeSubject::Net { label: Some(named), .. }
                    if drawing.label(*named).is_some_and(|named| {
                        named.name.eq_ignore_ascii_case(&label.name)
                    }))
                })?;
                Some(Self {
                    index,
                    at: BadgeSubject::Net {
                        anchor: label.pos,
                        label: Some(id),
                        wires: Vec::new(),
                    },
                })
            }
            _ => None,
        }
    }

    /// The badge's size there, of the sizes the host's lettering gives it.
    fn size(&self, size: BadgeSize) -> BadgeSize {
        match self.at {
            BadgeSubject::Net { label: Some(_), .. } => size,
            _ => BadgeSize {
                lettered: size.named.unwrap_or(size.lettered),
                named: None,
            },
        }
    }
}

/// What placing a set of badges reads besides the memo.
struct BadgePlacement<'a> {
    drawing: &'a Drawing<'a>,
    annotations: &'a SolvedValues,
    /// The knockout size of the annotation at a place, in world units; none
    /// for one too far from the window to matter.
    size: &'a dyn Fn(usize) -> Option<BadgeSize>,
    zoom: f32,
    /// The visible world rect.
    world_view: Rect,
    /// What each probe's flag says beside its name, which its tag holds.
    probe_status: &'a dyn Fn(&SchematicProbe) -> ProbeVisualStatus,
    /// What each off-sheet connector letters by its flag.
    references: &'a HashMap<u64, PartnerReference>,
}

impl BadgePlacement<'_> {
    /// The badge of the annotation at `index` for `at`, all or a part of what
    /// it annotates.
    fn input(
        &self,
        index: usize,
        class: u8,
        at: &BadgeSubject,
        size: BadgeSize,
    ) -> BadgeLayoutInput {
        let annotation = self.annotations.at(index);
        BadgeLayoutInput {
            index,
            class,
            key: annotation.key.clone(),
            candidates: candidates(at, size, self.drawing),
            own: own(&annotation.subject, self.drawing),
            tether: tether(at, size, self.drawing),
            by_label: by_label(at, size, self.drawing),
        }
    }

    /// Where each badge lands, in world units: read from `memo` when it holds
    /// the layout of exactly these, else placed afresh and held there.
    fn badges(&self, memo: &BadgeLayoutMemo) -> Arc<Vec<PlacedBadge>> {
        let inputs = (self.annotations.iter().enumerate())
            .filter_map(|(index, annotation)| {
                let class = self.annotations.class(index);
                Some(self.input(index, class, &annotation.subject, (self.size)(index)?))
            })
            .collect();
        let obstacles = obstacles(
            self.drawing.view,
            self.drawing.symbols,
            self.references,
            &|probe| flag_characters(probe, (self.probe_status)(probe)),
        );
        memo.layout(inputs, obstacles, CLEARANCE_PT / self.zoom, self.world_view)
    }

    /// Where the value of the net `target` is on stands over the badges `memo`
    /// holds: it is always shown, so beside the pointer unless the net's own
    /// badge is in the window.
    fn pointed(&self, target: PointerTarget, memo: &BadgeLayoutMemo) -> Option<PlacedBadge> {
        memo.pointed(target, self.world_view, |badges| {
            let net = PointedNet::find(target, self.annotations, self.drawing)?;
            let shown = badges
                .iter()
                .any(|badge| badge.index == net.index && self.world_view.contains_rect(badge.rect));
            if shown {
                return None;
            }
            let size = net.size((self.size)(net.index)?);
            Some(self.input(net.index, 0, &net.at, size))
        })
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
/// each badge has, without and with its net's name before it, and
/// `references` what each off-sheet connector letters by its flag.
#[must_use]
pub fn standing_badges(
    view: &DesignView<'_>,
    symbols: &SchematicSymbolContext,
    annotations: &[OperatingPointCanvasAnnotation],
    letters: &[(usize, Option<usize>)],
    references: &HashMap<u64, PartnerReference>,
) -> Vec<StandingBadge> {
    let drawing = Drawing::new(view, symbols);
    let values = SolvedValues::of(annotations.to_vec());
    // Both monospaced faces are 0.6 em wide, and a line is 1.2 em high.
    let sizes: Vec<Option<BadgeSize>> = annotations
        .iter()
        .zip(letters)
        .map(|(annotation, (lettered, named))| {
            let height = annotation.lines.len().max(1) as f32 * SHEET_VALUE_WORLD * 1.2;
            let sized = |letters: usize| {
                Vec2::new(letters as f32 * SHEET_VALUE_WORLD * 0.6, height) + 2.0 * KNOCKOUT_OUTSET
            };
            Some(BadgeSize {
                lettered: sized(*lettered),
                named: named.map(sized),
            })
        })
        .collect();
    let placement = BadgePlacement {
        drawing: &drawing,
        annotations: &values,
        size: &|index| sizes[index],
        zoom: 1.0,
        world_view: Rect::EVERYTHING,
        probe_status: &|_| ProbeVisualStatus::Hidden,
        references,
    };
    placement
        .badges(&BadgeLayoutMemo::default())
        .iter()
        .map(|placed| StandingBadge {
            index: placed.index,
            names_net: placed.candidate >= BESIDE_LABEL_SPOTS
                && sizes[placed.index].is_some_and(|size| size.named.is_some()),
            at: placed.rect.min + KNOCKOUT_OUTSET + Vec2::new(0.0, SHEET_VALUE_WORLD * 0.95),
        })
        .collect()
}

/// What a badge letters, a line for each quantity, and, for a net with a
/// label, the same after the label's name, for a spot away from the label.
fn badge_texts(
    annotation: &OperatingPointCanvasAnnotation,
    drawing: &Drawing<'_>,
) -> (String, Option<String>) {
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
    let named = match &annotation.subject {
        BadgeSubject::Net {
            label: Some(id), ..
        } => drawing
            .label(*id)
            .map(|label| format!("{} {text}", label_layout::net_label_display_name(label))),
        _ => None,
    };
    (text, named)
}

/// The badges of the whole sheet `view` draws, where the canvas places them
/// at 100%, for a page that letters them.
pub fn sheet_values(
    view: &DesignView<'_>,
    symbols: &SchematicSymbolContext,
    annotations: &SolvedValues,
    references: &HashMap<u64, PartnerReference>,
) -> Vec<SheetValue> {
    let drawing = Drawing::new(view, symbols);
    let value = |text: String, at: Pos2| SheetValue {
        text,
        at: LayoutPoint::new(at.x, at.y),
        leader: None,
        heavy: false,
        of: Vec::new(),
    };
    let texts: Vec<(String, Option<String>)> = annotations
        .iter()
        .map(|annotation| badge_texts(annotation, &drawing))
        .collect();
    let ground = |text: &str| layout_rect(value(text.to_owned(), Pos2::ZERO).ground()).size();
    let sizes: Vec<Option<BadgeSize>> = texts
        .iter()
        .map(|(lettered, named)| {
            Some(BadgeSize {
                lettered: ground(lettered),
                named: named.as_deref().map(ground),
            })
        })
        .collect();
    let placement = BadgePlacement {
        drawing: &drawing,
        annotations,
        size: &|index| sizes[index],
        zoom: 1.0,
        world_view: Rect::EVERYTHING,
        probe_status: &|_| ProbeVisualStatus::Materialized,
        references,
    };
    placement
        .badges(&BadgeLayoutMemo::default())
        .iter()
        .map(|badge| {
            let annotation = annotations.at(badge.index);
            let text = match &texts[badge.index] {
                (_, Some(named)) if badge.candidate >= BESIDE_LABEL_SPOTS => named,
                (lettered, _) => lettered,
            };
            SheetValue {
                leader: badge
                    .leader
                    .map(|(from, to)| [from, to].map(|end| LayoutPoint::new(end.x, end.y))),
                heavy: annotation.selected_current,
                of: match &annotation.subject {
                    BadgeSubject::Net { label, wires, .. } => {
                        wires.iter().copied().chain(*label).collect()
                    }
                    BadgeSubject::Device { component } => vec![*component],
                },
                ..value(text.clone(), badge.rect.min + KNOCKOUT_OUTSET)
            }
        })
        .collect()
}

#[expect(
    clippy::too_many_arguments,
    reason = "where it paints and how that maps to the sheet, the drawing and its symbols, the pointer, what lies over the scene and the still scene it may reuse"
)]
pub(super) fn draw_operating_point_annotations(
    painter: &Painter,
    available: Rect,
    viewport: &Viewport,
    view: &DesignView<'_>,
    symbols: &SchematicSymbolContext,
    hover: Option<PointerTarget>,
    overlays: &super::SceneOverlays<'_>,
    kept: Option<KeptScene<'_>>,
) {
    use rspice_ui_kit::theme::{self, FontWeight};

    let annotations = &overlays.operating_point;
    if annotations.is_empty() {
        return;
    }
    let ppp = painter.pixels_per_point();
    let zoom = viewport.zoom.max(f32::EPSILON);
    // Below the annotation floor no badge and no greeking.
    let Some(size_pt) = super::super::lod::annotation_size(SHEET_VALUE_WORLD, zoom, ppp) else {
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
    let afresh = BadgeLayoutMemo::default();
    let memo = kept.map_or(&afresh, |kept| &kept.memo.values);
    let drawing = Drawing::new(view, symbols);
    let letters = |annotation: &OperatingPointCanvasAnnotation| {
        let weight = if annotation.selected_current {
            FontWeight::Medium
        } else {
            FontWeight::Regular
        };
        let (text, named) = badge_texts(annotation, &drawing);
        let letter = |text: &str| {
            painter.fonts_mut(|fonts| {
                rspice_ui_kit::text::layout_no_wrap(fonts, text, theme::mono(size_pt, weight), ink)
            })
        };
        Lettered {
            plain: letter(&text),
            named: named.as_deref().map(letter),
        }
    };
    let world_view = Rect::from_min_max(
        screen_to_world(viewport, available.min),
        screen_to_world(viewport, available.max),
    );
    let now = painter.ctx().input(|input| input.time);
    let (lettering, placed): (Lettering, _) =
        if let Some((placed, settles_in)) = memo.while_zooming(annotations, hover, zoom, now) {
            painter.ctx().request_repaint_after(settles_in);
            let lettered = placed.iter().map(|badge| badge.index);
            let lettering = lettered.map(|index| (index, letters(annotations.at(index))));
            (Arc::new(lettering.collect()), placed)
        } else {
            let probes = &view.document.probes;
            let sources = BadgeSources {
                values: annotations.clone(),
                drawing: kept.map(|kept| kept.drawing),
                parameter_labels: view.parameter_labels,
                references: Arc::clone(overlays.off_sheet_references),
                probes: probes.iter().map(overlays.probe_status).collect(),
                letters: Letters::of(painter),
                ink,
                pixels_per_point: ppp,
                zoom,
                region: placed_region(world_view),
            };
            let standing = memo.standing(&sources, world_view);
            let lettering = match &standing {
                Some((_, lettering)) => Arc::clone(lettering),
                None => {
                    let near = annotations.iter().enumerate().filter(|(_, annotation)| {
                        stands_in(&annotation.subject, sources.region, &drawing)
                    });
                    Arc::new(near.map(|(index, near)| (index, letters(near))).collect())
                }
            };
            let placement = BadgePlacement {
                drawing: &drawing,
                annotations,
                size: &|index| Some(lettering.get(&index)?.size(zoom)),
                zoom,
                world_view,
                probe_status: overlays.probe_status,
                references: overlays.off_sheet_references,
            };
            let badges = if let Some((badges, _)) = standing {
                badges
            } else {
                memo.placed_at(zoom, now);
                let badges = placement.badges(memo);
                memo.lettered(sources, Arc::clone(&lettering));
                badges
            };
            let pointed = hover.and_then(|target| placement.pointed(target, memo));
            (Arc::clone(&lettering), PlacedBadges { badges, pointed })
        };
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
        let galley = lettering[&placed.index].shown(placed);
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
    use rspice_design::schematic::document::SchematicDocument;

    fn badge(class: u8, key: &str, candidates: &[Rect]) -> BadgeLayoutInput {
        BadgeLayoutInput {
            index: 0,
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

    /// `badges`, each known by its place in the list.
    fn numbered(badges: Vec<BadgeLayoutInput>) -> Vec<BadgeLayoutInput> {
        badges
            .into_iter()
            .enumerate()
            .map(|(index, badge)| BadgeLayoutInput { index, ..badge })
            .collect()
    }

    fn laid_out(
        badges: &[BadgeLayoutInput],
        obstacles: &[Obstacle],
        clearance: f32,
        view: Rect,
    ) -> Vec<PlacedBadge> {
        layout_badges(badges, obstacles, clearance, view).0
    }

    /// Two badges that want the same spot: the higher priority keeps it and
    /// the other takes its next candidate; nothing overlaps.
    #[test]
    fn competing_badges_take_their_next_candidate() {
        let placed = laid_out(
            &numbered(vec![
                badge(3, "n2", &[rect(0.0, 0.0), rect(0.0, 20.0)]),
                badge(1, "OUT", &[rect(0.0, 0.0), rect(0.0, 40.0)]),
            ]),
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
        assert!(laid_out(&[badge(2, "R1", &candidates)], &obstacles, 1.0, VIEW).is_empty());
        let kept = laid_out(&[badge(0, "R1", &candidates)], &obstacles, 1.0, VIEW);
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

    /// A net's badge whose offered spots are all taken looks around its net
    /// and stands at the nearest clear spot; one still beside it draws no
    /// leader.
    #[test]
    fn a_net_badge_with_its_spots_taken_stands_at_the_nearest_clear_one() {
        let over = rect(0.0, -9.0);
        let placed = laid_out(&[tied(&[over])], &[WIRE, obstacle(over)], 1.0, VIEW);
        assert_eq!(placed.len(), 1, "there is room beside the net");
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

    /// With nothing clear beside its net, a net's badge stands at the
    /// nearest clear spot in reach of it and draws a leader from its own
    /// edge to the net's wire.
    #[test]
    fn a_net_badge_with_nothing_near_clear_draws_a_leader_to_its_net() {
        // A part over the whole wire and 12 units either side of it.
        let crowd = Rect::from_min_max(Pos2::new(-30.0, -12.0), Pos2::new(130.0, 12.0));
        let placed = laid_out(
            &[tied(&[rect(0.0, -9.0)])],
            &[WIRE, obstacle(crowd)],
            1.0,
            VIEW,
        );
        assert_eq!(placed.len(), 1, "there is room in reach of the net");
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

    /// A net with no room in reach shows no value, however much there is
    /// farther out: a leader from there would read as a wire. Once selected
    /// it shows one all the same, on its least-covered spot.
    #[test]
    fn a_net_with_no_room_in_reach_shows_its_value_only_when_selected() {
        let wall = obstacle(Rect::from_min_max(
            Pos2::new(-60.0, -30.0),
            Pos2::new(160.0, 30.0),
        ));
        let partly = obstacle(rect(0.0, -9.0));
        let candidates = [rect(0.0, -9.0), rect(0.0, 3.0)];
        let obstacles = [WIRE, wall, partly];
        assert!(
            laid_out(&[tied(&candidates)], &obstacles, 1.0, VIEW).is_empty(),
            "no value past the parts around the net"
        );
        let selected = BadgeLayoutInput {
            class: 0,
            ..tied(&candidates)
        };
        let placed = laid_out(&[selected], &obstacles, 1.0, VIEW);
        assert_eq!(placed.len(), 1, "the selected net shows its value");
        assert_eq!(
            placed[0].rect,
            rect(0.0, 3.0),
            "the least covered candidate"
        );
        assert_eq!(placed[0].leader, None);
    }

    /// The badge of [`WIRE`] with a part over and under the wire, and
    /// `across` along the part's top edge: the nearest clear spot is over
    /// `across`, the next one before the part.
    fn led_past(across: Obstacle) -> PlacedBadge {
        let body = obstacle(Rect::from_min_max(
            Pos2::new(-12.0, -7.0),
            Pos2::new(130.0, 40.0),
        ));
        let placed = laid_out(
            &[tied(&[rect(0.0, -9.0)])],
            &[WIRE, body, across],
            1.0,
            VIEW,
        );
        assert_eq!(placed.len(), 1, "there is room in reach of the net");
        assert!(placed[0].leader.is_some(), "away from its net it is led");
        placed[0]
    }

    /// A net's badge away from its net takes the nearest spot whose leader
    /// crosses no text and no other net's wire: a spot nearer the net whose
    /// every leader would run through a part's value, or seem to join
    /// another net, is passed over.
    #[test]
    fn a_net_badge_leader_crosses_no_text_and_no_other_net() {
        let value = Rect::from_min_max(Pos2::new(-12.0, -10.5), Pos2::new(130.0, -8.0));
        // Were the value a body, the spot just above it would do: the
        // leader rule is what moves the badge.
        let above = led_past(obstacle(value));
        assert!(above.rect.max.y < value.min.y, "above the value: {above:?}");

        let text = led_past(Obstacle {
            text: true,
            ..obstacle(value)
        });
        let (from, to) = text.leader.expect("led");
        assert!(
            !segment_meets(from, to, value.shrink(LEADER_TEXT_INSET_WU)),
            "the leader crosses no text: {from:?} {to:?}"
        );
        assert!(gap_to_wire(text.rect) > gap_to_wire(above.rect));

        let (start, end) = (Pos2::new(-12.0, -9.0), Pos2::new(130.0, -9.0));
        let wire = led_past(Obstacle {
            owner: Some(ObstacleOwner::Wire(2)),
            shape: ObstacleShape::Stroke {
                from: start,
                to: end,
                half_width: WIRE_REACH_WU,
            },
            text: false,
        });
        let (from, to) = wire.leader.expect("led");
        assert!(
            !segments_cross(from, to, start, end),
            "the leader crosses no other net's wire: {from:?} {to:?}"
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
            laid_out(std::slice::from_ref(&mine), &[own], 4.0, VIEW).len(),
            1
        );
        let on_it = BadgeLayoutInput {
            candidates: vec![rect(-10.0, -10.0)],
            ..mine
        };
        assert!(laid_out(&[on_it], &[own], 4.0, VIEW).is_empty());
        let theirs = BadgeLayoutInput {
            own: vec![ObstacleOwner::Instance(8)],
            ..badge(2, "R8", &candidates)
        };
        assert!(laid_out(&[theirs], &[own], 4.0, VIEW).is_empty());
    }

    /// The outcome depends on the badges, not on the order the host lists
    /// them in, so the kept set does not flicker.
    #[test]
    fn layout_is_independent_of_input_order() {
        let badges = numbered(vec![
            badge(1, "A", &[rect(0.0, 0.0), rect(30.0, 0.0)]),
            badge(1, "B", &[rect(0.0, 0.0), rect(60.0, 0.0)]),
            badge(3, "c", &[rect(0.0, 0.0), rect(30.0, 0.0), rect(90.0, 0.0)]),
        ]);
        let forward = laid_out(&badges, &[], 1.0, VIEW);
        let mut reversed_input = badges.clone();
        reversed_input.reverse();
        let reversed = laid_out(&reversed_input, &[], 1.0, VIEW);
        let rects = |placed: &[PlacedBadge]| {
            let mut rects: Vec<(String, [f32; 2])> = placed
                .iter()
                .map(|badge| {
                    (
                        badges[badge.index].key.clone(),
                        [badge.rect.min.x, badge.rect.min.y],
                    )
                })
                .collect();
            rects.sort_by(|left, right| left.0.cmp(&right.0));
            rects
        };
        assert_eq!(rects(&forward), rects(&reversed));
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
                laid_out(&changed.0, &changed.1, changed.2, changed.3),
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

    /// Two nets in a drawing: one between the closely drawn wires of the
    /// other, which leave it no room.
    fn crowded() -> (SchematicDocument, Vec<OperatingPointCanvasAnnotation>) {
        let mut wires = vec![Wire::segment(1, Point::new(0, 0), Point::new(100, 0))];
        for (id, y) in (2..).zip((-60..=60).step_by(5).filter(|y| *y != 0)) {
            wires.push(Wire::segment(id, Point::new(-200, y), Point::new(300, y)));
        }
        let net = |name: &str, anchor: Point, wires: Vec<u64>| OperatingPointCanvasAnnotation {
            subject: BadgeSubject::Net {
                anchor,
                label: None,
                wires,
            },
            lines: vec![format!("{name} 5 V")],
            class: 3,
            key: name.to_owned(),
            selected_current: false,
        };
        let others = wires.iter().skip(1).map(|wire| wire.id).collect();
        let annotations = vec![
            net("net1", Point::new(0, 0), vec![1]),
            net("net2", Point::new(-200, -60), others),
        ];
        let document = SchematicDocument {
            wires,
            ..SchematicDocument::default()
        };
        (document, annotations)
    }

    /// Where the badges of [`crowded`] land with the pointer on `hover`.
    fn placed_in_the_crowd(hover: Option<PointerTarget>, memo: &BadgeLayoutMemo) -> PlacedBadges {
        let (document, annotations) = crowded();
        let annotations = SolvedValues::of(annotations);
        let view = DesignView {
            document: &document,
            canvas_cache: None,
            sheet_catalog: None,
            parameter_labels: Default::default(),
        };
        let symbols = SchematicSymbolContext::default();
        let size = BadgeSize {
            lettered: Vec2::new(45.0, 11.0),
            named: None,
        };
        let placement = BadgePlacement {
            drawing: &Drawing::new(&view, &symbols),
            annotations: &annotations,
            size: &|_| Some(size),
            zoom: 1.0,
            world_view: VIEW,
            probe_status: &|_| ProbeVisualStatus::Materialized,
            references: &HashMap::new(),
        };
        let badges = placement.badges(memo);
        let pointed = hover.and_then(|target| placement.pointed(target, memo));
        PlacedBadges { badges, pointed }
    }

    /// What the values of [`crowded`] are painted from, each part of which a
    /// test changes.
    struct Frame {
        values: SolvedValues,
        content: u64,
        parameter_labels: SchematicParameterLabelVisibility,
        references: Arc<HashMap<u64, PartnerReference>>,
        probe: ProbeVisualStatus,
        stale: bool,
        zoom: f32,
        across: f32,
        hover: Option<PointerTarget>,
        time: f64,
    }

    impl Frame {
        /// Paint it with what `memo` holds, a second after the last one, and
        /// say how the values are lettered.
        fn painted(&mut self, ctx: &egui::Context, memo: &super::super::SceneMemo) -> Lettering {
            use rspice_ui_kit::raster::HeadlessContext as _;
            let (mut document, _) = crowded();
            let probe = SchematicProbe::new(900, Point::new(-150, 90), "VP1", None);
            document.probes = vec![probe.expect("a probe")];
            let view = DesignView {
                document: &document,
                canvas_cache: None,
                sheet_catalog: None,
                parameter_labels: self.parameter_labels,
            };
            self.time += 1.0;
            let bounds = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0));
            let input = egui::RawInput {
                screen_rect: Some(bounds),
                time: Some(self.time),
                ..egui::RawInput::default()
            };
            let _ = ctx.run_headless(input, |ui| {
                draw_operating_point_annotations(
                    ui.painter(),
                    bounds,
                    &Viewport {
                        offset: Pos2::new(200.0 + self.across, 150.0),
                        zoom: self.zoom,
                        bounds,
                    },
                    &view,
                    &SchematicSymbolContext::default(),
                    self.hover,
                    &super::super::SceneOverlays {
                        net_class_colors: &Arc::default(),
                        operating_point: self.values.clone(),
                        operating_point_stale: self.stale,
                        probe_status: &|_| self.probe,
                        selected_trace_expression: &|| None,
                        wire_traces: &Arc::default(),
                        probe_trace: &|_| None,
                        open_pins: &Arc::default(),
                        stale_instances: &Arc::default(),
                        off_sheet_references: &self.references,
                        swept_values: &HashMap::new(),
                        drives: &HashMap::new(),
                    },
                    Some(KeptScene {
                        memo,
                        drawing: DrawingInputs {
                            content: self.content,
                            symbol_revision: 0,
                            active_sheet: None,
                            sheet_catalog_revision: None,
                        },
                    }),
                );
            });
            let held = memo.values.held.lock().expect("painted");
            Arc::clone(&held.lettered.as_ref().expect("lettered").1)
        }
    }

    /// While nothing the values are lettered and placed from changes, a frame
    /// takes them as they stand, wherever the pointer is and while a pan stays
    /// near. Each thing they are made from, changed alone, letters them again.
    #[test]
    fn values_are_lettered_again_only_for_what_they_are_made_from() {
        type Change = (&'static str, fn(&mut Frame));
        let same: [Change; 3] = [
            ("nothing", |_| {}),
            ("the pointer", |frame| {
                frame.hover = Some(PointerTarget::Wire(1));
            }),
            ("a short pan", |frame| frame.across += 20.0),
        ];
        let changes: [Change; 9] = [
            ("the values", |frame| {
                frame.values = SolvedValues::of(frame.values.to_vec());
            }),
            ("the selected net", |frame| {
                frame.values.selected_net = Some(0);
            }),
            ("the drawing", |frame| frame.content += 1),
            ("the names and values", |frame| {
                frame.parameter_labels = SchematicParameterLabelVisibility::ValuesOnly;
            }),
            ("where a connector leads", |frame| {
                frame.references = Arc::default();
            }),
            ("a probe's state", |frame| {
                frame.probe = ProbeVisualStatus::Disabled;
            }),
            ("the edit since the run", |frame| frame.stale = true),
            ("the zoom", |frame| frame.zoom = 1.25),
            ("a long pan", |frame| frame.across += 900.0),
        ];
        let ctx = egui::Context::default();
        rspice_ui_kit::theme::Theme::default().apply(&ctx);
        let memo = super::super::SceneMemo::default();
        let mut frame = Frame {
            values: SolvedValues::of(crowded().1),
            content: 1,
            parameter_labels: SchematicParameterLabelVisibility::NamesAndValues,
            references: Arc::default(),
            probe: ProbeVisualStatus::Materialized,
            stale: false,
            zoom: 1.0,
            across: 50.0,
            hover: None,
            time: 1.0,
        };
        // Letters are laid out anew while the atlas takes them in.
        for _ in 0..2 {
            let _ = frame.painted(&ctx, &memo);
        }
        let mut held = frame.painted(&ctx, &memo);
        for (what, change) in same {
            change(&mut frame);
            let now = frame.painted(&ctx, &memo);
            assert!(Arc::ptr_eq(&held, &now), "{what} letters nothing again");
        }
        for (what, change) in changes {
            change(&mut frame);
            // The first frame of a new zoom keeps the places there were.
            let _ = frame.painted(&ctx, &memo);
            let now = frame.painted(&ctx, &memo);
            assert!(!Arc::ptr_eq(&held, &now), "{what} letters the values again");
            assert!(
                Arc::ptr_eq(&now, &frame.painted(&ctx, &memo)),
                "{what}: once"
            );
            held = now;
        }
    }

    /// A net may have its value on every label that says its name, and a
    /// local name is not the global one spelled the same.
    #[test]
    fn a_named_net_owns_the_labels_that_say_its_name() {
        let at = |id: u64, name: &str| NetLabel::new(id, Point::new(id as i32 * 40, 0), name);
        let glyph = rspice_design::schematic::net_label::SupplyGlyph::Bar;
        let everywhere = NetLabel::supply(4, Point::new(160, 0), "Out", glyph);
        let document = SchematicDocument {
            net_labels: vec![at(3, "OUT"), at(1, "out"), at(2, "IN"), everywhere],
            ..SchematicDocument::default()
        };
        let view = DesignView {
            document: &document,
            canvas_cache: None,
            sheet_catalog: None,
            parameter_labels: Default::default(),
        };
        let symbols = SchematicSymbolContext::default();
        let owned = |label: Option<u64>| {
            let net = BadgeSubject::Net {
                anchor: Point::origin(),
                label,
                wires: vec![7],
            };
            own(&net, &Drawing::new(&view, &symbols))
        };
        let (label, wire) = (ObstacleOwner::Label, ObstacleOwner::Wire(7));
        let sorted = |mut owners: Vec<ObstacleOwner>| {
            owners.sort_unstable();
            owners
        };
        assert_eq!(owned(Some(3)), sorted(vec![label(1), label(3), wire]));
        assert_eq!(owned(Some(4)), sorted(vec![label(4), wire]));
        assert_eq!(owned(Some(99)), sorted(vec![label(99), wire]), "one gone");
        assert_eq!(owned(None), [wire]);
    }

    /// A connector's value stands off the page reference by its flag, which
    /// has the place its value would take first.
    #[test]
    fn a_connectors_value_stands_off_its_page_reference() {
        use rspice_design::schematic::label_layout::PartnerReferencePlace;
        use rspice_design_model::design_management::CrossSheetPortDirection;
        let connector = NetLabel::off_sheet(
            2,
            Point::new(200, 200),
            "BIAS",
            CrossSheetPortDirection::Output,
        );
        let reference = PartnerReference {
            text: "p2 B3".to_owned(),
            place: PartnerReferencePlace::Behind,
        };
        let lettered = layout_rect(
            label_layout::partner_reference_box(&connector, &reference.text, reference.place)
                .expect("a reference"),
        );
        let document = SchematicDocument {
            wires: vec![Wire::segment(1, Point::new(100, 200), Point::new(200, 200))],
            net_labels: vec![connector],
            ..Default::default()
        };
        let view = DesignView {
            document: &document,
            canvas_cache: None,
            sheet_catalog: None,
            parameter_labels: Default::default(),
        };
        let symbols = SchematicSymbolContext::default();
        let annotations = SolvedValues::of(vec![OperatingPointCanvasAnnotation {
            subject: BadgeSubject::Net {
                anchor: Point::new(200, 200),
                label: Some(2),
                wires: vec![1],
            },
            class: 1,
            key: "BIAS".to_owned(),
            lines: vec!["1.25 V".to_owned()],
            selected_current: false,
        }]);
        let size = BadgeSize {
            lettered: Vec2::new(45.0, 11.0),
            named: Some(Vec2::new(75.0, 11.0)),
        };
        let stands = |references: &HashMap<u64, PartnerReference>| {
            let placement = BadgePlacement {
                drawing: &Drawing::new(&view, &symbols),
                annotations: &annotations,
                size: &|_| Some(size),
                zoom: 1.0,
                world_view: VIEW,
                probe_status: &|_| ProbeVisualStatus::Materialized,
                references,
            };
            placement.badges(&BadgeLayoutMemo::default())[0].rect
        };
        assert!(stands(&HashMap::new()).intersects(lettered));
        assert!(!stands(&HashMap::from([(2, reference)])).intersects(lettered));
    }

    /// A net with no room for its value shows it while the pointer is on it,
    /// and the values already shown stay where they are.
    #[test]
    fn the_net_under_the_pointer_shows_the_value_it_had_no_room_for() {
        let memo = BadgeLayoutMemo::default();
        let resting = placed_in_the_crowd(None, &memo);
        assert_eq!(resting.pointed, None);
        let shown: Vec<usize> = resting.badges.iter().map(|badge| badge.index).collect();
        assert_eq!(shown, [1], "net1 has no room, net2 does");

        let pointing = placed_in_the_crowd(Some(PointerTarget::Wire(1)), &memo);
        assert!(
            Arc::ptr_eq(&resting.badges, &pointing.badges),
            "nothing else is placed again"
        );
        let badge = pointing.pointed.expect("net1's value is shown");
        assert_eq!(badge.index, 0);
        assert!(gap_to_wire(badge.rect) <= NEAR_RING_WU, "beside net1");

        let elsewhere = placed_in_the_crowd(Some(PointerTarget::Wire(2)), &memo);
        assert_eq!(elsewhere.pointed, None, "net2 shows its value already");
    }

    /// While the zoom moves the badges stand where they were placed; they
    /// are placed again once it has stood still, and at once when what they
    /// say has changed.
    #[test]
    fn badges_keep_their_places_while_the_zoom_moves() {
        let memo = BadgeLayoutMemo::default();
        let (_, mut annotations) = crowded();
        assert!(
            memo.while_zooming(&SolvedValues::of(annotations.clone()), None, 1.0, 10.0)
                .is_none(),
            "nothing is placed yet"
        );
        let placed = placed_in_the_crowd(None, &memo);
        memo.placed_at(1.0, 10.0);
        let held = |annotations: &[_], zoom: f32, now: f64| {
            memo.while_zooming(&SolvedValues::of(annotations.to_vec()), None, zoom, now)
                .map(|(held, _)| Arc::ptr_eq(&held.badges, &placed.badges))
        };
        assert_eq!(held(&annotations, 1.0, 20.0), None, "a steady frame");
        assert_eq!(held(&annotations, 1.1, 20.1), Some(true));
        assert_eq!(held(&annotations, 1.2, 20.2), Some(true));
        assert_eq!(held(&annotations, 1.2, 20.3), Some(true), "just stopped");
        assert_eq!(held(&annotations, 1.2, 20.4), None, "it stands still");
        assert_eq!(held(&annotations, 1.3, 20.5), Some(true));
        annotations[0].class = 0;
        assert_eq!(held(&annotations, 1.4, 20.6), None, "another selection");
    }

    /// Only the nets drawn in or near the window are placed, and a pan is
    /// free until it has moved by half a window.
    #[test]
    fn only_what_stands_near_the_window_is_placed() {
        let (document, annotations) = crowded();
        let view = DesignView {
            document: &document,
            canvas_cache: None,
            sheet_catalog: None,
            parameter_labels: Default::default(),
        };
        let symbols = SchematicSymbolContext::default();
        let drawing = Drawing::new(&view, &symbols);
        let near = |x: f32| {
            let window = Rect::from_min_size(Pos2::new(x, -50.0), Vec2::new(100.0, 100.0));
            annotations
                .iter()
                .map(|annotation| stands_in(&annotation.subject, placed_region(window), &drawing))
                .collect::<Vec<_>>()
        };
        assert_eq!(near(0.0), [true, true]);
        assert_eq!(near(150.0), [true, true], "a window beside net1");
        assert_eq!(near(320.0), [false, true], "net1 is far behind");
        assert_eq!(near(600.0), [false, false]);

        let window = Rect::from_min_size(Pos2::new(10.0, 10.0), Vec2::new(100.0, 100.0));
        let region = placed_region(window);
        assert!(region.contains_rect(window.expand(100.0)));
        assert_eq!(
            region,
            placed_region(window.translate(Vec2::new(30.0, 30.0)))
        );
        assert_ne!(
            region,
            placed_region(window.translate(Vec2::new(60.0, 0.0)))
        );
    }
}
