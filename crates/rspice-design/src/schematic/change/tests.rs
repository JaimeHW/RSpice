use std::collections::HashSet;

use rspice_design_model::Point;

use super::super::component::Component;
use super::*;
use crate::schematic::component_edit::ComponentPlacement;
use crate::schematic::component_type::ComponentType;
use crate::schematic::movement::{MoveSelectionMode, MovementSelection};
use crate::schematic::owned::Schematic;
use crate::schematic::rotation::Rotation;

fn pins(part: &Component) -> Vec<Point> {
    part.terminal_positions()
        .into_iter()
        .map(|(_, pin)| pin)
        .collect()
}

fn place(drawing: &mut Schematic, x: i32) -> u64 {
    drawing.begin_operation("place");
    let id = drawing.add_component(
        ComponentType::Resistor,
        ComponentPlacement {
            position: Point::new(x, 0),
            rotation: Rotation::R0,
            mirror_h: false,
        },
        None,
    );
    drawing.end_operation();
    id
}

fn wire(drawing: &mut Schematic, from: u64, to: u64) -> u64 {
    let pin = |id, at: usize| pins(part(drawing, id))[at];
    let points = vec![pin(from, 1), pin(to, 0)];
    drawing.begin_operation("wire");
    let id = drawing.add_wire(points).expect("a wire");
    drawing.end_operation();
    id
}

fn shift(drawing: &mut Schematic, id: u64, by: i32) {
    let (parts, none) = (HashSet::from([id]), HashSet::new());
    let selection = MovementSelection {
        components: &parts,
        wires: &none,
        buses: &none,
        bus_taps: &none,
        net_labels: &none,
        design_notes: &none,
        documentation_shapes: &none,
        probes: &none,
    };
    drawing.begin_operation("move");
    drawing
        .move_selection_with_mode_resolved(
            selection,
            Point::new(0, by),
            MoveSelectionMode::Connected,
            pins,
        )
        .expect("a move");
    drawing.end_operation();
}

fn value(drawing: &mut Schematic, id: u64, value: &str) {
    let mut parts = drawing.document().components.clone();
    let part = parts.iter_mut().find(|part| part.id == id).expect("a part");
    part.value = value.to_owned();
    drawing.begin_operation("value");
    drawing.put_components(parts);
    drawing.end_operation();
}

fn part(drawing: &Schematic, id: u64) -> &Component {
    (drawing.document().components.iter())
        .find(|part| part.id == id)
        .expect("a part")
}

/// Have somebody else do `edit` to the drawing.
fn another(drawing: &mut Schematic, edit: impl FnOnce(&mut Schematic)) {
    let mut theirs = Schematic::from_document(drawing.document().clone());
    theirs.give_ids_from(Some(1 << 32..2 << 32), 1 << 32);
    let mut pages = Pages::new();
    edit(&mut theirs);
    let change = Change::between(
        DrawingView {
            document: drawing.document(),
            pages: &pages,
        },
        DrawingView {
            document: theirs.document(),
            pages: &Pages::new(),
        },
    );
    drawing.take_in(&change, &mut pages).expect("it fits");
}

/// The ends of the wire are on pins of these parts.
fn assert_wired(drawing: &Schematic, wire: u64, parts: [u64; 2]) {
    let wire = (drawing.document().wires.iter())
        .find(|held| held.id == wire)
        .expect("the wire");
    for (point, id) in [wire.start(), wire.end()].into_iter().zip(parts) {
        assert!(
            pins(part(drawing, id)).contains(&point.expect("an end")),
            "{:?} is off the part {id}",
            wire.points
        );
    }
}

#[test]
fn undo_takes_back_the_own_move_and_leaves_the_value_somebody_else_gave() {
    let mut drawing = Schematic::default();
    let moved = place(&mut drawing, 0);
    let stood = part(&drawing, moved).pos;
    shift(&mut drawing, moved, 40);
    another(&mut drawing, |theirs| value(theirs, moved, "47k"));

    let undone = drawing.undo().expect("a step");
    assert_eq!(part(&drawing, moved).pos, stood);
    assert_eq!(part(&drawing, moved).value, "47k");
    assert!(undone.kept.is_empty());
    assert_eq!(drawing.history_state(), None, "no save has this drawing");

    drawing.redo().expect("the step");
    assert_ne!(part(&drawing, moved).pos, stood);
    assert_eq!(part(&drawing, moved).value, "47k");
}

