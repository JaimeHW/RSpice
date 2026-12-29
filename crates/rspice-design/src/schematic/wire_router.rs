//! The wires that follow moved pins, laid together.
//!
//! An edit that moves pins hands every wire it carries to [`lay_wires`] at
//! once. A wire takes the rubber band a single dragged pin gives it where
//! that joins nothing new. Where it would, as when the pins down one side of
//! a part all move by a pin's pitch, it turns one grid step further along its
//! run than the wire laid before it, or goes around, and only when no square
//! route keeps the connections is it left slanted. What a wire touched before
//! it touches after, and nothing else.

use std::cell::OnceCell;

use rspice_design_model::Point;

use super::document::SchematicDocument;
use super::ink::{self, Ink};
use super::label_layout::{LayoutPoint, LayoutRect};
use super::label_room::judged_boxes;
use super::movement::{
    MAX_SHOVE_LANES, endpoint_rubber_band_route, orthogonal_route_for_corresponding_points,
    segment_enters_body,
};
use super::wire::WireSegment;
use super::wire_edit::folds_back;

/// The most places along a run a wire is offered to turn at.
const MAX_TURNS: usize = 128;
/// How many ways each end of a wire is laid when both of its ends moved.
const MAX_END_WAYS: usize = 12;
/// What a corner, and a wire crossed, count for against length when a wire
/// goes around, in grid steps.
const CORNER_STEPS: i64 = 2;
const CROSSING_STEPS: i64 = 4;

/// Something a wire can touch, where it was before the edit and where it is
/// after.
#[derive(Debug, Clone, Copy)]
pub(super) enum Thing<'a> {
    /// A pin; one the edit added was nowhere.
    Pin { before: Option<Point>, after: Point },
    /// Something that must stay on the wires it was on, as a bus tap's end.
    Anchor { before: Point, after: Point },
    /// A dot or a label: a wire must not run over one it was not on, and one
    /// left off its wire is settled onto it afterwards.
    Mark { before: Point, after: Point },
    /// A wire this edit does not lay.
    Wire {
        before: &'a [Point],
        after: &'a [Point],
    },
    /// A bus, which a wire joins only through a tap.
    Bus {
        before: &'a [Point],
        after: &'a [Point],
    },
}

impl Thing<'_> {
    fn places(&self) -> [&[Point]; 2] {
        use std::slice::from_ref;
        match self {
            Self::Pin { before, after } => [before.as_slice(), from_ref(after)],
            Self::Anchor { before, after } | Self::Mark { before, after } => {
                [from_ref(before), from_ref(after)]
            }
            Self::Wire { before, after } | Self::Bus { before, after } => [before, after],
        }
    }

    /// Whether a wire that touched this must go on touching it.
    fn is_kept(&self) -> bool {
        !matches!(self, Self::Mark { .. } | Self::Bus { .. })
    }
}

/// A part's body, which a wire goes around where it can.
#[derive(Debug, Clone)]
pub(super) struct Body {
    pub(super) bounds: (i32, i32, i32, i32),
    pub(super) pins: Vec<Point>,
    /// Whether the edit moved it.
    pub(super) moved: bool,
}

impl Body {
    /// The box it takes with its pins.
    fn extent(&self) -> Extent {
        let (left, top, right, bottom) = self.bounds;
        let corners = [Point::new(left, top), Point::new(right, bottom)];
        Extent::of(corners.iter().chain(&self.pins).copied(), 0)
    }

    /// Whether a wire from `point` goes through it whichever way it leaves.
    fn encloses(&self, point: Point) -> bool {
        let (left, top, right, bottom) = self.bounds;
        (left + 1..right).contains(&point.x)
            && (top + 1..bottom).contains(&point.y)
            && !self.pins.contains(&point)
    }

    /// How many runs of `line` go through it other than to one of its pins.
    fn entered_by(&self, line: &[Point]) -> usize {
        segments(line)
            .filter(|run| run.is_horizontal() || run.is_vertical())
            .filter(|run| segment_enters_body(*run, self.bounds, &self.pins))
            .count()
    }
}

/// A wire some of whose vertices stand on pins the edit moved.
#[derive(Debug, Clone)]
pub(super) struct CarriedWire<'a> {
    pub(super) id: u64,
    pub(super) drawn: &'a [Point],
    /// The same vertices, each one on a moved pin where that pin now is.
    pub(super) moved: Vec<Point>,
    /// The vertices a pin connection names, which stay vertices.
    pub(super) named: Vec<usize>,
    /// Whether to lay it square; otherwise it stretches straight.
    pub(super) square: bool,
}

/// How a carried wire is laid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LaidWire {
    pub(super) points: Vec<Point>,
    /// Where each drawn vertex went.
    pub(super) indices: Vec<usize>,
}

/// One way to lay a wire: its vertices, and where each drawn one went.
type Way = (Vec<Point>, Vec<usize>);

/// Lay each of `carried`, in the order given, around `things` and each other.
pub(super) fn lay_wires(
    document: &SchematicDocument,
    things: &[Thing<'_>],
    bodies: &[Body],
    carried: &[CarriedWire<'_>],
) -> Vec<LaidWire> {
    if carried.is_empty() {
        return Vec::new();
    }
    let scene = Scene::new(document, things, bodies, carried);
    // The wire whose pin moved against the others' way turns first, nearest
    // the pins, and each one after it a step further out. A turned part's pins
    // move each its own way, so there the other order is tried too where this
    // one leaves a wire going around or joined.
    let reach = |wire: &CarriedWire<'_>| {
        wire.drawn
            .iter()
            .zip(&wire.moved)
            .find(|(from, to)| from != to)
            .map_or(0, |(from, to)| {
                i64::from(to.x - from.x) * i64::from(to.x)
                    + i64::from(to.y - from.y) * i64::from(to.y)
            })
    };
    let mut order = (0..carried.len()).collect::<Vec<_>>();
    order.sort_by_key(|&index| reach(&carried[index]));
    let (laid, cost) = scene.lay_in_order(&order);
    let mut steps = carried
        .iter()
        .flat_map(|wire| wire.drawn.iter().zip(&wire.moved))
        .filter(|(from, to)| from != to)
        .map(|(from, to)| *to - *from);
    let step = steps.next();
    let laid = if cost == Cost::default() || steps.all(|other| Some(other) == step) {
        laid
    } else {
        order.reverse();
        let (other, other_cost) = scene.lay_in_order(&order);
        if other_cost < cost { other } else { laid }
    };
    laid.into_iter()
        .map(|choice| LaidWire {
            points: choice.way.0,
            indices: choice.way.1,
        })
        .collect()
}

/// What an order of laying comes to: joins first, then connections lost, then
/// how far the wires went out of their way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
struct Cost {
    joined: usize,
    lost: usize,
    detoured: usize,
    entered: usize,
}

/// A way chosen for a wire, and what it does.
#[derive(Debug, Clone)]
struct Choice {
    way: Way,
    /// The things it touches that it did not touch before.
    joined: usize,
    /// The things it touched before that it no longer does.
    lost: usize,
    /// The bodies it runs through.
    entered: usize,
    effort: Effort,
}

/// How far a way departs from the rubber band.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Effort {
    RubberBand,
    Turned(usize),
    /// Length, with what its corners and crossings count for.
    Around(i64),
    Slanted,
}

