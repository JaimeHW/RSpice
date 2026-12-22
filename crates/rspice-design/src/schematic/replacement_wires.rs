//! The wires of a replaced part, laid so that each ends on its own pin and
//! joins nothing it did not join before.
//!
//! A wire is laid as a rubber band where that touches nothing new. Where it
//! would, it goes around: over the lanes a moved part's wires are shoved to,
//! from the pin to where the wire is next joined or turns. [`nets_are_kept`]
//! then asks the drawing's one connectivity extraction whether the
//! replacement changed what is connected to what.

use std::collections::{HashMap, HashSet};

use rspice_design_model::Point;

use super::component::{Component, LibraryCellInstance};
use super::document::SchematicDocument;
use super::movement::{
    MAX_SHOVE_LANES, orthogonal_route_candidates, segment_enters_component_body,
    simplify_orthogonal_route,
};
use super::replacement::{SchematicReplacementError, SchematicReplacementWireEdit};
use super::wire::{WireConnection, WireSegment};
use super::wire_edit::folds_back;
use crate::connectivity::{extract, net_at_schematic_point};
use crate::resolved_symbol::ResolvedCellSymbol;

/// A pin of the new part: where the pin it takes over from stood, if it
/// takes over from one, and where it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MovedPin {
    pub(super) name: String,
    pub(super) from: Option<Point>,
    pub(super) to: Point,
}

/// A wire's vertices, or one point something stands at, before and after the
/// replacement; no points where it is not there.
struct Shape {
    before: Vec<Point>,
    after: Vec<Point>,
}

impl Shape {
    fn still(points: &[Point]) -> Self {
        Self {
            before: points.to_vec(),
            after: points.to_vec(),
        }
    }

    /// Whether the two touch after the replacement exactly when they did
    /// before.
    fn keeps(&self, other: &Self) -> bool {
        touch(&self.before, &other.before) == touch(&self.after, &other.after)
    }
}

/// Whether two wires join: a vertex of either stands on the other. Wires that
/// only cross do not.
fn touch(one: &[Point], two: &[Point]) -> bool {
    one.iter().any(|point| stands_on(two, *point)) || two.iter().any(|point| stands_on(one, *point))
}

fn stands_on(line: &[Point], point: Point) -> bool {
    line.contains(&point) || segments(line).any(|run| run.contains_point(point))
}

fn segments(line: &[Point]) -> impl Iterator<Item = WireSegment> + '_ {
    line.windows(2)
        .map(|pair| WireSegment::new(pair[0], pair[1]))
}

/// The part of the sheet a replacement's wires can reach.
#[derive(Clone, Copy)]
struct Reach {
    low: Point,
    high: Point,
}

impl Reach {
    fn of(points: impl Iterator<Item = Point>, margin: i32) -> Self {
        let mut reach = Self {
            low: Point::new(i32::MAX, i32::MAX),
            high: Point::new(i32::MIN, i32::MIN),
        };
        for point in points {
            reach.low = Point::new(reach.low.x.min(point.x), reach.low.y.min(point.y));
            reach.high = Point::new(reach.high.x.max(point.x), reach.high.y.max(point.y));
        }
        reach.low = Point::new(
            reach.low.x.saturating_sub(margin),
            reach.low.y.saturating_sub(margin),
        );
        reach.high = Point::new(
            reach.high.x.saturating_add(margin),
            reach.high.y.saturating_add(margin),
        );
        reach
    }

    fn meets(&self, points: &[Point]) -> bool {
        let other = Self::of(points.iter().copied(), 0);
        self.low.x <= other.high.x
            && other.low.x <= self.high.x
            && self.low.y <= other.high.y
            && other.low.y <= self.high.y
    }
}

/// A wire that ends on the replaced part.
struct OwnWire<'a> {
    id: u64,
    /// The pin a refusal of this wire names.
    terminal: &'a str,
    drawn: &'a [Point],
    /// Which of its ends stand on the part.
    ends: [bool; 2],
    /// Its vertices that a connection names, which stay vertices.
    named: Vec<usize>,
    laid: Vec<Point>,
    /// Where each drawn vertex went.
    indices: Vec<usize>,
}

