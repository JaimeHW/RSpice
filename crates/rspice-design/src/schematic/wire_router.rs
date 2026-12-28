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
use super::movement::{
    MAX_SHOVE_LANES, endpoint_rubber_band_route, orthogonal_route_candidates,
    orthogonal_route_for_corresponding_points, segment_enters_body, simplify_orthogonal_route,
};
use super::wire::WireSegment;
use super::wire_edit::folds_back;

/// The most places along a run a wire is offered to turn at.
const MAX_TURNS: usize = 128;
/// How many ways each end of a wire is laid when both of its ends moved.
const MAX_END_WAYS: usize = 12;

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
    /// Whether it touches what it touched before and nothing else.
    pub(super) clear: bool,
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
    // move each its own way, so where that leaves a wire going around or
    // joined, the other order is tried.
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
    let laid = if cost == Cost::default() {
        laid
    } else {
        order.reverse();
        let (other, other_cost) = scene.lay_in_order(&order);
        if other_cost < cost { other } else { laid }
    };
    laid.into_iter()
        .map(|choice| LaidWire {
            clear: choice.is_clear(),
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
    /// Crossed wires, vertices and length.
    Around(usize, usize, i64),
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
    thing: usize,
    when: [bool; 2],
}

const BEFORE: usize = 0;
const AFTER: usize = 1;

/// Every thing within reach, looked up by row and column.
#[derive(Debug, Default)]
struct Index {
    rows: Vec<Spot>,
    columns: Vec<Spot>,
    row_runs: Vec<Run>,
    column_runs: Vec<Run>,
    slanted: Vec<(WireSegment, usize, [bool; 2])>,
}

impl Index {
    fn add(&mut self, thing: usize, points: &[Point], when: [bool; 2]) {
        for point in points {
            self.rows.push(Spot {
                line: point.y,
                at: point.x,
                thing,
                when,
            });
            self.columns.push(Spot {
                line: point.x,
                at: point.y,
                thing,
                when,
            });
        }
        for pair in points.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if a.y == b.y {
                self.row_runs.push(Run {
                    line: a.y,
                    low: a.x.min(b.x),
                    high: a.x.max(b.x),
                    thing,
                    when,
                });
            } else if a.x == b.x {
                self.column_runs.push(Run {
                    line: a.x,
                    low: a.y.min(b.y),
                    high: a.y.max(b.y),
                    thing,
                    when,
                });
            } else {
                self.slanted.push((WireSegment::new(a, b), thing, when));
            }
        }
    }

    fn sort(&mut self) {
        self.rows.sort_unstable_by_key(|spot| (spot.line, spot.at));
        self.columns
            .sort_unstable_by_key(|spot| (spot.line, spot.at));
        self.row_runs
            .sort_unstable_by_key(|run| (run.line, run.low));
        self.column_runs
            .sort_unstable_by_key(|run| (run.line, run.low));
    }

    /// The spots on a square run, in order along it.
    fn spots_on(&self, a: Point, b: Point) -> &[Spot] {
        let (spots, line, low, high) = if a.y == b.y {
            (&self.rows, a.y, a.x.min(b.x), a.x.max(b.x))
        } else {
            (&self.columns, a.x, a.y.min(b.y), a.y.max(b.y))
        };
        let from = spots.partition_point(|spot| (spot.line, spot.at) < (line, low));
        let to = spots.partition_point(|spot| (spot.line, spot.at) <= (line, high));
        &spots[from..to]
    }

    /// Add every thing that touches `line` at `when` to `found`: one whose
    /// vertex or point is on it, or whose run one of its vertices is on.
    fn touching(&self, line: &[Point], when: usize, found: &mut Vec<usize>) {
        for pair in line.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if a.x == b.x || a.y == b.y {
                let spots = self.spots_on(a, b).iter();
                found.extend(spots.filter(|spot| spot.when[when]).map(|spot| spot.thing));
            } else {
                let run = WireSegment::new(a, b);
                let spots = self.rows.iter().filter(|spot| spot.when[when]);
                found.extend(
                    spots
                        .filter(|spot| run.contains_point(Point::new(spot.at, spot.line)))
                        .map(|spot| spot.thing),
                );
            }
        }
        for point in line {
            for (runs, on, at) in [
                (&self.row_runs, point.y, point.x),
                (&self.column_runs, point.x, point.y),
            ] {
                let from = runs.partition_point(|run| run.line < on);
                found.extend(
                    runs[from..]
                        .iter()
                        .take_while(|run| run.line == on && run.low <= at)
                        .filter(|run| run.high >= at && run.when[when])
                        .map(|run| run.thing),
                );
            }
            found.extend(
                self.slanted
                    .iter()
                    .filter(|(run, _, at)| at[when] && run.contains_point(*point))
                    .map(|(_, thing, _)| *thing),
            );
        }
    }

    /// How many runs `line` crosses or meets after the edit.
    fn crossed(&self, line: &[Point]) -> usize {
        line.windows(2)
            .map(|pair| {
                let (a, b) = (pair[0], pair[1]);
                let (runs, at, low, high) = if a.y == b.y {
                    (&self.column_runs, a.y, a.x.min(b.x), a.x.max(b.x))
                } else {
                    (&self.row_runs, a.x, a.y.min(b.y), a.y.max(b.y))
                };
                let from = runs.partition_point(|run| run.line < low);
                runs[from..]
                    .iter()
                    .take_while(|run| run.line <= high)
                    .filter(|run| run.when[AFTER] && (run.low..=run.high).contains(&at))
                    .count()
            })
            .sum()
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
}