impl Choice {
    fn is_clear(&self) -> bool {
        self.joined == 0 && self.lost == 0
    }

    fn rank(&self) -> (usize, usize, usize, Effort) {
        (self.joined, self.lost, self.entered, self.effort)
    }
}

/// A vertex or lone point by its row or column.
#[derive(Debug, Clone, Copy)]
struct Spot {
    line: i32,
    at: i32,
    thing: usize,
    when: [bool; 2],
}

/// A run by its row or column.
#[derive(Debug, Clone, Copy)]
struct Run {
    line: i32,
    low: i32,
    high: i32,
    /// The furthest any run before it on its line, or it, goes.
    reach: i32,
    thing: usize,
    when: [bool; 2],
}

const BEFORE: usize = 0;
const AFTER: usize = 1;

/// The things on each row, or on each column, in order along it.
#[derive(Debug)]
struct Lines<T> {
    items: Vec<T>,
    /// Each line that has any, in order, and where in `items` they begin.
    lines: Vec<(i32, usize)>,
}

impl<T> Lines<T> {
    fn sorted(mut items: Vec<T>, place: impl Fn(&T) -> (i32, i32)) -> Self {
        items.sort_unstable_by_key(&place);
        let mut lines = Vec::<(i32, usize)>::new();
        for (index, item) in items.iter().enumerate() {
            let (line, _) = place(item);
            if lines.last().is_none_or(|(last, _)| *last != line) {
                lines.push((line, index));
            }
        }
        Self { items, lines }
    }

    fn nth(&self, index: usize) -> &[T] {
        let from = self.lines[index].1;
        let next = self.lines.get(index + 1);
        &self.items[from..next.map_or(self.items.len(), |(_, next)| *next)]
    }

    fn on(&self, line: i32) -> &[T] {
        self.lines
            .binary_search_by_key(&line, |(line, _)| *line)
            .map_or(&[], |index| self.nth(index))
    }

    /// Those on each line from `low` to `high`.
    fn between(&self, low: i32, high: i32) -> impl Iterator<Item = &[T]> {
        let from = self.lines.partition_point(|(line, _)| *line < low);
        self.lines[from..]
            .iter()
            .take_while(move |(line, _)| *line <= high)
            .enumerate()
            .map(move |(offset, _)| self.nth(from + offset))
    }
}

impl Lines<Spot> {
    /// The spots of `line` from `low` to `high`.
    fn spots(&self, line: i32, low: i32, high: i32) -> &[Spot] {
        let spots = self.on(line);
        let from = spots.partition_point(|spot| spot.at < low);
        let to = spots.partition_point(|spot| spot.at <= high);
        &spots[from..to]
    }
}

impl Lines<Run> {
    fn of_runs(runs: Vec<Run>) -> Self {
        let mut lines = Self::sorted(runs, |run| (run.line, run.low));
        let mut before: Option<(i32, i32)> = None;
        for run in &mut lines.items {
            run.reach = match before {
                Some((line, reach)) if line == run.line => reach.max(run.high),
                _ => run.high,
            };
            before = Some((run.line, run.reach));
        }
        lines
    }
}

/// The runs of one line that go over `at`.
fn runs_over(runs: &[Run], at: i32) -> impl Iterator<Item = &Run> {
    let to = runs.partition_point(|run| run.low <= at);
    runs[..to]
        .iter()
        .rev()
        .take_while(move |run| run.reach >= at)
        .filter(move |run| run.high >= at)
}

/// Every thing within reach, as it is added.
#[derive(Debug, Default)]
struct Places {
    rows: Vec<Spot>,
    columns: Vec<Spot>,
    row_runs: Vec<Run>,
    column_runs: Vec<Run>,
    slanted: Vec<(WireSegment, usize, [bool; 2])>,
}

impl Places {
    fn add(&mut self, thing: usize, points: &[Point], when: [bool; 2]) {
        for point in points {
            for (spots, line, at) in [
                (&mut self.rows, point.y, point.x),
                (&mut self.columns, point.x, point.y),
            ] {
                spots.push(Spot {
                    line,
                    at,
                    thing,
                    when,
                });
            }
        }
        for pair in points.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let (runs, line, from, to) = if a.y == b.y {
                (&mut self.row_runs, a.y, a.x, b.x)
            } else if a.x == b.x {
                (&mut self.column_runs, a.x, a.y, b.y)
            } else {
                self.slanted.push((WireSegment::new(a, b), thing, when));
                continue;
            };
            runs.push(Run {
                line,
                low: from.min(to),
                high: from.max(to),
                reach: from.max(to),
                thing,
                when,
            });
        }
    }
}

/// Every thing within reach, looked up by row and column.
#[derive(Debug)]
struct Index {
    rows: Lines<Spot>,
    columns: Lines<Spot>,
    row_runs: Lines<Run>,
    column_runs: Lines<Run>,
    slanted: Vec<(WireSegment, usize, [bool; 2])>,
}

impl Index {
    fn of(places: Places) -> Self {
        Self {
            rows: Lines::sorted(places.rows, |spot| (spot.line, spot.at)),
            columns: Lines::sorted(places.columns, |spot| (spot.line, spot.at)),
            row_runs: Lines::of_runs(places.row_runs),
            column_runs: Lines::of_runs(places.column_runs),
            slanted: places.slanted,
        }
    }

    /// The spots on a square run, in order along it.
    fn spots_on(&self, a: Point, b: Point) -> &[Spot] {
        if a.y == b.y {
            self.rows.spots(a.y, a.x.min(b.x), a.x.max(b.x))
        } else {
            self.columns.spots(a.x, a.y.min(b.y), a.y.max(b.y))
        }
    }

    /// Add every thing that touches `line` at `when` to `found`: one whose
    /// vertex or point is on it, or whose run one of its vertices is on.
    fn touching(&self, line: &[Point], when: usize, found: &mut Vec<usize>) {
        self.any_touching(line, when, |thing| {
            found.push(thing);
            false
        });
    }

    /// Whether `stop` accepts a thing that touches `line` at `when`, asked of
    /// each until it does.
    fn any_touching(
        &self,
        line: &[Point],
        when: usize,
        mut stop: impl FnMut(usize) -> bool,
    ) -> bool {
        let point = [line.first(), line.first()].map(|point| point.copied().unwrap_or_default());
        let lone = (line.len() == 1).then_some(&point[..]);
        for pair in lone.into_iter().chain(line.windows(2)) {
            let (a, b) = (pair[0], pair[1]);
            if a.x == b.x || a.y == b.y {
                let mut spots = self.spots_on(a, b).iter();
                if spots.any(|spot| spot.when[when] && stop(spot.thing)) {
                    return true;
                }
            } else {
                let run = WireSegment::new(a, b);
                let mut spots = self.rows.items.iter().filter(|spot| spot.when[when]);
                if spots.any(|spot| {
                    run.contains_point(Point::new(spot.at, spot.line)) && stop(spot.thing)
                }) {
                    return true;
                }
            }
        }
        for point in line {
            for (runs, at) in [
                (self.row_runs.on(point.y), point.x),
                (self.column_runs.on(point.x), point.y),
            ] {
                if runs_over(runs, at).any(|run| run.when[when] && stop(run.thing)) {
                    return true;
                }
            }
            let mut slanted = self.slanted.iter();
            if slanted
                .any(|(run, thing, at)| at[when] && run.contains_point(*point) && stop(*thing))
            {
                return true;
            }
        }
        false
    }

