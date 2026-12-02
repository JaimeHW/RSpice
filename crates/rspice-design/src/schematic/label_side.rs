//! Which side of its point a net label put down on a pin or a wire end
//! letters its name on.
//!
//! A name stands away from what its label connects to, as KiCad turns a
//! label to the pin it is put on: left of a pin that points left, right of
//! one that points right, over a pin that points up and under one that
//! points down; past the end of a wire, away from the way the wire runs. A
//! label on the middle of a wire, or where things reach it from more than
//! one side, is not settled here and keeps the side it has. The side is
//! stored on the label, so the Inspector can still stand the name elsewhere.

use super::{component::Component, document::SchematicDocument, net_label::NetLabelSide};
use crate::resolved_symbol::ResolvedCellSymbol;
use crate::symbol_generation::inward_step;
use rspice_design_model::Point;

/// The side a net label at `at` letters its name on, away from the pin or
/// wire end it stands on. `None` where nothing settles it: the middle of a
/// wire, a point things reach from more than one side, or open sheet.
///
/// `symbol` gives the authored symbol a library cell instance is drawn
/// with, as the canvas resolves it, so the pin is judged where it is drawn.
pub fn net_label_side_at<'s>(
    document: &SchematicDocument,
    at: Point,
    symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
) -> Option<NetLabelSide> {
    let leads: Vec<Point> = document
        .components
        .iter()
        .filter_map(|component| pin_lead_at(component, symbol(component), at))
        .collect();
    let runs = conductor_runs_at(document, at);
    if let Some((&inward, others)) = leads.split_first() {
        // Pins that meet from different sides leave no side clear of them.
        if others.iter().any(|lead| *lead != inward) {
            return None;
        }
        let side = away_from(inward);
        // A name centred over a pin would stand on a wire that runs on up
        // from it. A name read to the right stands above its point and
        // clear of the line through it, so there it is clear of both the
        // wire and the body below.
        if side == NetLabelSide::Above && runs.contains(&Point::new(0, -1)) {
            return Some(NetLabelSide::Right);
        }
        return Some(side);
    }
    let (&first, others) = runs.split_first()?;
    others
        .iter()
        .all(|run| *run == first)
        .then(|| away_from(first))
}

/// The side a name stands on to read away from something that reaches its
/// point from `reach`, a unit step along one axis.
fn away_from(reach: Point) -> NetLabelSide {
    match (reach.x, reach.y) {
        (1, _) => NetLabelSide::Left,
        (-1, _) => NetLabelSide::Right,
        (_, 1) => NetLabelSide::Above,
        _ => NetLabelSide::Below,
    }
}

/// The unit step along the axis `reach` mostly runs on, or `None` for no
/// reach at all.
fn unit_step(reach: Point) -> Option<Point> {
    match (
        reach.x.abs() >= reach.y.abs(),
        reach.x.signum(),
        reach.y.signum(),
    ) {
        (true, 0, _) => None,
        (true, x, _) => Some(Point::new(x, 0)),
        (false, _, y) => Some(Point::new(0, y)),
    }
}

/// The way `component`'s lead runs from a pin whose end is at `at` into its
/// body, as a unit step; `None` when no pin of it ends there.
///
/// A pin drawn by a symbol, authored or generated, runs in from the edge it
/// is drawn against, turned with the instance. A part drawn from its kind
/// has its leads run from each pin toward the middle of its body.
fn pin_lead_at(
    component: &Component,
    symbol: Option<&ResolvedCellSymbol>,
    at: Point,
) -> Option<Point> {
    if !component
        .terminal_positions_resolved(symbol)
        .iter()
        .any(|(_, tip)| *tip == at)
    {
        return None;
    }
    let world = |offset: Point| component.pos + component.transform_point(offset);
    let drawn =
        component
            .source_symbol()
            .or(symbol
                .filter(|_| component.kind == super::component_type::ComponentType::CellInstance));
    let side = drawn
        .and_then(|symbol| {
            symbol
                .connectable_pins()
                .find(|pin| world(symbol.effective_pin_offset(pin)) == at)
                .map(|pin| pin.side)
        })
        .or_else(|| {
            component
                .library_cell
                .is_some()
                .then(|| component.instance_block_pins())
                .into_iter()
                .flatten()
                .find(|pin| world(pin.offset) == at)
                .map(|pin| pin.side)
        });
    if let Some(side) = side {
        return unit_step(component.transform_point(inward_step(side)));
    }
    let (min_x, min_y, max_x, max_y) = component.bounding_box();
    let middle = Point::new(min_x + (max_x - min_x) / 2, min_y + (max_y - min_y) / 2);
    unit_step(middle - at)
}