/// A wire already laid, which the ones after it go around.
struct Laid {
    thing: usize,
    points: Vec<Point>,
    extent: Extent,
}

struct Scene<'a> {
    document: &'a SchematicDocument,
    things: &'a [Thing<'a>],
    bodies: Vec<&'a Body>,
    carried: &'a [CarriedWire<'a>],
    index: Index,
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
        let mut index = Index::default();
        for (thing, places) in things.iter().map(Thing::places).enumerate() {
            let [before, after] = places;
            if before == after {
                if reach.meets(&Extent::of(before.iter().copied(), 0)) {
                    index.add(thing, before, [true, true]);
                }
                continue;
            }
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
        index.sort();
        let bodies = bodies
            .iter()
            .filter(|body| {
                let (left, top, right, bottom) = body.bounds;
                let corners = [Point::new(left, top), Point::new(right, bottom)];
                reach.meets(&Extent::of(
                    corners.into_iter().chain(body.pins.iter().copied()),
                    0,
                ))
            })
            .collect();
        Self {
            document,
            things,
            bodies,
            carried,
            index,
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
            return banded;
        }
        let mut tried = vec![banded];
        for (place, way) in strand
            .turned(self.stop(strand), self.grid)
            .into_iter()
            .enumerate()
        {
            let choice = self.judge(strand, way, Effort::Turned(place), laid, true);
            if choice.is_clear() && choice.entered == 0 {
                return choice;
            }
            tried.push(choice);
        }
        for stepping_out in [false, true] {
            let around = strand
                .around(self.goals(strand), self.grid, stepping_out)
                .into_iter()
                .map(|way| {
                    let effort = Effort::Around(
                        self.index.crossed(&way.0)
                            + laid
                                .iter()
                                .flat_map(|other| segments(&other.points))
                                .flat_map(|run| {
                                    segments(&way.0)
                                        .filter(move |own| own.intersection(&run).is_some())
                                })
                                .count(),
                        way.0.len(),
                        segments(&way.0).map(|run| i64::from(run.length())).sum(),
                    );
                    self.judge(strand, way, effort, laid, false)
                });
            tried.extend(around);
            // The turned ways are judged by the bodies they leave alone; a
            // way around must keep out of every part's.
            let best = tried
                .iter()
                .filter(|choice| choice.is_clear())
                .min_by_key(|choice| choice.rank());
            if let Some(best) = best
                && (best.entered == 0 || stepping_out)
            {
                return best.clone();
            }
        }
        let slanted = (
            strand.moved.to_vec(),
            (0..strand.moved.len()).collect::<Vec<_>>(),
        );
        tried.push(self.judge(strand, slanted, Effort::Slanted, laid, true));
        for choice in &mut tried {
            self.allow_own_net(strand, choice, laid);
        }
        tried
            .into_iter()
            .min_by_key(Choice::rank)
            .expect("the rubber band was tried")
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
        self.judge(strand, way, Effort::RubberBand, laid, true)
    }

    /// What laying `strand` this `way` does. `own_body` counts only the bodies
    /// of the parts whose pins it follows.
    fn judge(
        &self,
        strand: &Strand<'_>,
        way: Way,
        effort: Effort,
        laid: &[Laid],
        own_body: bool,
    ) -> Choice {
        let after = self.touched_after(strand, &way.0, laid);
        let joined = after
            .iter()
            .filter(|thing| strand.before.binary_search(thing).is_err())
            .filter(|thing| {
                (self.things.get(**thing)).is_none_or(|thing| !matches!(thing, Thing::Bus { .. }))
            })
            .count();
        let lost = strand
            .before
            .iter()
            .filter(|thing| match self.things.get(**thing) {
                Some(thing) => thing.is_kept(),
                None => **thing != strand.thing && laid.iter().any(|other| other.thing == **thing),
            })
            .filter(|thing| after.binary_search(thing).is_err())
            .count();
        let entered = self
            .bodies
            .iter()
            .filter(|body| {
                !own_body
                    || strand.is_new()
                    || body.moved
                        && (strand.moved.iter().zip(strand.drawn))
                            .any(|(to, from)| to != from && body.pins.contains(to))
            })
            .map(|body| {
                segments(&way.0)
                    .filter(|run| run.is_horizontal() || run.is_vertical())
                    .filter(|run| segment_enters_body(*run, body.bounds, &body.pins))
                    .count()
            })
            .sum();
        Choice {
            way,
            joined,
            lost,
            entered,
            effort,
        }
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
            .filter(|thing| nets[**thing] != nets[strand.thing])
            .filter(|thing| {
                (self.things.get(**thing)).is_none_or(|thing| !matches!(thing, Thing::Bus { .. }))
            })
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
        let wires = (self.things.iter().enumerate())
            .filter_map(|(thing, place)| match place {
                Thing::Wire { before, .. } => Some((thing, *before)),
                _ => None,
            })
            .chain(
                (self.carried.iter().enumerate())
                    .map(|(offset, wire)| (self.things.len() + offset, wire.drawn)),
            );
        for (wire, drawn) in wires {
            for thing in self.touched_before(drawn) {
                if matches!(self.things.get(thing), Some(Thing::Bus { .. })) {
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

    /// The other ways to lay the wire from where its pin is: around to one of
    /// `goals`, and on from there as drawn. `stepping_out`, it first leaves
    /// the pin by a few grid steps, so it can turn between the pin and where
    /// it goes.
    fn around(&self, goals: Vec<(Point, usize)>, grid: i32, stepping_out: bool) -> Vec<Way> {
        let backwards = self.ends_moved() == [false, true];
        let mut drawn = self.drawn.to_vec();
        let mut pin = self.moved[0];
        if backwards {
            drawn.reverse();
            pin = self.moved[self.moved.len() - 1];
        }
        let starts = if stepping_out {
            (1..=3)
                .flat_map(|step| {
                    let step = grid.saturating_mul(step);
                    [(step, 0), (-step, 0), (0, step), (0, -step)]
                })
                .map(|(x, y)| Point::new(pin.x.saturating_add(x), pin.y.saturating_add(y)))
                .collect()
        } else {
            vec![pin]
        };
        let mut routes = Vec::new();
        for start in starts {
            for (goal, rest) in &goals {
                for way in orthogonal_route_candidates(start, *goal, grid)
                    .into_iter()
                    .chain(turns_between(start, *goal, grid))
                {
                    let mut route = Vec::with_capacity(way.len() + drawn.len());
                    route.extend((start != pin).then_some(pin));
                    route.extend(way);
                    route.extend_from_slice(drawn.get(*rest..).unwrap_or_default());
                    if backwards {
                        route.reverse();
                    }
                    routes.push(route);
                }
            }
        }
        routes
            .into_iter()
            .filter(|route| !doubles_back(route))
            .filter_map(|route| {
                let straight = simplify_orthogonal_route(route.clone());
                [straight, route]
                    .into_iter()
                    .find_map(|route| self.indices_on(&route).map(|indices| (route, indices)))
            })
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

/// The square routes from `start` to `end` that turn between the two, a few
/// grid steps from either.
fn turns_between(start: Point, end: Point, grid: i32) -> Vec<Vec<Point>> {
    let places = |from: i32, to: i32| {
        let step = (to - from).signum() * grid;
        let apart = to.abs_diff(from);
        (1..=MAX_SHOVE_LANES)
            .take_while(move |lane| grid.unsigned_abs().saturating_mul(lane.unsigned_abs()) < apart)
            .flat_map(move |lane| [from + step * lane, to - step * lane])
    };
    if start.x == end.x || start.y == end.y {
        return Vec::new();
    }
    places(start.x, end.x)
        .map(|x| vec![start, Point::new(x, start.y), Point::new(x, end.y), end])
        .chain(
            places(start.y, end.y)
                .map(|y| vec![start, Point::new(start.x, y), Point::new(end.x, y), end]),
        )
        .collect()
}