    /// How many runs `line` crosses or meets after the edit, counted no
    /// further than past `most`.
    fn crossed(&self, line: &[Point], most: usize) -> usize {
        line.windows(2)
            .flat_map(|pair| {
                let (a, b) = (pair[0], pair[1]);
                let (runs, at, low, high) = if a.y == b.y {
                    (&self.column_runs, a.y, a.x.min(b.x), a.x.max(b.x))
                } else {
                    (&self.row_runs, a.x, a.y.min(b.y), a.y.max(b.y))
                };
                runs.between(low, high)
                    .flat_map(move |runs| runs_over(runs, at))
                    .filter(|run| run.when[AFTER])
            })
            .take(most.saturating_add(1))
            .count()
    }
}

/// Whether two wires join: a vertex of either stands on the other. Wires that
/// only cross do not.
fn touch(one: &[Point], two: &[Point]) -> bool {
    one.iter().any(|point| stands_on(two, *point)) || two.iter().any(|point| stands_on(one, *point))
}

pub(super) fn stands_on(line: &[Point], point: Point) -> bool {
    line.contains(&point) || segments(line).any(|run| run.contains_point(point))
}

fn segments(line: &[Point]) -> impl Iterator<Item = WireSegment> + '_ {
    line.windows(2)
        .map(|pair| WireSegment::new(pair[0], pair[1]))
}

/// Whether a wire runs over itself, or one of its corners stands on it.
fn doubles_back(route: &[Point]) -> bool {
    route
        .windows(3)
        .any(|corner| folds_back(corner[0], corner[1], corner[2]))
        || route.iter().enumerate().any(|(index, point)| {
            segments(route).enumerate().any(|(run, segment)| {
                run != index && run + 1 != index && segment.contains_point(*point)
            })
        })
}

/// The box a wire or a few points take.
#[derive(Debug, Clone, Copy)]
struct Extent {
    low: Point,
    high: Point,
}

impl Extent {
    fn of(points: impl Iterator<Item = Point>, margin: i32) -> Self {
        let mut extent = Self {
            low: Point::new(i32::MAX, i32::MAX),
            high: Point::new(i32::MIN, i32::MIN),
        };
        for point in points {
            extent.low = Point::new(extent.low.x.min(point.x), extent.low.y.min(point.y));
            extent.high = Point::new(extent.high.x.max(point.x), extent.high.y.max(point.y));
        }
        extent.low = Point::new(
            extent.low.x.saturating_sub(margin),
            extent.low.y.saturating_sub(margin),
        );
        extent.high = Point::new(
            extent.high.x.saturating_add(margin),
            extent.high.y.saturating_add(margin),
        );
        extent
    }

    /// Whether the two have more than an edge in common.
    fn overlaps(&self, other: &Self) -> bool {
        self.low.x < other.high.x
            && other.low.x < self.high.x
            && self.low.y < other.high.y
            && other.low.y < self.high.y
    }

    fn meets(&self, other: &Self) -> bool {
        self.low.x <= other.high.x
            && other.low.x <= self.high.x
            && self.low.y <= other.high.y
            && other.low.y <= self.high.y
    }
}

/// A wire, or the stretch of one between two pins it runs through, to lay.
struct Strand<'a> {
    thing: usize,
    id: u64,
    drawn: &'a [Point],
    moved: &'a [Point],
    named: Vec<usize>,
    square: bool,
    /// What it touched before, sorted.
    before: Vec<usize>,
    /// The bodies of the parts whose pins it follows.
    own: Vec<&'a Body>,
}

/// A wire already laid, which the ones after it go around.
struct Laid {
    thing: usize,
    points: Vec<Point>,
    extent: Extent,
}

/// Each run of the wires `laid`, and the box it takes.
fn runs_of(laid: &[&Laid]) -> Vec<(WireSegment, Extent)> {
    laid.iter()
        .flat_map(|wire| segments(&wire.points))
        .map(|run| (run, Extent::of([run.start, run.end].into_iter(), 0)))
        .collect()
}

/// A body, and the box it takes with its pins.
#[derive(Clone, Copy)]
struct Placed<'a> {
    body: &'a Body,
    extent: Extent,
}

/// Text is a soft obstacle. Electrical joins, terminal access and the
/// original route always take precedence over a cosmetic improvement.
#[derive(Default)]
struct Lettering {
    boxes: Vec<LayoutRect>,
    widest: f32,
}

impl Lettering {
    fn near(document: &SchematicDocument, reach: Extent) -> Self {
        let mut boxes = Vec::new();
        let inside = |r: &LayoutRect| {
            r.min.x <= reach.high.x as f32
                && r.max.x >= reach.low.x as f32
                && r.min.y <= reach.high.y as f32
                && r.max.y >= reach.low.y as f32
        };
        boxes.extend(
            document
                .net_labels
                .iter()
                .flat_map(|label| judged_boxes(label, label.side, 0.0))
                .filter(inside),
        );
        boxes.extend(
            document
                .buses
                .iter()
                .filter_map(ink::bus_title)
                .filter(inside),
        );
        boxes.sort_unstable_by(|a, b| a.min.x.total_cmp(&b.min.x));
        let widest = boxes.iter().map(LayoutRect::width).fold(0.0, f32::max);
        Self { boxes, widest }
    }

    fn crosses(&self, route: &[Point]) -> bool {
        let world = |p: Point| LayoutPoint::new(p.x as f32, p.y as f32);
        !self.boxes.is_empty()
            && segments(route).any(|run| {
                let stroke = Ink::Stroke(world(run.start), world(run.end));
                let area = stroke.bounds();
                let from = self
                    .boxes
                    .partition_point(|r| r.min.x < area.min.x - self.widest);
                self.boxes[from..]
                    .iter()
                    .take_while(|r| r.min.x <= area.max.x)
                    .any(|r| stroke.meets(*r))
            })
    }
}

struct Scene<'a> {
    lettering: Lettering,
    document: &'a SchematicDocument,
    things: &'a [Thing<'a>],
    /// The bodies within reach, in order of their left edges.
    bodies: Vec<Placed<'a>>,
    carried: &'a [CarriedWire<'a>],
    /// The width of the widest of them.
    widest: i32,
    /// Those of the parts that moved.
    moved_bodies: Vec<&'a Body>,
    index: Index,
    /// The things in `index`.
    within: Vec<usize>,
    grid: i32,
    /// For each thing and carried wire, the first one it was connected to
    /// before the edit. Asked for only when no way is clear of everything.
    nets: OnceCell<Vec<usize>>,
}