#[test]
fn what_two_people_moved_stays_with_the_wires_on_it() {
    let mut drawing = Schematic::default();
    let (left, right) = (place(&mut drawing, 0), place(&mut drawing, 200));
    let between = wire(&mut drawing, left, right);
    shift(&mut drawing, right, 40);
    another(&mut drawing, |theirs| shift(theirs, right, 60));
    let stood = part(&drawing, right).pos;

    // The part and the wire on it are as somebody else left them. What is left
    // to undo is the step that placed the other part.
    let undone = drawing.undo().expect("a step");
    assert!(undone.kept.is_empty());
    assert!(drawing.undo().is_none());
    assert_eq!(part(&drawing, right).pos, stood);
    drawing.redo().expect("the step");
    assert_wired(&drawing, between, [left, right]);
}

#[test]
fn each_takes_back_the_own_move_of_a_part_beside_the_other() {
    let mut drawing = Schematic::default();
    let (left, right) = (place(&mut drawing, 0), place(&mut drawing, 200));
    shift(&mut drawing, right, 100);
    let (from, to) = (
        pins(part(&drawing, left))[1],
        pins(part(&drawing, right))[0],
    );
    // One wire with a bend is two to the drawing.
    let bend = Point::new(to.x, from.y);
    drawing.begin_operation("wire");
    let first = drawing.add_wire(vec![from, bend]).expect("a wire");
    let second = drawing.add_wire(vec![bend, to]).expect("a wire");
    drawing.end_operation();
    let stood = part(&drawing, left).pos;
    shift(&mut drawing, left, -40);
    another(&mut drawing, |theirs| shift(theirs, right, 60));
    let theirs = part(&drawing, right).pos;

    let undone = drawing.undo().expect("a step");
    assert!(undone.kept.is_empty());
    assert_eq!(part(&drawing, left).pos, stood);
    assert_eq!(part(&drawing, right).pos, theirs);
    let points = |id| {
        let wires = &drawing.document().wires;
        let wire = wires.iter().find(|wire| wire.id == id).expect("the wire");
        wire.points.clone()
    };
    assert_eq!(points(first), [from, bend]);
    assert_eq!(points(second).first(), Some(&bend));
}

#[test]
fn a_wire_that_stays_keeps_its_dot() {
    let mut drawing = Schematic::default();
    let wire_with_dots = |drawing: &mut Schematic, points| {
        drawing.begin_operation("wire");
        let id = drawing.add_wire(points).expect("a wire");
        drawing.update_wire_junctions();
        drawing.end_operation();
        id
    };
    wire_with_dots(
        &mut drawing,
        vec![Point::new(20, -100), Point::new(20, 100)],
    );
    let (middle, right) = (place(&mut drawing, 200), place(&mut drawing, 400));
    let meets = pins(part(&drawing, middle))[0];
    let branch = wire_with_dots(&mut drawing, vec![Point::new(20, 0), meets]);
    assert_eq!(drawing.document().junctions.len(), 1);
    wire(&mut drawing, middle, right);
    shift(&mut drawing, middle, -40);
    another(&mut drawing, |theirs| shift(theirs, right, 60));

    while drawing.undo().is_some() {
        let document = drawing.document();
        let stays = document.wires.iter().any(|wire| wire.id == branch);
        assert_eq!(document.junctions.len(), usize::from(stays));
    }
}

#[test]
fn undo_does_not_pull_a_part_off_the_wire_that_somebody_else_drew_to_it() {
    let mut drawing = Schematic::default();
    let (left, right) = (place(&mut drawing, 0), place(&mut drawing, 200));
    shift(&mut drawing, right, 40);
    let mut theirs = 0;
    another(&mut drawing, |other| theirs = wire(other, left, right));

    let undone = drawing.undo().expect("a step");
    assert_eq!(undone.kept, [right]);
    assert_wired(&drawing, theirs, [left, right]);

    // Once their wire is gone, the older steps still leave the part there.
    let place = part(&drawing, right).pos;
    another(&mut drawing, |other| {
        let mut document = other.document().clone();
        document.wires.clear();
        *other = Schematic::from_document(document);
    });
    value(&mut drawing, left, "1k");
    drawing.undo().expect("the value");
    assert_eq!(part(&drawing, right).pos, place);
}

