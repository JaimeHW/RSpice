//! Where a part can be set down so that it touches nothing it was not
//! connected to and covers nothing it did not cover, nearest first.
//!
//! Each thing near the part rules out a box of offsets, so a place is ruled
//! out by looking at what stands there once, not by laying the wires to it.

use rspice_design_model::Point;

use super::component::Component;
use super::kept_nets::KeptNets;
use super::moved_pins::MovedPin;
use super::movement::DragBaseline;
use super::owned::SheetRoom;
use super::wire::Wire;
use crate::fast_hash::FastSet;

/// How many grid steps out the first look goes. Each further one goes twice
/// as far.
const FIRST_LOOK: i64 = 16;

/// How many grid steps out the last look goes at most, for what it costs to
/// look: past it only the place beyond everything drawn is left.
const LAST_LOOK: i64 = 2048;

/// A box of places or of offsets, its edges included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Region {
    left: i64,
    top: i64,
    right: i64,
    bottom: i64,
}

impl Region {
    /// The box `(left, top, right, bottom)`.
    fn of_bounds((left, top, right, bottom): (i32, i32, i32, i32)) -> Self {
        Self {
            left: left.min(right).into(),
            top: top.min(bottom).into(),
            right: left.max(right).into(),
            bottom: top.max(bottom).into(),
        }
    }

    fn between(a: Point, b: Point) -> Self {
        Self::of_bounds((a.x, a.y, b.x, b.y))
    }

    fn with(self, points: impl IntoIterator<Item = Point>) -> Self {
        points.into_iter().fold(self, |region, point| {
            region.around(Self::between(point, point))
        })
    }

    /// The smallest box around both.
    fn around(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    fn meets(self, other: Self) -> bool {
        self.left <= other.right
            && other.left <= self.right
            && self.top <= other.bottom
            && other.top <= self.bottom
    }

    fn holds(self, other: Self) -> bool {
        self.left <= other.left
            && self.top <= other.top
            && self.right >= other.right
            && self.bottom >= other.bottom
    }

    /// The offsets at which this meets `other`.
    fn onto(self, other: Self) -> Self {
        Self {
            left: other.left - self.right,
            top: other.top - self.bottom,
            right: other.right - self.left,
            bottom: other.bottom - self.top,
        }
    }

    fn moved(self, x: i64, y: i64) -> Self {
        Self {
            left: self.left + x,
            top: self.top + y,
            right: self.right + x,
            bottom: self.bottom + y,
        }
    }
}

/// A part an edit redrew, among what stands around it.
pub(super) struct ClearPlaces {
    grid: i64,
    /// The redrawn part with its pins.
    extent: Region,
    body: Region,
    /// Each of its pins, with the net it was on.
    pins: Vec<(Region, Option<usize>)>,
    /// How far each pin something was wired to went.
    wired: Vec<(i64, i64)>,
    /// What a pin would be connected to by standing on it, with its net.
    contacts: Vec<(Region, Option<usize>)>,
    /// What the part with its pins must not cover.
    parts: Vec<Region>,
    /// What its body must not cover.
    lines: Vec<Region>,
    /// The sheet's room and its title block, when the part stood clear in it.
    room: Option<(Region, Option<Region>)>,
}

impl ClearPlaces {
    /// `part` as the edit drew it, where it stands, with the pins `moved`, in
    /// the drawing `before` the edit, whose nets are `nets`. A part that
    /// stood in the `room` of its sheet is kept in it while there is a place.
    pub(super) fn of(
        before: DragBaseline<'_>,
        nets: &KeptNets,
        (part, moved): (&Component, &[MovedPin]),
        room: Option<SheetRoom>,
        grid: i32,
        mut pins_of: impl FnMut(&Component) -> Vec<Point>,
    ) -> Self {
        let body = Region::of_bounds(part.bounding_box());
        let extent = body.with(moved.iter().filter_map(|pin| pin.after));
        let placed = before.components.iter().find(|other| other.id == part.id);
        let stood = placed.map_or(extent, |placed| Region::of_bounds(placed.bounding_box()));
        let stood_with_pins = stood.with(moved.iter().filter_map(|pin| pin.before));
        // What was wired to a pin the part still has goes with the pin.
        let carried = moved
            .iter()
            .filter(|pin| pin.after.is_some())
            .filter_map(|pin| pin.before)
            .collect::<FastSet<_>>();
        let hangs = |wire: &&Wire| wire.points.iter().any(|point| carried.contains(point));

        let mut contacts = Vec::new();
        let mut parts = Vec::new();
        for other in before.components.iter().filter(|other| other.id != part.id) {
            let pins = pins_of(other);
            contacts.extend(
                pins.iter()
                    .map(|&pin| (Region::between(pin, pin), nets.net_at(pin))),
            );
            parts.push(Region::of_bounds(other.bounding_box()).with(pins));
        }
        let mut lines = Vec::new();
        for wire in before.wires.iter().filter(|wire| !hangs(wire)) {
            let net = wire.points.first().and_then(|point| nets.net_at(*point));
            for run in wire.points.windows(2) {
                let region = Region::between(run[0], run[1]);
                lines.push(region);
                // Whether a pin stands on a slanted run is left to the
                // comparison of the nets.
                if run[0].x == run[1].x || run[0].y == run[1].y {
                    contacts.push((region, net));
                }
            }
        }
        for bus in before.buses {
            for run in bus.points.windows(2) {
                let region = Region::between(run[0], run[1]);
                lines.push(region);
                contacts.push((region, None));
            }
        }
        let labels = before.net_labels.iter().map(|label| label.pos);
        let taps = before.bus_taps.iter().map(|tap| tap.connection_point);
        for at in labels.chain(taps).filter(|at| !carried.contains(at)) {
            let region = Region::between(at, at);
            lines.push(region);
            contacts.push((region, nets.net_at(at)));
        }
        // What the part covered as it was drawn it may cover again.
        parts.retain(|other| !other.meets(stood_with_pins));
        lines.retain(|line| !line.meets(stood));

        let wired_ends = before
            .wires
            .iter()
            .filter(hangs)
            .flat_map(|wire| wire.points.iter().copied())
            .chain(before.net_labels.iter().map(|label| label.pos))
            .collect::<FastSet<_>>();
        Self {
            grid: grid.max(1).into(),
            extent,
            body,
            pins: moved
                .iter()
                .filter_map(|pin| {
                    let after = pin.after?;
                    let net = pin.before.and_then(|before| nets.net_at(before));
                    Some((Region::between(after, after), net))
                })
                .collect(),
            wired: moved
                .iter()
                .filter_map(|pin| {
                    let (from, to) = (pin.before?, pin.after?);
                    let step = |from: i32, to: i32| i64::from(to) - i64::from(from);
                    wired_ends
                        .contains(&from)
                        .then(|| (step(from.x, to.x), step(from.y, to.y)))
                })
                .collect(),
            contacts,
            parts,
            lines,
            room: room
                .map(|room| {
                    let block = room.title_block.map(Region::of_bounds);
                    (Region::of_bounds(room.area), block)
                })
                .filter(|room| has_room(room, stood_with_pins)),
        }
    }