impl<'a> Scene<'a> {
    fn new(
        document: &'a SchematicDocument,
        things: &'a [Thing<'a>],
        bodies: &'a [Body],
        carried: &'a [CarriedWire<'a>],
    ) -> Self {
        let grid = document.grid_size.max(1);
        // As far as a wire that goes around can go.
        let reach = Extent::of(
            carried
                .iter()
                .flat_map(|wire| wire.drawn.iter().chain(&wire.moved).copied()),
            grid.saturating_mul(MAX_SHOVE_LANES + 4),
        );
        let mut index = Places::default();
        let mut within = Vec::new();
        for (thing, places) in things.iter().map(Thing::places).enumerate() {
            let [before, after] = places;
            if before == after {
                if reach.meets(&Extent::of(before.iter().copied(), 0)) {
                    index.add(thing, before, [true, true]);
                    within.push(thing);
                }
                continue;
            }
            within.push(thing);
            for (points, when) in [(before, [true, false]), (after, [false, true])] {
                if reach.meets(&Extent::of(points.iter().copied(), 0)) {
                    index.add(thing, points, when);
                }
            }
        }
        for (offset, wire) in carried.iter().enumerate() {
            let thing = things.len() + offset;
            index.add(thing, wire.drawn, [true, false]);
            // An end that stays is there whichever way the wire is laid.
            for (drawn, moved) in [
                (wire.drawn.first(), wire.moved.first()),
                (wire.drawn.last(), wire.moved.last()),
            ] {
                if let (Some(drawn), Some(moved)) = (drawn, moved)
                    && drawn == moved
                {
                    index.add(thing, std::slice::from_ref(drawn), [false, true]);
                }
            }
        }
        let mut bodies = bodies
            .iter()
            .map(|body| Placed {
                body,
                extent: body.extent(),
            })
            .filter(|placed| reach.meets(&placed.extent))
            .collect::<Vec<_>>();
        bodies.sort_by_key(|placed| placed.extent.low.x);
        let width = |placed: &Placed<'_>| placed.extent.high.x.saturating_sub(placed.extent.low.x);
        Self {
            document,
            things,
            lettering: Lettering::near(document, reach),
            widest: bodies.iter().map(width).max().unwrap_or_default(),
            moved_bodies: (bodies.iter().map(|placed| placed.body))
                .filter(|body| body.moved)
                .collect(),
            bodies,
            carried,
            index: Index::of(index),
            within,
            grid,
            nets: OnceCell::new(),
        }
    }

    fn lay_in_order(&self, order: &[usize]) -> (Vec<Choice>, Cost) {
        let mut laid = Vec::with_capacity(order.len());
        let mut choices = vec![None; order.len()];
        let mut cost = Cost::default();
        for &index in order {
            let choice = self.lay(index, &laid);
            laid.push(Laid {
                thing: self.things.len() + index,
                extent: Extent::of(choice.way.0.iter().copied(), 0),
                points: choice.way.0.clone(),
            });
            cost.joined += choice.joined;
            cost.lost += choice.lost;
            cost.entered += choice.entered;
            cost.detoured += usize::from(choice.effort > Effort::Turned(usize::MAX));
            choices[index] = Some(choice);
        }
        (choices.into_iter().flatten().collect(), cost)
    }

    /// Lay one carried wire around `laid`. A wire that runs through a moved
    /// pin is laid whole where that is clear, and otherwise each stretch
    /// between its pins on its own.
    fn lay(&self, index: usize, laid: &[Laid]) -> Choice {
        let wire = &self.carried[index];
        let last = wire.drawn.len().saturating_sub(1);
        let strand = |from: usize, to: usize| Strand {
            thing: self.things.len() + index,
            id: wire.id,
            drawn: &wire.drawn[from..=to],
            moved: &wire.moved[from..=to],
            named: wire
                .named
                .iter()
                .filter(|vertex| (from..=to).contains(vertex))
                .map(|vertex| vertex - from)
                .collect(),
            square: wire.square,
            before: self.touched_before(&wire.drawn[from..=to]),
            own: self.followed_bodies(&wire.drawn[from..=to], &wire.moved[from..=to]),
        };
        let through = (1..last)
            .filter(|&vertex| wire.drawn[vertex] != wire.moved[vertex])
            .collect::<Vec<_>>();
        let whole = strand(0, last);
        if through.is_empty() || whole.travels_whole() {
            return self.lay_strand(&whole, laid);
        }
        let banded = self.rubber_band(&whole, laid);
        if banded.is_clear() && banded.entered == 0 {
            return banded;
        }
        let mut stretches: Option<Choice> = None;
        let mut from = 0;
        for to in through.into_iter().chain([last]) {
            let next = self.lay_strand(&strand(from, to), laid);
            from = to;
            stretches = Some(match stretches {
                None => next,
                Some(sofar) => sofar.followed_by(next),
            });
        }
        match stretches {
            Some(stretches) if stretches.rank() < banded.rank() => stretches,
            _ => banded,
        }
    }

    fn lay_strand(&self, strand: &Strand<'_>, laid: &[Laid]) -> Choice {
        let banded = self.rubber_band(strand, laid);
        if banded.is_clear() && banded.entered == 0 {
            // Try only nearby, electrically equivalent turns. Crowded text
            // must never trigger the expensive detour or slanted fallback.
            if strand.square && !strand.travels_whole() && self.lettering.crosses(&banded.way.0) {
                for (place, way) in strand
                    .turned(self.stop(strand), self.grid)
                    .into_iter()
                    .take(MAX_SHOVE_LANES as usize)
                    .enumerate()
                {
                    if self.lettering.crosses(&way.0) || self.entered(&self.bodies, &way.0) != 0 {
                        continue;
                    }
                    let choice = self.judge(strand, way, Effort::Turned(place), laid);
                    if choice.is_clear() && choice.entered == 0 {
                        return choice;
                    }
                }
            }
            return banded;
        }
        // What a moved end now stands on it is joined to whichever way the
        // wire goes.
        let at_ends = self.joined_at_ends(strand, laid);
        let as_clear = |choice: &Choice| choice.joined == at_ends.len() && choice.lost == 0;
        if as_clear(&banded) && banded.entered == 0 {
            return banded;
        }
        let mut tried = vec![banded];
        for (place, way) in strand
            .turned(self.stop(strand), self.grid)
            .into_iter()
            .enumerate()
        {
            let choice = self.judge(strand, way, Effort::Turned(place), laid);
            let found = as_clear(&choice) && choice.entered == 0;
            tried.push(choice);
            if found {
                break;
            }
        }
        let settled = |choice: &Choice| as_clear(choice) && choice.entered == 0;
        if !tried.last().is_some_and(settled) {
            tried.extend(self.around(strand, &at_ends, laid));
        }
        if !tried.iter().any(as_clear) {
            let slanted = (
                strand.moved.to_vec(),
                (0..strand.moved.len()).collect::<Vec<_>>(),
            );
            tried.push(self.judge(strand, slanted, Effort::Slanted, laid));
            for choice in &mut tried {
                self.allow_own_net(strand, choice, laid);
            }
        }
        tried
            .into_iter()
            .min_by_key(Choice::rank)
            .expect("the rubber band was tried")
    }

    /// The things the moved ends of `strand` stand on that it was not joined
    /// to, in order.
    fn joined_at_ends(&self, strand: &Strand<'_>, laid: &[Laid]) -> Vec<usize> {
        let ends = [
            (strand.drawn.first(), strand.moved.first()),
            (strand.drawn.last(), strand.moved.last()),
        ];
        let mut joined = Vec::new();
        for (_, end) in ends {
            let end = end.map_or(&[][..], std::slice::from_ref);
            joined.extend(self.touched_after(strand, end, laid));
        }
        joined.sort_unstable();
        joined.dedup();
        joined.retain(|thing| strand.before.binary_search(thing).is_err() && !self.is_bus(*thing));
        joined
    }

    /// A bus, which a wire joins only through a tap.
    fn is_bus(&self, thing: usize) -> bool {
        matches!(self.things.get(thing), Some(Thing::Bus { .. }))
    }

    /// The wire laid as the drag of one pin lays it.
    fn rubber_band(&self, strand: &Strand<'_>, laid: &[Laid]) -> Choice {
        let unturned = || {
            (
                strand.moved.to_vec(),
                (0..strand.moved.len()).collect::<Vec<_>>(),
            )
        };
        let way = if strand.square && !strand.travels_whole() {
            orthogonal_route_for_corresponding_points(
                self.document,
                strand.id,
                strand.drawn,
                strand.moved,
            )
            .unwrap_or_else(|_| unturned())
        } else {
            unturned()
        };
        self.judge(strand, way, Effort::RubberBand, laid)
    }

    /// What laying `strand` this `way` does. Only the bodies of the parts
    /// whose pins it follows count: it may have run through others as drawn.
    fn judge(&self, strand: &Strand<'_>, way: Way, effort: Effort, laid: &[Laid]) -> Choice {
        let after = self.touched_after(strand, &way.0, laid);
        let joined = after
            .iter()
            .filter(|thing| strand.before.binary_search(thing).is_err() && !self.is_bus(**thing))
            .count();
        let lost = self
            .kept(strand, laid)
            .filter(|thing| after.binary_search(thing).is_err())
            .count();
        let entered = if strand.is_new() {
            self.entered(&self.bodies, &way.0)
        } else {
            strand.own.iter().map(|body| body.entered_by(&way.0)).sum()
        };
        Choice {
            way,
            joined,
            lost,
            entered,
            effort,
        }
    }

    /// What `strand` touched before and must go on touching, of what is laid.
    fn kept(&self, strand: &Strand<'_>, laid: &[Laid]) -> impl Iterator<Item = usize> {
        let own = strand.thing;
        strand
            .before
            .iter()
            .copied()
            .filter(move |thing| match self.things.get(*thing) {
                Some(thing) => thing.is_kept(),
                None => *thing != own && laid.iter().any(|other| other.thing == *thing),
            })
    }

    /// How many runs of `line` go through one of `bodies`, which are in order
    /// of their left edges.
    fn entered(&self, bodies: &[Placed<'_>], line: &[Point]) -> usize {
        segments(line)
            .map(|run| {
                let extent = Extent::of([run.start, run.end].into_iter(), 0);
                let from = bodies.partition_point(|placed| {
                    placed.extent.low.x.saturating_add(self.widest) < extent.low.x
                });
                bodies[from..]
                    .iter()
                    .take_while(|placed| placed.extent.low.x < extent.high.x)
                    .filter(|placed| placed.extent.overlaps(&extent))
                    .filter(|placed| placed.body.entered_by(&[run.start, run.end]) > 0)
                    .count()
            })
            .sum()
    }

    /// How many runs `line` crosses or meets, `laid` being those of the wires
    /// already laid. Past `most` it is not counted on.
    fn crossed(&self, line: &[Point], laid: &[(WireSegment, Extent)], most: usize) -> usize {
        let of_laid = segments(line).map(|own| {
            let extent = Extent::of([own.start, own.end].into_iter(), 0);
            laid.iter()
                .filter(|(run, other)| other.meets(&extent) && own.intersection(run).is_some())
                .count()
        });
        let of_laid = of_laid.sum::<usize>();
        of_laid + self.index.crossed(line, most.saturating_sub(of_laid))
    }

    /// The bodies of the parts whose moved pins a wire follows.
    fn followed_bodies(&self, drawn: &[Point], moved: &[Point]) -> Vec<&'a Body> {
        let pins = drawn.iter().zip(moved).filter(|(from, to)| from != to);
        let pins = pins.map(|(_, to)| to).collect::<Vec<_>>();
        self.moved_bodies
            .iter()
            .copied()
            .filter(|body| pins.iter().any(|pin| body.pins.contains(pin)))
            .collect()
    }

    fn touched_before(&self, drawn: &[Point]) -> Vec<usize> {
        let mut found = Vec::new();
        self.index.touching(drawn, BEFORE, &mut found);
        found.sort_unstable();
        found.dedup();
        found
    }

    fn touched_after(&self, strand: &Strand<'_>, route: &[Point], laid: &[Laid]) -> Vec<usize> {
        let mut found = Vec::new();
        self.index.touching(route, AFTER, &mut found);
        let extent = Extent::of(route.iter().copied(), 0);
        found.extend(
            laid.iter()
                .filter(|other| other.extent.meets(&extent) && touch(&other.points, route))
                .map(|other| other.thing),
        );
        found.sort_unstable();
        found.dedup();
        found.retain(|thing| *thing != strand.thing);
        found
    }

    /// Count as joined only what was not connected to the wire before by some
    /// other way: running over its own net changes nothing.
    fn allow_own_net(&self, strand: &Strand<'_>, choice: &mut Choice, laid: &[Laid]) {
        if choice.joined == 0 {
            return;
        }
        let nets = self.nets.get_or_init(|| self.nets_before());
        choice.joined = self
            .touched_after(strand, &choice.way.0, laid)
            .iter()
            .filter(|thing| nets[**thing] != nets[strand.thing] && !self.is_bus(**thing))
            .count();
    }

    fn nets_before(&self) -> Vec<usize> {
        fn root(parent: &mut [usize], mut node: usize) -> usize {
            while parent[node] != node {
                parent[node] = parent[parent[node]];
                node = parent[node];
            }
            node
        }
        let count = self.things.len() + self.carried.len();
        let mut parent = (0..count).collect::<Vec<_>>();
        let wires = (self.within.iter())
            .filter_map(|&thing| match self.things[thing] {
                Thing::Wire { before, .. } => Some((thing, before)),
                _ => None,
            })
            .chain(
                (self.carried.iter().enumerate())
                    .map(|(offset, wire)| (self.things.len() + offset, wire.drawn)),
            );
        for (wire, drawn) in wires {
            for thing in self.touched_before(drawn) {
                if self.is_bus(thing) {
                    continue;
                }
                let (a, b) = (root(&mut parent, wire), root(&mut parent, thing));
                parent[a.max(b)] = a.min(b);
            }
        }
        (0..count).map(|node| root(&mut parent, node)).collect()
    }

    /// Where the strand is next joined after its moved end, going along the
    /// run that end starts: past that point the run must stay.
    fn stop(&self, strand: &Strand<'_>) -> [Option<Point>; 2] {
        let last = strand.drawn.len() - 1;
        [(0, 1), (last, last.saturating_sub(1))].map(|(end, next)| {
            let (end, next) = (strand.drawn[end], strand.drawn[next]);
            if end == next || end.x != next.x && end.y != next.y {
                return None;
            }
            self.index
                .spots_on(end, next)
                .iter()
                .filter(|spot| spot.when[BEFORE] && spot.thing != strand.thing)
                .filter(|spot| (self.things.get(spot.thing)).is_none_or(Thing::is_kept))
                .map(|spot| {
                    if end.y == next.y {
                        Point::new(spot.at, spot.line)
                    } else {
                        Point::new(spot.line, spot.at)
                    }
                })
                .filter(|point| *point != end)
                .min_by_key(|point| point.manhattan_distance(end))
        })
    }

    /// Where a way around rejoins the wire, seen from the end that moved: at
    /// the next thing it is joined to, or at one of its next corners. With
    /// each, the first drawn vertex the wire goes on through.
    fn goals(&self, strand: &Strand<'_>) -> Vec<(Point, usize)> {
        let last = strand.drawn.len() - 1;
        match strand.ends_moved() {
            [true, true] => vec![(strand.moved[last], strand.drawn.len())],
            ends => {
                let backwards = ends == [false, true];
                let vertex =
                    |corner: usize| strand.drawn[if backwards { last - corner } else { corner }];
                self.stop(strand)[usize::from(backwards)]
                    .map(|point| (point, 1))
                    .into_iter()
                    .chain((1..=last.min(3)).map(|corner| (vertex(corner), corner + 1)))
                    .collect()
            }
        }
    }
}