/// The drawing does not have the pins of a symbol that is in a library: it is
/// told them, and holds the block to them wherever it was moved.
#[test]
fn undo_does_not_pull_a_block_off_a_wire_at_a_pin_of_its_library_symbol() {
    let mut drawing = Schematic::default();
    let block = place(&mut drawing, 0);
    let pin = |drawing: &Schematic| {
        let at = part(drawing, block).pos;
        Point::new(at.x + 70, at.y + 30)
    };
    let told = [(block, pin(&drawing))];
    drawing.know_pins(&told);
    shift(&mut drawing, block, 40);
    let there = pin(&drawing);
    another(&mut drawing, |other| {
        let end = Point::new(there.x + 100, there.y);
        other.add_wire(vec![there, end]).expect("a wire");
    });

    let undone = drawing.undo().expect("a step");
    assert_eq!(undone.kept, [block]);
    assert_eq!(pin(&drawing), there);
}

#[test]
fn a_part_that_somebody_else_changed_outlives_the_step_that_placed_it() {
    let mut drawing = Schematic::default();
    let placed = place(&mut drawing, 0);
    another(&mut drawing, |theirs| value(theirs, placed, "47k"));
    assert!(
        !drawing.history().can_undo(),
        "there is nothing to take back"
    );
    assert_eq!(part(&drawing, placed).value, "47k");
}

#[test]
fn a_part_comes_back_under_a_free_name() {
    let mut drawing = Schematic::default();
    let first = place(&mut drawing, 0);
    assert_eq!(part(&drawing, first).name, "R1");
    drawing.undo().expect("the part");
    let mut theirs = 0;
    another(&mut drawing, |other| theirs = place(other, 100));
    assert_eq!(part(&drawing, theirs).name, "R1");

    drawing.redo().expect("the part");
    assert_eq!(part(&drawing, first).name, "R2");
    assert_eq!(part(&drawing, theirs).name, "R1");
    drawing.undo().expect("the part");
    drawing.redo().expect("the part");
    assert_eq!(part(&drawing, first).name, "R2");
}

#[test]
fn a_change_brings_the_order_of_the_parts_with_it() {
    let mut drawing = Schematic::default();
    let ids: Vec<u64> = (0..6).map(|at| place(&mut drawing, at * 100)).collect();
    let mut before = Drawing {
        document: drawing.into_document(),
        pages: Pages::new(),
    };
    let mut after = before.clone();
    let parts = &mut after.document.components;
    let first = parts.remove(0);
    parts.insert(3, first);
    parts.remove(4);
    let mut new = parts[0].clone();
    new.id = 100;
    parts.insert(0, new);
    let wanted: Vec<u64> = parts.iter().map(|part| part.id).collect();

    let change = Change::between(before.view(), after.view());
    let text = serde_json::to_string(&change).expect("text");
    let change: Change = serde_json::from_str(&text).expect("the change");
    change.apply(&mut before).expect("it fits");
    let got: Vec<u64> = (before.document.components.iter())
        .map(|part| part.id)
        .collect();
    assert_eq!(got, wanted, "of {ids:?}");
    assert!(Change::between(before.view(), after.view()).is_empty());
}

#[test]
fn a_bus_stays_while_somebody_elses_tap_is_on_it() {
    use crate::schematic::bus::{BusDeclaration, BusSlice, BusTapOrientation};
    use crate::schematic::bus_edit::BusTapGeometry;

    let mut before = Schematic::default();
    let end = Point::new(200, 0);
    let bus = (before.add_bus(
        vec![Point::new(0, 0), end],
        Some(BusDeclaration::parse("D[7:0]").expect("a bus")),
    ))
    .expect("a bus")
    .value;
    let mut drawing = before.clone();
    drawing
        .place_bus_tap(
            BusTapGeometry {
                bus_id: bus,
                bus_point: end,
                connection_point: Point::new(220, 20),
                orientation: BusTapOrientation::Automatic,
            },
            BusSlice::parse("D[3]").expect("a slice"),
        )
        .expect("a tap");
    let pages = Pages::new();
    let gone = Change::between(
        DrawingView {
            document: before.document(),
            pages: &pages,
        },
        Drawing::default().view(),
    );
    let refused = gone.check(DrawingView {
        document: drawing.document(),
        pages: &pages,
    });
    assert_eq!(refused.expect_err("somebody needs it").objects, [bus]);
}

#[test]
fn a_name_is_changed_where_it_stands_alone() {
    let renamed = with_name("V(net7)-V(net71)+I(xnet7)+net7", "net7", "net9");
    assert_eq!(renamed, "V(net9)-V(net71)+I(xnet7)+net9");
}