/// The ways the wires and buses that meet `at` run from it, each a unit
/// step: one for an end, both ways along one that `at` stands in the middle
/// of.
fn conductor_runs_at(document: &SchematicDocument, at: Point) -> Vec<Point> {
    let mut runs = Vec::new();
    let polylines = document
        .wires
        .iter()
        .map(|wire| wire.points.as_slice())
        .chain(document.buses.iter().map(|bus| bus.points.as_slice()));
    for points in polylines {
        for pair in points.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if a == b {
                continue;
            }
            if a == at {
                runs.extend(unit_step(b - at));
            } else if b == at {
                runs.extend(unit_step(a - at));
            } else if strictly_between(a, b, at) {
                runs.extend(unit_step(a - at));
                runs.extend(unit_step(b - at));
            }
        }
    }
    runs
}

/// Whether `at` lies on the segment from `a` to `b`, short of either end.
fn strictly_between(a: Point, b: Point, at: Point) -> bool {
    let (ax, ay) = (i64::from(a.x), i64::from(a.y));
    let (bx, by) = (i64::from(b.x), i64::from(b.y));
    let (px, py) = (i64::from(at.x), i64::from(at.y));
    let cross = (bx - ax) * (py - ay) - (by - ay) * (px - ax);
    if cross != 0 {
        return false;
    }
    let along = (px - ax) * (bx - ax) + (py - ay) * (by - ay);
    let length = (bx - ax) * (bx - ax) + (by - ay) * (by - ay);
    along > 0 && along < length
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::component_type::ComponentType;
    use crate::schematic::functional_catalog::{functional_library_binding, functional_part};
    use crate::schematic::rotation::Rotation;
    use crate::schematic::wire::Wire;

    fn op_amp(rotation: Rotation) -> Component {
        let descriptor = functional_part("rspice.functional.opamp").expect("the shipped op-amp");
        let mut part = Component::new(1, ComponentType::CellInstance, Point::new(200, 200));
        part.rotation = rotation;
        part.library_cell = Some(functional_library_binding(descriptor));
        part
    }

    fn sheet(components: Vec<Component>, wires: Vec<Wire>) -> SchematicDocument {
        SchematicDocument {
            components,
            wires,
            ..SchematicDocument::default()
        }
    }

    fn side(document: &SchematicDocument, at: Point) -> Option<NetLabelSide> {
        net_label_side_at(document, at, |_| None)
    }

    /// The pin ends of `part` at the far left, far right, top and bottom of
    /// its turned body.
    fn extreme_pins(part: &Component) -> [Point; 4] {
        let tips: Vec<Point> = part
            .terminal_positions_resolved(None)
            .into_iter()
            .map(|(_, tip)| tip)
            .collect();
        let by = |key: fn(&Point) -> i32| {
            let lowest = tips.iter().copied().min_by_key(key).expect("pins");
            let highest = tips.iter().copied().max_by_key(key).expect("pins");
            (lowest, highest)
        };
        let (left, right) = by(|tip| tip.x);
        let (top, bottom) = by(|tip| tip.y);
        [left, right, top, bottom]
    }

    /// A label put on a pin reads away from the body: left of a pin that
    /// points left, right of one that points right, over one that points up
    /// and under one that points down, however the part is turned.
    #[test]
    fn a_label_on_a_pin_reads_away_from_the_body() {
        for rotation in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
            let part = op_amp(rotation);
            let [left, right, top, bottom] = extreme_pins(&part);
            let document = sheet(vec![part], Vec::new());
            for (pin, expected) in [
                (left, NetLabelSide::Left),
                (right, NetLabelSide::Right),
                (top, NetLabelSide::Above),
                (bottom, NetLabelSide::Below),
            ] {
                assert_eq!(
                    side(&document, pin),
                    Some(expected),
                    "{rotation:?}: the label on {pin:?}"
                );
            }
        }
    }

    /// A part drawn from its kind has its leads run in toward its middle: a
    /// resistor lying down takes names left and right of its ends, and stood
    /// up, over its top and under its foot.
    #[test]
    fn a_label_on_a_kind_drawn_parts_pin_reads_away_from_its_middle() {
        for (rotation, first, second) in [
            (Rotation::R0, NetLabelSide::Left, NetLabelSide::Right),
            (Rotation::R90, NetLabelSide::Above, NetLabelSide::Below),
        ] {
            let mut resistor = Component::new(2, ComponentType::Resistor, Point::new(100, 100));
            resistor.rotation = rotation;
            let tips: Vec<Point> = resistor
                .terminal_positions()
                .into_iter()
                .map(|(_, tip)| tip)
                .collect();
            let document = sheet(vec![resistor], Vec::new());
            assert_eq!(side(&document, tips[0]), Some(first), "{rotation:?}");
            assert_eq!(side(&document, tips[1]), Some(second), "{rotation:?}");
        }
    }

    /// A label on the end of a wire reads away from the way the wire runs;
    /// one on its middle, or at a corner, is not settled and keeps its side.
    #[test]
    fn a_label_on_a_wire_end_reads_away_from_the_wire_and_one_on_its_middle_is_unsettled() {
        let document = sheet(
            Vec::new(),
            vec![
                Wire::new(1, vec![Point::new(0, 0), Point::new(100, 0)]),
                Wire::new(2, vec![Point::new(300, 0), Point::new(300, 100)]),
                Wire::new(
                    3,
                    vec![Point::new(500, 0), Point::new(600, 0), Point::new(600, 100)],
                ),
            ],
        );
        assert_eq!(side(&document, Point::new(0, 0)), Some(NetLabelSide::Left));
        assert_eq!(
            side(&document, Point::new(100, 0)),
            Some(NetLabelSide::Right)
        );
        assert_eq!(
            side(&document, Point::new(300, 0)),
            Some(NetLabelSide::Above)
        );
        assert_eq!(
            side(&document, Point::new(300, 100)),
            Some(NetLabelSide::Below)
        );
        assert_eq!(side(&document, Point::new(50, 0)), None, "middle of a run");
        assert_eq!(
            side(&document, Point::new(300, 40)),
            None,
            "middle of a rise"
        );
        assert_eq!(side(&document, Point::new(600, 0)), None, "a corner");
        assert_eq!(side(&document, Point::new(800, 0)), None, "open sheet");
    }

    /// A wire run on from a pin leaves a pin's name on the side away from
    /// the body. Over a pin pointing up, the wire would run through a
    /// centred name, so the name stands to its right, above the pin.
    #[test]
    fn a_wire_run_on_from_a_pin_keeps_the_name_off_the_body_and_the_wire() {
        let part = op_amp(Rotation::R0);
        let [left, _, top, _] = extreme_pins(&part);
        let document = sheet(
            vec![part],
            vec![
                Wire::new(1, vec![left, Point::new(left.x - 40, left.y)]),
                Wire::new(2, vec![top, Point::new(top.x, top.y - 40)]),
            ],
        );
        assert_eq!(side(&document, left), Some(NetLabelSide::Left));
        assert_eq!(side(&document, top), Some(NetLabelSide::Right));
    }
}