/// Where a way around rejoins its wire, and the wire from there on.
struct Goal {
    /// The first vertex is where the way rejoins; the rest are as drawn.
    tail: Vec<Point>,
    /// Which of `tail` must stay a vertex.
    named: Vec<bool>,
    length: i64,
    entered: usize,
    crossed: usize,
}

/// A line drawn vertex by vertex, without the ones it runs straight through.
#[derive(Default)]
struct Line {
    points: Vec<Point>,
    length: i64,
}

impl Line {
    fn restart(&mut self) {
        self.points.clear();
        self.length = 0;
    }

    /// Go on to `point`, or say that this would fold the line back.
    fn go(&mut self, point: Point, straight_through: bool) -> bool {
        let Some(&last) = self.points.last() else {
            self.points.push(point);
            return true;
        };
        if last == point {
            return true;
        }
        if let [.., before, _] = self.points[..] {
            if folds_back(before, last, point) {
                return false;
            }
            let level = before.y == last.y && last.y == point.y;
            if straight_through && (level || before.x == last.x && last.x == point.x) {
                self.points.pop();
            }
        }
        self.points.push(point);
        self.length += i64::from(last.manhattan_distance(point));
        true
    }
}

impl Scene<'_> {
    /// The cheapest way to lay `strand` from where its pin is around to where
    /// it goes on as drawn, that joins nothing but `at_ends` and loses
    /// nothing. Where every way straight from the pin is taken or runs
    /// through a part, it first leaves the pin by a few grid steps, so it can
    /// turn between the pin and where it goes.
    fn around(&self, strand: &Strand<'_>, at_ends: &[usize], laid: &[Laid]) -> Option<Choice> {
        let backwards = strand.ends_moved() == [false, true];
        let last = strand.drawn.len() - 1;
        let vertex = |index: usize| if backwards { last - index } else { index };
        let pin = strand.moved[vertex(0)];
        let new = |thing: usize| {
            thing != strand.thing
                && strand.before.binary_search(&thing).is_err()
                && at_ends.binary_search(&thing).is_err()
                && !self.is_bus(thing)
        };
        let touches_new = |line: &[Point], laid: &[&Laid]| {
            let extent = Extent::of(line.iter().copied(), 0);
            self.index.any_touching(line, AFTER, new)
                || laid.iter().any(|other| {
                    other.extent.meets(&extent) && touch(&other.points, line) && new(other.thing)
                })
        };
        let all_laid = laid.iter().collect::<Vec<_>>();
        let kept = self.kept(strand, laid).collect::<Vec<_>>();
        let at_pin = self.touched_after(strand, &[pin], laid);
        let laid_runs = runs_of(&all_laid);
        let goals = self
            .goals(strand)
            .into_iter()
            .filter_map(|(point, rest)| {
                // A corner a connection names is not to be gone around.
                if (1..rest.min(last)).any(|index| strand.named.contains(&vertex(index))) {
                    return None;
                }
                let on = (rest..=last).map(vertex);
                let tail = std::iter::once(point)
                    .chain(on.clone().map(|index| strand.drawn[index]))
                    .collect::<Vec<_>>();
                let still = self.touched_after(strand, &tail, laid);
                let keeps = |thing: &usize| {
                    still.binary_search(thing).is_ok() || at_pin.binary_search(thing).is_ok()
                };
                if !kept.iter().all(keeps) || touches_new(&tail, &all_laid) {
                    return None;
                }
                Some(Goal {
                    named: std::iter::once(false)
                        .chain(on.map(|index| strand.named.contains(&index)))
                        .collect(),
                    length: segments(&tail).map(|run| i64::from(run.length())).sum(),
                    entered: self.entered(&self.bodies, &tail),
                    crossed: self.crossed(&tail, &laid_runs, usize::MAX),
                    tail,
                })
            })
            .collect::<Vec<_>>();
        if goals.is_empty() {
            return None;
        }
        // What a way there can come near.
        let near = Extent::of(
            goals.iter().map(|goal| goal.tail[0]).chain([pin]),
            self.grid.saturating_mul(MAX_SHOVE_LANES + 4),
        );
        let laid_near = all_laid
            .iter()
            .copied()
            .filter(|other| other.extent.meets(&near))
            .collect::<Vec<_>>();
        let runs_near = runs_of(&laid_near);
        let bodies_near = self
            .bodies
            .iter()
            .copied()
            .filter(|placed| placed.extent.meets(&near))
            .collect::<Vec<_>>();
        let clear_from = |from: Point| {
            let mut clear = Clear::from(from);
            let row = [near.low.x, near.high.x].map(|x| Point::new(x, from.y));
            let column = [near.low.y, near.high.y].map(|y| Point::new(from.x, y));
            let on_row = self.index.spots_on(row[0], row[1]).iter();
            let on_column = self.index.spots_on(column[0], column[1]).iter();
            on_row
                .map(|spot| (spot, Point::new(spot.at, spot.line)))
                .chain(on_column.map(|spot| (spot, Point::new(spot.line, spot.at))))
                .filter(|(spot, _)| spot.when[AFTER] && new(spot.thing))
                .for_each(|(_, point)| clear.stop_at(point));
            for other in laid_near.iter().filter(|other| new(other.thing)) {
                other.points.iter().for_each(|point| clear.stop_at(*point));
            }
            clear
        };
        let from_goals = goals
            .iter()
            .map(|goal| {
                let end = goal.tail[0];
                let enclosing = bodies_near
                    .iter()
                    .filter(|placed| placed.body.encloses(pin) || placed.body.encloses(end));
                (clear_from(end), goal.entered + enclosing.count())
            })
            .collect::<Vec<_>>();
        let least_entered = from_goals.iter().map(|(_, entered)| *entered).min();
        let steps = |count: i64| i64::from(self.grid).saturating_mul(count);
        let mut search = Search {
            best: None,
            line: Line::default(),
        };
        for stepping_out in [false, true] {
            let starts = if stepping_out {
                (1..=3)
                    .flat_map(|step| {
                        let step = self.grid.saturating_mul(step);
                        [(step, 0), (-step, 0), (0, step), (0, -step)]
                    })
                    .map(|(x, y)| Point::new(pin.x.saturating_add(x), pin.y.saturating_add(y)))
                    .filter(|start| !touches_new(&[pin, *start], &laid_near))
                    .map(clear_from)
                    .collect()
            } else {
                vec![clear_from(pin)]
            };
            for lane in 0..=MAX_SHOVE_LANES {
                for from_start in &starts {
                    let start = from_start.from;
                    for (goal, (from_goal, least_entered)) in goals.iter().zip(&from_goals) {
                        // No way in this lane is shorter than this one.
                        let shortest = goal.length
                            + i64::from(pin.manhattan_distance(start))
                            + i64::from(start.manhattan_distance(goal.tail[0]));
                        let within = lane_ways(start, goal.tail[0], self.grid, lane);
                        for (corners, detour) in within {
                            let bound =
                                shortest + detour + steps(CROSSING_STEPS * goal.crossed as i64);
                            let corners = corners.into_iter().flatten();
                            let first = corners.clone().next().unwrap_or(goal.tail[0]);
                            let last = corners.clone().last().unwrap_or(start);
                            if search.is_settled(*least_entered, bound)
                                || !from_start.reaches(first)
                                || !from_goal.reaches(last)
                            {
                                continue;
                            }
                            let line = &mut search.line;
                            line.restart();
                            let drawn = [pin, start]
                                .into_iter()
                                .chain(corners.clone())
                                .chain([goal.tail[0]])
                                .all(|point| line.go(point, true));
                            // What it counts for before what it crosses.
                            let least = goal.length
                                + line.length
                                + steps(
                                    CORNER_STEPS * (line.points.len() as i64 - 1)
                                        + CROSSING_STEPS * goal.crossed as i64,
                                );
                            if !drawn
                                || search.is_settled(*least_entered, least)
                                || (first != goal.tail[0]
                                    && touches_new(&[first, last], &laid_near))
                            {
                                continue;
                            }
                            let entered =
                                goal.entered + self.entered(&bodies_near, &search.line.points);
                            if search.is_settled(entered, least) {
                                continue;
                            }
                            // As many crossings as it can have and still win.
                            let most = search.room(entered, least).map_or(usize::MAX, |room| {
                                usize::try_from(room / steps(CROSSING_STEPS)).unwrap_or(usize::MAX)
                            });
                            let line = &mut search.line;
                            let crossed =
                                goal.crossed + self.crossed(&line.points, &runs_near, most);
                            let went_on = (goal.tail.iter().enumerate().skip(1))
                                .all(|(index, point)| line.go(*point, !goal.named[index - 1]));
                            let effort = line.length
                                + steps(
                                    CORNER_STEPS * line.points.len() as i64
                                        + CROSSING_STEPS * crossed as i64,
                                );
                            if !went_on || doubles_back(&line.points) {
                                continue;
                            }
                            search.offer(entered, effort);
                        }
                    }
                }
            }
            if (search.best.as_ref()).is_some_and(|best| Some(best.0) <= least_entered) {
                break;
            }
        }
        let (_, effort, mut points) = search.best?;
        if backwards {
            points.reverse();
        }
        let indices = strand.indices_on(&points)?;
        let way = (points, indices);
        let entered = self.entered(&self.bodies, &way.0);
        let choice = self.judge(strand, way, Effort::Around(effort), laid);
        Some(Choice { entered, ..choice })
    }
}