    /// The offsets at which the part is clear, the nearest first: in the room
    /// of its sheet, then anywhere, as far out as it takes to get past
    /// everything drawn. Of two as near, the one that leaves more wires as
    /// they are comes first.
    pub(super) fn nearest_first(&self) -> impl Iterator<Item = Point> + '_ {
        let beyond = self.beyond();
        let steps = i64::from(beyond.x.abs().max(beyond.y.abs())) / self.grid;
        let reach = steps.min(LAST_LOOK);
        let looks = std::iter::successors(Some((0, FIRST_LOOK.min(reach))), move |&(_, out)| {
            (out < reach).then_some((out, out.saturating_mul(2).min(reach)))
        });
        let passes = [Some(true), self.room.map(|_| false)];
        passes
            .into_iter()
            .flatten()
            .flat_map(move |in_room| looks.clone().map(move |look| (in_room, look)))
            .flat_map(move |(in_room, look)| self.ring(in_room, look))
    }

    /// The shortest way past everything drawn, level or upright.
    pub(super) fn beyond(&self) -> Point {
        let drawn = self.contacts.iter().map(|(region, _)| *region);
        let drawn = drawn
            .chain(self.parts.iter().copied())
            .reduce(Region::around);
        let onto = self.extent.onto(drawn.unwrap_or(self.extent));
        let past = |distance: i64| {
            let steps = distance.max(0) / self.grid + 1;
            i32::try_from(steps * self.grid).unwrap_or_default()
        };
        [
            Point::new(-past(-onto.left), 0),
            Point::new(0, -past(-onto.top)),
            Point::new(past(onto.right), 0),
            Point::new(0, past(onto.bottom)),
        ]
        .into_iter()
        .min_by_key(|by| by.x.abs().max(by.y.abs()))
        .expect("four ways past it")
    }