impl OwnWire<'_> {
    fn shape(&self, laid: &[Point]) -> Shape {
        Shape {
            before: self.drawn.to_vec(),
            after: laid.to_vec(),
        }
    }

    /// The other ways to lay the wire from where its pin is: around to the
    /// next thing it is joined to, or to one of its next corners, and on from
    /// there as drawn. `stepping_out`, it first leaves the pin by a few grid
    /// steps, so it can turn between the pin and where it goes.
    fn detours(
        &self,
        around: &[Shape],
        grid: i32,
        stepping_out: bool,
    ) -> Vec<(Vec<Point>, Vec<usize>)> {
        let last = self.drawn.len() - 1;
        let backwards = self.ends == [false, true];
        let mut drawn = self.drawn.to_vec();
        let mut laid = self.laid.clone();
        if backwards {
            drawn.reverse();
            laid.reverse();
        }
        let pin = laid[0];
        let goals = if self.ends == [true, true] {
            vec![(laid[laid.len() - 1], drawn.len())]
        } else {
            let joined = (around.iter())
                .flat_map(|shape| &shape.before)
                .filter(|point| **point != drawn[0] && stands_on(&drawn[..2], **point))
                .min_by_key(|point| point.manhattan_distance(drawn[0]))
                .map(|point| (*point, 1));
            let corners = (1..=last.min(3)).map(|corner| (drawn[corner], corner + 1));
            joined.into_iter().chain(corners).collect()
        };
        let starts = if stepping_out {
            (1..=3)
                .flat_map(|step| {
                    let step = grid * step;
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
                for way in orthogonal_route_candidates(start, *goal, grid) {
                    let mut route = Vec::with_capacity(way.len() + drawn.len());
                    route.extend((start != pin).then_some(pin));
                    route.extend(way);
                    route.extend_from_slice(&drawn[*rest..]);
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

/// Lay the replaced part's wires so that each ends on the pin of `replacement`
/// that takes its own over, from the rubber bands in `edits`, and check that
/// no pin and no wire touches anything it did not touch before. `records`
/// says which wires those are.
pub(super) fn lay_wires(
    document: &SchematicDocument,
    records: &[WireConnection],
    replacement: &Component,
    pins: &[MovedPin],
    label_moves: &[(u64, Point)],
    edits: &mut Vec<SchematicReplacementWireEdit>,
) -> Result<(), SchematicReplacementError> {
    let own = own_wires(document, records, replacement.id, edits);
    let grid = document.grid_size.max(1);
    let reach = Reach::of(
        (own.iter())
            .flat_map(|wire| wire.drawn.iter().chain(&wire.laid).copied())
            .chain(
                pins.iter()
                    .flat_map(|pin| pin.from.into_iter().chain([pin.to])),
            ),
        grid.saturating_mul(MAX_SHOVE_LANES + 1),
    );
    let pin_shapes = pins
        .iter()
        .map(|pin| Shape {
            before: pin.from.into_iter().collect(),
            after: vec![pin.to],
        })
        .collect::<Vec<_>>();
    let mut around = standing_shapes(document, &own, label_moves, reach);
    for (pin, shape) in pins.iter().zip(&pin_shapes) {
        if !around.iter().all(|other| shape.keeps(other)) {
            return Err(SchematicReplacementError::FixedElectricalAnchor {
                terminal: pin.name.clone(),
            });
        }
    }
    let others = (document.components.iter())
        .filter(|other| other.id != source.id)
        .map(|other| {
            let places = (other.terminal_positions().into_iter())
                .map(|(_, place)| place)
                .collect::<Vec<_>>();
            (other, places)
        })
        .filter(|(other, places)| {
            let (left, top, right, bottom) = other.bounding_box();
            reach.meets(places) || reach.meets(&[Point::new(left, top), Point::new(right, bottom)])
        })
        .collect::<Vec<_>>();
    around.extend(pin_shapes);
    around.extend(
        (others.iter()).flat_map(|(_, places)| places.iter().map(|place| Shape::still(&[*place]))),
    );

    // The wires that can stay as they are go first, so the ones that must go
    // around go around them too.
    let (mut laid, waiting) = own.into_iter().fold(
        (Vec::<OwnWire<'_>>::new(), Vec::new()),
        |(mut laid, mut waiting), wire| {
            let shape = wire.shape(&wire.laid);
            if around.iter().all(|other| shape.keeps(other)) {
                around.push(shape);
                laid.push(wire);
            } else {
                waiting.push(wire);
            }
            (laid, waiting)
        },
    );
    let bodies = {
        let places = pins.iter().map(|pin| pin.to).collect::<Vec<_>>();
        std::iter::once((replacement, places))
            .chain(others)
            .collect::<Vec<_>>()
    };
    for mut wire in waiting {
        let crossed = |route: &[Point]| {
            (around.iter())
                .flat_map(|other| segments(&other.after))
                .flat_map(|run| segments(route).filter(move |own| own.intersection(&run).is_some()))
                .count()
        };
        let entered = |route: &[Point]| {
            (bodies.iter())
                .flat_map(|(part, pins)| {
                    segments(route).filter(|run| segment_enters_component_body(*run, part, pins))
                })
                .count()
        };
        let length = |route: &[Point]| {
            segments(route)
                .map(|run| i64::from(run.length()))
                .sum::<i64>()
        };
        let best = [false, true].into_iter().find_map(|stepping_out| {
            wire.detours(&around, grid, stepping_out)
                .into_iter()
                .filter(|(route, _)| {
                    let shape = wire.shape(route);
                    around.iter().all(|other| shape.keeps(other))
                })
                .min_by_key(|(route, _)| {
                    (entered(route), crossed(route), route.len(), length(route))
                })
        });
        let Some((route, indices)) = best else {
            return Err(SchematicReplacementError::FixedElectricalAnchor {
                terminal: wire.terminal.to_owned(),
            });
        };
        wire.laid = route;
        wire.indices = indices;
        around.push(wire.shape(&wire.laid));
        laid.push(wire);
    }
    laid.sort_by_key(|wire| wire.id);
    *edits = laid
        .into_iter()
        .filter(|wire| wire.laid != wire.drawn)
        .map(|wire| SchematicReplacementWireEdit {
            wire_id: wire.id,
            original_points: wire.drawn.to_vec(),
            replacement_points: wire.laid,
            point_indices: wire.indices,
        })
        .collect();
    Ok(())
}

/// Every wire with an end on the part `id`, laid as `edits` has it.
fn own_wires<'a>(
    document: &'a SchematicDocument,
    records: &'a [WireConnection],
    id: u64,
    edits: &[SchematicReplacementWireEdit],
) -> Vec<OwnWire<'a>> {
    let mut own = Vec::<OwnWire<'a>>::new();
    for connection in records {
        if connection.component_id != id {
            continue;
        }
        let known = own.iter().position(|wire| wire.id == connection.wire_id);
        let at = known.or_else(|| {
            let wire = (document.wires.iter()).find(|wire| wire.id == connection.wire_id)?;
            let edit = edits.iter().find(|edit| edit.wire_id == wire.id);
            own.push(OwnWire {
                id: wire.id,
                terminal: &connection.terminal_name,
                drawn: &wire.points,
                ends: [false; 2],
                named: (records.iter())
                    .filter(|connection| connection.wire_id == wire.id)
                    .map(|connection| connection.point_index)
                    .collect(),
                laid: edit.map_or_else(
                    || wire.points.clone(),
                    |edit| edit.replacement_points.clone(),
                ),
                indices: edit.map_or_else(
                    || (0..wire.points.len()).collect(),
                    |edit| edit.point_indices.clone(),
                ),
            });
            Some(own.len() - 1)
        });
        if let Some(wire) = at.map(|at| &mut own[at]) {
            wire.ends[0] |= connection.point_index == 0;
            wire.ends[1] |= connection.point_index + 1 == wire.drawn.len();
        }
    }
    own.retain(|wire| wire.drawn.len() >= 2 && wire.ends != [false; 2]);
    own
}

/// What stands within `reach` besides the parts: the other wires, the buses,
/// and the dots, labels and bus taps, a label on a pin at the place it goes
/// to with the pin.
fn standing_shapes(
    document: &SchematicDocument,
    own: &[OwnWire<'_>],
    label_moves: &[(u64, Point)],
    reach: Reach,
) -> Vec<Shape> {
    let wires = (document.wires.iter())
        .filter(|wire| !own.iter().any(|own| own.id == wire.id))
        .map(|wire| wire.points.as_slice());
    let buses = document.buses.iter().map(|bus| bus.points.as_slice());
    let mut shapes = wires
        .chain(buses)
        .filter(|points| reach.meets(points))
        .map(Shape::still)
        .collect::<Vec<_>>();
    let dots = document.junctions.iter().map(|dot| dot.pos);
    let taps = (document.bus_taps.iter()).flat_map(|tap| [tap.connection_point, tap.bus_point]);
    shapes.extend(
        dots.chain(taps)
            .filter(|place| reach.meets(&[*place]))
            .map(|place| Shape::still(&[place])),
    );
    shapes.extend(
        (document.net_labels.iter())
            .filter(|label| reach.meets(&[label.pos]))
            .map(|label| {
                let moved = label_moves.iter().find(|(id, _)| *id == label.id);
                Shape {
                    before: vec![label.pos],
                    after: vec![moved.map_or(label.pos, |(_, to)| *to)],
                }
            }),
    );
    shapes
}

/// Whether the same things are connected in `after` as in `before`, where the
/// pins `replaced` gives for each replaced part by its id stand in for the
/// ones they took over from: no net joined to another, none parted, and
/// nothing on a pin only the new part has.
pub(super) fn nets_are_kept(
    before: &SchematicDocument,
    after: &SchematicDocument,
    replaced: &[(u64, Vec<MovedPin>)],
    resolve: &dyn Fn(&LibraryCellInstance) -> Option<ResolvedCellSymbol>,
) -> bool {
    let parts = replaced.iter().map(|(id, _)| *id).collect::<HashSet<_>>();
    let pins = || replaced.iter().flat_map(|(_, pins)| pins);
    connected(before, pins().map(|pin| pin.from), &parts, resolve)
        == connected(after, pins().map(|pin| Some(pin.to)), &parts, resolve)
}

/// For each of `pins`, then each wire, label, bus tap and pin of another
/// part, the first of them all on the same net: alike for two drawings
/// exactly when they connect the same things.
fn connected(
    document: &SchematicDocument,
    pins: impl Iterator<Item = Option<Point>>,
    replaced: &HashSet<u64>,
    resolve: &dyn Fn(&LibraryCellInstance) -> Option<ResolvedCellSymbol>,
) -> Vec<usize> {
    let found = extract(document, resolve, |_| None);
    let net_at = |point: Point| {
        found.point_to_net.get(&point).copied().or_else(|| {
            net_at_schematic_point(document, &found.nets, &found.point_to_net, point)
                .map(|net| net.id)
        })
    };
    let of_wire = (found.nets.iter())
        .flat_map(|net| net.wires.iter().map(|wire| (*wire, net.id)))
        .collect::<HashMap<_, _>>();
    let mut first = HashMap::new();
    pins.map(|place| net_at(place?))
        .chain((document.wires.iter()).map(|wire| of_wire.get(&wire.id).copied()))
        .chain(document.net_labels.iter().map(|label| net_at(label.pos)))
        .chain((document.bus_taps.iter()).map(|tap| net_at(tap.connection_point)))
        .chain(
            (found.terminals.iter())
                .filter(|terminal| !replaced.contains(&terminal.component_id))
                .map(|terminal| net_at(terminal.point)),
        )
        .enumerate()
        .map(|(index, net)| net.map_or(index, |net| *first.entry(net).or_insert(index)))
        .collect()
}

#[cfg(test)]
mod tests;