/// How far a run from a point goes each way before it would join something.
struct Clear {
    from: Point,
    /// The nearest thing to its left, right, up and down.
    stops: [i32; 4],
}

impl Clear {
    fn from(from: Point) -> Self {
        Self {
            from,
            stops: [i32::MIN, i32::MAX, i32::MIN, i32::MAX],
        }
    }

    /// Note a thing at `point`, which counts where it is level with the start.
    fn stop_at(&mut self, point: Point) {
        let [left, right, up, down] = &mut self.stops;
        let (at, from, before, after) = if point.y == self.from.y {
            (point.x, self.from.x, left, right)
        } else if point.x == self.from.x {
            (point.y, self.from.y, up, down)
        } else {
            return;
        };
        if at < from {
            *before = at.max(*before);
        } else if at > from {
            *after = at.min(*after);
        }
    }

    /// Whether a square run to `point` joins nothing on its way.
    fn reaches(&self, point: Point) -> bool {
        let [left, right, up, down] = self.stops;
        (left < point.x && point.x < right || point.y != self.from.y)
            && (up < point.y && point.y < down || point.x != self.from.x)
    }
}

/// The best way around so far, and the one being drawn.
struct Search {
    /// The bodies it runs through, what it counts for, and its vertices.
    best: Option<(usize, i64, Vec<Point>)>,
    line: Line,
}