    /// The clear offsets more than `from` and at most `to` grid steps away,
    /// in the room of the sheet or outside it.
    fn ring(&self, in_room: bool, (from, to): (i64, i64)) -> Vec<Point> {
        let mut look = Look::new(to, self.grid);
        for &(contact, net) in &self.contacts {
            for &(pin, own) in &self.pins {
                if net.is_none() || net != own {
                    look.rule_out(pin.onto(contact));
                }
            }
        }
        for &other in &self.parts {
            look.rule_out(self.extent.onto(other));
        }
        for &line in &self.lines {
            look.rule_out(self.body.onto(line));
        }
        let mut clear = look
            .left()
            .into_iter()
            .filter_map(|(x, y)| {
                let away = x * x + y * y;
                if away <= from * from || away > to * to {
                    return None;
                }
                let (x, y) = (x * self.grid, y * self.grid);
                let room = self.room.as_ref();
                if room.is_none_or(|room| has_room(room, self.extent.moved(x, y))) != in_room {
                    return None;
                }
                let moved = self
                    .wired
                    .iter()
                    .filter(|&&(across, down)| (across + x, down + y) != (0, 0))
                    .count();
                let by = Point::new(i32::try_from(x).ok()?, i32::try_from(y).ok()?);
                Some(((away, moved), by))
            })
            .collect::<Vec<_>>();
        clear.sort_by_key(|&(rank, _)| rank);
        clear.into_iter().map(|(_, by)| by).collect()
    }
}

/// Whether a part stands clear in the room of a sheet.
fn has_room((area, title_block): &(Region, Option<Region>), part: Region) -> bool {
    area.holds(part) && !title_block.is_some_and(|block| block.meets(part))
}

/// The offsets up to some grid steps away on either side, and how many things
/// rule each out: kept as the differences from one to the next until they are
/// all in.
struct Look {
    steps: i64,
    grid: i64,
    differences: Vec<i32>,
}

impl Look {
    fn new(steps: i64, grid: i64) -> Self {
        let width = usize::try_from(2 * steps + 2).unwrap_or_default();
        Self {
            steps,
            grid,
            differences: vec![0; width * width],
        }
    }

    fn width(&self) -> i64 {
        2 * self.steps + 2
    }

    fn rule_out(&mut self, offsets: Region) {
        let first = |at: i64| at.div_euclid(self.grid) + i64::from(at.rem_euclid(self.grid) > 0);
        let last = |at: i64| at.div_euclid(self.grid);
        let left = first(offsets.left).max(-self.steps);
        let right = last(offsets.right).min(self.steps);
        let top = first(offsets.top).max(-self.steps);
        let bottom = last(offsets.bottom).min(self.steps);
        if left > right || top > bottom {
            return;
        }
        let (width, steps) = (self.width(), self.steps);
        let mut add = |x: i64, y: i64, by: i32| {
            let cell = (y + steps) * width + x + steps;
            self.differences[cell as usize] += by;
        };
        add(left, top, 1);
        add(right + 1, top, -1);
        add(left, bottom + 1, -1);
        add(right + 1, bottom + 1, 1);
    }

    /// The offsets nothing rules out, in grid steps, by row.
    fn left(mut self) -> Vec<(i64, i64)> {
        let width = self.width() as usize;
        let mut clear = Vec::new();
        for row in 0..width - 1 {
            let mut along = 0;
            for column in 0..width - 1 {
                let cell = row * width + column;
                along += self.differences[cell];
                let above = if row > 0 {
                    self.differences[cell - width]
                } else {
                    0
                };
                self.differences[cell] = along + above;
                if self.differences[cell] == 0 {
                    clear.push((column as i64 - self.steps, row as i64 - self.steps));
                }
            }
        }
        clear
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_look_leaves_what_no_box_holds() {
        let mut look = Look::new(2, 10);
        // Everything left of the middle, a row, and one that ends between
        // two steps.
        for (left, top, right, bottom) in [
            (-100, -100, -1, 100),
            (0, 10, 100, 10),
            (1, -9, 19, -1),
            (5, -20, 15, -15),
        ] {
            look.rule_out(Region::of_bounds((left, top, right, bottom)));
        }
        assert_eq!(
            look.left(),
            [
                (0, -2),
                (2, -2),
                (0, -1),
                (1, -1),
                (2, -1),
                (0, 0),
                (1, 0),
                (2, 0),
                (0, 2),
                (1, 2),
                (2, 2)
            ]
        );
    }
}