impl Search {
    /// Whether no way through `entered` bodies or more that counts for
    /// `effort` or more is better than the best.
    fn is_settled(&self, entered: usize, effort: i64) -> bool {
        let best = self.best.as_ref();
        best.is_some_and(|best| (best.0, best.1) <= (entered, effort))
    }

    /// By how much the best counts for more than `effort`, where one through
    /// `entered` bodies must beat it on that.
    fn room(&self, entered: usize, effort: i64) -> Option<i64> {
        let best = self.best.as_ref()?;
        (best.0 <= entered).then(|| best.1 - effort)
    }

    /// Take the line drawn if it is better than the best.
    fn offer(&mut self, entered: usize, effort: i64) {
        if !self.is_settled(entered, effort) {
            self.best = Some((entered, effort, self.line.points.clone()));
        }
    }
}

/// The corners of the square ways from `start` to `end` in the lane `lane`
/// grid steps off the straight ones, and how much longer each is: outside
/// both, and between them that many steps from either. Lane 0 is the ways
/// with one corner or none.
fn lane_ways(
    start: Point,
    end: Point,
    grid: i32,
    lane: i32,
) -> impl Iterator<Item = ([Option<Point>; 2], i64)> {
    let off = grid.saturating_mul(lane);
    let straight = start.x == end.x || start.y == end.y;
    let direct = [
        straight.then_some([None, None]),
        (!straight).then_some([Some(Point::new(end.x, start.y)), None]),
        (!straight).then_some([Some(Point::new(start.x, end.y)), None]),
    ];
    let direct = direct.into_iter().flatten().map(|corners| (corners, 0));
    let places = move |from: i32, to: i32| {
        let toward = (to - from).signum() * off;
        let between = !straight && off.unsigned_abs() < to.abs_diff(from);
        [
            between.then_some((from + toward, 0)),
            between.then_some((to - toward, 0)),
            from.min(to)
                .checked_sub(off)
                .map(|place| (place, 2 * i64::from(off))),
            from.max(to)
                .checked_add(off)
                .map(|place| (place, 2 * i64::from(off))),
        ]
        .into_iter()
        .flatten()
    };
    let columns = places(start.x, end.x).map(move |(x, longer)| {
        (
            [Some(Point::new(x, start.y)), Some(Point::new(x, end.y))],
            longer,
        )
    });
    let rows = places(start.y, end.y).map(move |(y, longer)| {
        (
            [Some(Point::new(start.x, y)), Some(Point::new(end.x, y))],
            longer,
        )
    });
    direct
        .filter(move |_| lane == 0)
        .chain(columns.chain(rows).filter(move |_| lane > 0))
}

impl Choice {
    /// This stretch of a wire and the next one, which starts where it ends.
    fn followed_by(mut self, next: Self) -> Self {
        let offset = self.way.0.len() - 1;
        self.way.0.extend(next.way.0.into_iter().skip(1));
        self.way
            .1
            .extend(next.way.1.into_iter().skip(1).map(|index| index + offset));
        self.joined += next.joined;
        self.lost += next.lost;
        self.entered += next.entered;
        self.effort = self.effort.max(next.effort);
        self
    }
}

impl Strand<'_> {
    fn ends_moved(&self) -> [bool; 2] {
        let last = self.drawn.len() - 1;
        [0, last].map(|end| self.drawn[end] != self.moved[end])
    }

    /// Whether it is laid between two pins that touched with no wire.
    fn is_new(&self) -> bool {
        self.drawn.iter().all(|point| *point == self.drawn[0])
    }

    /// Whether every vertex moved the same way.
    fn travels_whole(&self) -> bool {
        let step = self.moved[0] - self.drawn[0];
        self.drawn
            .iter()
            .zip(self.moved)
            .all(|(from, to)| *to - *from == step)
    }

    /// The ways that turn off the run a moved end starts at each grid step
    /// along it, nearest the end first.
    fn turned(&self, stop: [Option<Point>; 2], grid: i32) -> Vec<Way> {
        let last = self.drawn.len() - 1;
        if !self.square || self.travels_whole() {
            return Vec::new();
        }
        let ways = match self.ends_moved() {
            [true, false] => turns_from_start(self.drawn, self.moved[0], stop[0], grid),
            [false, true] => turns_from_end(self.drawn, self.moved[last], stop[1], grid),
            [true, true] => {
                let banded = |points: &[Point], end: Point| {
                    let mut moved = points.to_vec();
                    moved[0] = end;
                    endpoint_rubber_band_route(self.id, points, &moved).ok()
                };
                let mut starts = banded(self.drawn, self.moved[0])
                    .into_iter()
                    .collect::<Vec<_>>();
                starts.extend(turns_from_start(self.drawn, self.moved[0], stop[0], grid));
                starts.truncate(MAX_END_WAYS);
                let mut ways = Vec::new();
                for start in starts {
                    let mut ends = banded(&reversed(start.0.clone()), self.moved[last])
                        .map(|way| turned_round(way, start.0.len()))
                        .into_iter()
                        .collect::<Vec<_>>();
                    ends.extend(turns_from_end(&start.0, self.moved[last], stop[1], grid));
                    ends.truncate(MAX_END_WAYS);
                    ways.extend(ends.into_iter().map(|(points, indices)| {
                        let composed = start.1.iter().map(|vertex| indices[*vertex]).collect();
                        (points, composed)
                    }));
                }
                ways
            }
            [false, false] => Vec::new(),
        };
        let drawn_doubled = doubles_back(self.drawn);
        ways.into_iter()
            .filter(|(route, _)| drawn_doubled || !doubles_back(route))
            .collect()
    }

    /// Where each drawn vertex stands on `route`, or `None` when it has lost
    /// one that a connection names.
    fn indices_on(&self, route: &[Point]) -> Option<Vec<usize>> {
        let last = self.drawn.len() - 1;
        (self.drawn.iter().enumerate())
            .map(|(index, point)| {
                if index == 0 {
                    Some(0)
                } else if index == last {
                    Some(route.len() - 1)
                } else {
                    let found = route.iter().position(|vertex| vertex == point);
                    found.or_else(|| (!self.named.contains(&index)).then_some(0))
                }
            })
            .collect()
    }
}

fn reversed(mut points: Vec<Point>) -> Vec<Point> {
    points.reverse();
    points
}

/// A way laid from the other end, for the wire of `drawn` vertices as drawn.
fn turned_round((mut points, indices): Way, drawn: usize) -> Way {
    points.reverse();
    let last = points.len() - 1;
    let indices = (0..drawn)
        .map(|vertex| last - indices[drawn - 1 - vertex])
        .collect();
    (points, indices)
}

/// The wire `drawn` with its first vertex at `pin`, turning onto its first run
/// at each grid step along it, up to `stop` or the run's end.
fn turns_from_start(drawn: &[Point], pin: Point, stop: Option<Point>, grid: i32) -> Vec<Way> {
    let (old, next) = (drawn[0], drawn[1]);
    let level = old.y == next.y;
    if level == (old.x == next.x) {
        return Vec::new();
    }
    let along = |point: Point| if level { point.x } else { point.y };
    let across = |point: Point| if level { point.y } else { point.x };
    let at = |along: i32, across: i32| {
        if level {
            Point::new(along, across)
        } else {
            Point::new(across, along)
        }
    };
    if across(pin) == across(old) {
        return Vec::new();
    }
    let step = (along(next) - along(old)).signum() * grid;
    let (near, far) = (along(old), along(stop.unwrap_or(next)));
    let from = if step > 0 {
        near.max(along(pin))
    } else {
        near.min(along(pin))
    };
    let within = |place: i32| if step > 0 { place < far } else { place > far };
    let mut places = std::iter::successors(from.checked_add(step), |place| place.checked_add(step))
        .take_while(|place| within(*place))
        .take(MAX_TURNS)
        .collect::<Vec<_>>();
    if within(from) {
        places.push(far);
    }
    places
        .into_iter()
        .map(|place| {
            let mut route = vec![pin, at(place, across(pin)), at(place, across(old))];
            let mut indices = vec![0];
            for point in &drawn[1..] {
                if route.last() != Some(point) {
                    route.push(*point);
                }
                indices.push(route.len() - 1);
            }
            (route, indices)
        })
        .collect()
}

/// [`turns_from_start`] for the wire's last vertex.
fn turns_from_end(drawn: &[Point], pin: Point, stop: Option<Point>, grid: i32) -> Vec<Way> {
    turns_from_start(&reversed(drawn.to_vec()), pin, stop, grid)
        .into_iter()
        .map(|way| turned_round(way, drawn.len()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::net_label::{NetLabel, NetLabelSide};

    #[test]
    fn carried_wire_turns_clear_of_a_nearby_name_without_changing_ends() {
        let mut sheet = SchematicDocument::default();
        let start = Point::new(0, 40);
        let end = Point::new(160, 0);
        let wires = [CarriedWire {
            id: 1,
            drawn: &[Point::origin(), end],
            moved: vec![start, end],
            named: vec![],
            square: true,
        }];
        let plain = lay_wires(&sheet, &[], &[], &wires);
        sheet.net_labels.push(NetLabel {
            side: NetLabelSide::Right,
            ..NetLabel::new(3, Point::new(-20, 30), "SCLK")
        });
        let lettering = Lettering::near(&sheet, Extent::of([start, end].into_iter(), 50));
        assert!(lettering.crosses(&plain[0].points), "{plain:?}");
        let laid = lay_wires(&sheet, &[], &[], &wires);
        assert!(!lettering.crosses(&laid[0].points), "{laid:?}");
        assert_eq!(laid[0].points.first(), Some(&start));
        assert_eq!(laid[0].points.last(), Some(&end));
    }
}
