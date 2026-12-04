//! Wire, bus and label tools: where a conductor or a name lands, and what it
//! joins.

use super::*;
use crate::schematic::view::sheet_visibility::two_sheet_host;
use crate::workbench::design::test_host::{DesignTestHost, canvas_parts};

fn crossing(state: &mut DesignTestHost, first: u64, second: u64) {
    state.model.schematic.document_mut_for_test().wires.extend([
        Wire::segment(first, Point::new(-100, 0), Point::new(100, 0)),
        Wire::segment(second, Point::new(0, -100), Point::new(0, 100)),
    ]);
}

/// A label exactly on a crossing of two wire interiors would join neither;
/// the tool refuses it there and accepts it anywhere along either wire.
#[test]
fn the_label_tool_refuses_an_unmarked_crossing() {
    let mut state = DesignTestHost::default();
    crossing(&mut state, 1, 2);

    assert!(label_anchor_on_unmarked_crossing(
        &canvas_parts(&mut state),
        Point::origin()
    ));
    assert!(!label_anchor_on_unmarked_crossing(
        &canvas_parts(&mut state),
        Point::new(40, 0)
    ));

    state
        .model
        .schematic
        .document_mut_for_test()
        .junctions
        .push(Junction::new(3, Point::origin()));
    assert!(
        !label_anchor_on_unmarked_crossing(&canvas_parts(&mut state), Point::origin()),
        "a junction says the wires are one net"
    );
}

/// A Label or Off-sheet connector click on the bare sheet names nothing: it
/// leaves no label, opens no entry, records no undo step, and the status
/// line says what to click. The same click on a wire, a bus or a pin end
/// opens the name entry there. A supply rail may still stand alone.
#[test]
fn a_label_click_off_every_signal_places_nothing_and_says_what_to_click() {
    let mut state = DesignTestHost::default();
    let document = state.model.schematic.document_mut_for_test();
    document
        .wires
        .push(Wire::segment(1, Point::new(0, 0), Point::new(100, 0)));
    document.buses.push(
        Bus::segment(
            2,
            Point::new(0, 100),
            Point::new(100, 100),
            Some(BusDeclaration::parse("D[3:0]").unwrap()),
        )
        .unwrap(),
    );
    document.components.push(Component::new(
        3,
        ComponentType::Resistor,
        Point::new(0, 200),
    ));
    let pin = state.model.schematic.document().components[0].terminal_positions()[0].1;
    state.model.schematic.init_undo_history();
    let symbol_context = schematic_symbol_context(&state);
    let ctx = egui::Context::default();

    for (tool, said) in [
        (
            Tool::Label,
            "Nothing placed: click a wire, a bus or a pin to name it.",
        ),
        (
            Tool::OffSheetConnector,
            "Nothing placed: click a wire, a bus or a pin to carry it to another sheet.",
        ),
    ] {
        state.model.schematic.session.editor.tool = tool;
        handle_net_label_click(
            &ctx,
            &mut canvas_parts(&mut state),
            &symbol_context,
            tool,
            Point::new(300, 300),
        );
        assert_eq!(state.prompt_text(), Some(said));
        assert!(!state.design.net_label_placement.open);
        assert!(state.model.schematic.document().net_labels.is_empty());
        assert!(!state.model.schematic.can_undo());
    }

    state.model.schematic.session.editor.tool = Tool::Label;
    for anchor in [Point::new(40, 0), Point::new(40, 100), pin] {
        handle_net_label_click(
            &ctx,
            &mut canvas_parts(&mut state),
            &symbol_context,
            Tool::Label,
            anchor,
        );
        assert!(
            state.design.net_label_placement.open,
            "the entry opens on {anchor:?}"
        );
        state.design.net_label_placement.close();
    }

    // A supply rail armed from the shelf stands on the bare sheet, for a
    // wire to be drawn to it.
    state
        .model
        .schematic
        .session
        .editor
        .pending_net_label_sequence = Some(
        rspice_schematic_editor::session::net_label_sequence::NetLabelSequence::repeating(
            "VDD",
            rspice_design::schematic::net_label::NetLabelKind::Supply {
                glyph: rspice_design::schematic::net_label::SupplyGlyph::Bar,
            },
        ),
    );
    handle_net_label_click(
        &ctx,
        &mut canvas_parts(&mut state),
        &symbol_context,
        Tool::Label,
        Point::new(300, 300),
    );
    let placed = &state.model.schematic.document().net_labels;
    assert_eq!(placed.len(), 1);
    assert_eq!(
        (placed[0].name.as_str(), placed[0].pos),
        ("VDD", Point::new(300, 300))
    );
}

/// "/" while routing flips the bend: a two-click route that went across
/// then down goes down then across, on the wire being drawn and on the
/// next bus. The choice is written where every activation reads it back, so
/// it outlives the open schematic's own copy.
#[test]
fn slash_flips_the_route_bend_for_wires_and_buses() {
    use crate::state::WireRoutingMode;

    let mut state = DesignTestHost::default();
    state.model.schematic.arm_tool(Tool::Wire);
    state.model.schematic.start_wire(Point::origin());

    flip_route_corner(&mut canvas_parts(&mut state));
    state.model.schematic.extend_wire(Point::new(100, 100));

    assert_eq!(
        state.model.schematic.session.editor.wire_drawing.points,
        vec![Point::origin(), Point::new(0, 100), Point::new(100, 100)],
        "the wire leaves downward"
    );
    let bus = &mut state.model.schematic.session.editor.bus_drawing;
    bus.start(Point::origin(), None);
    bus.add_point(Point::new(100, 100));
    assert_eq!(
        bus.points[1],
        Point::new(0, 100),
        "the bus bends the same way"
    );
    assert_eq!(
        state.design.schematic_routing_mode,
        WireRoutingMode::VerticalFirst
    );

    flip_route_corner(&mut canvas_parts(&mut state));
    assert_eq!(
        state
            .model
            .schematic
            .session
            .editor
            .wire_drawing
            .routing_mode,
        WireRoutingMode::HorizontalFirst,
        "a second press flips it back"
    );
}

/// Where a resistor must be placed for its first pin to land on `pin`.
fn resistor_with_first_pin_at(pin: Point) -> Point {
    let probe = Component::new(0, ComponentType::Resistor, Point::origin());
    let offset = probe.terminal_positions()[0].1;
    Point::new(pin.x - offset.x, pin.y - offset.y)
}

/// A part dropped with a pin inside a wire is connected there, so the wire
/// splits and the pin owns the vertex, with the dot three conductors earn.
#[test]
fn a_part_dropped_with_a_pin_inside_a_wire_splits_it() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(Wire::segment(1, Point::new(0, -100), Point::new(0, 100)));
    state.model.schematic.init_undo_history();

    place_component(
        &mut canvas_parts(&mut state),
        ComponentType::Resistor,
        resistor_with_first_pin_at(Point::origin()),
    );

    let wires = &state.model.schematic.document().wires;
    assert_eq!(
        wires
            .iter()
            .filter(|wire| wire.points.contains(&Point::origin()))
            .count(),
        2
    );
    assert_eq!(
        state
            .model
            .schematic
            .document()
            .junctions
            .iter()
            .map(|junction| junction.pos)
            .collect::<Vec<_>>(),
        vec![Point::origin()]
    );
    assert!(state.model.schematic.undo());
    assert_eq!(
        state.model.schematic.document().wires.len(),
        1,
        "one undo step"
    );
}

/// Sheet 2's wire under the dropped pin is on another page: it stays whole.
#[test]
fn a_part_dropped_over_another_sheets_wire_leaves_it_whole() {
    let mut state = two_sheet_host(&[], &[1]);
    let hidden = Wire::segment(1, Point::new(-100, 0), Point::new(100, 0));
    state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(hidden.clone());
    state.model.schematic.init_undo_history();

    place_component(
        &mut canvas_parts(&mut state),
        ComponentType::Resistor,
        resistor_with_first_pin_at(Point::origin()),
    );

    assert_eq!(state.model.schematic.document().wires, vec![hidden]);
    assert!(state.model.schematic.document().junctions.is_empty());
}

/// A pin dropped exactly where two wires cross is ambiguous: neither wire is
/// split, and the design check asks which one it means.
#[test]
fn a_part_dropped_on_an_unmarked_crossing_splits_neither_wire() {
    let mut state = DesignTestHost::default();
    crossing(&mut state, 1, 2);

    place_component(
        &mut canvas_parts(&mut state),
        ComponentType::Resistor,
        resistor_with_first_pin_at(Point::origin()),
    );

    assert!(
        !state
            .model
            .schematic
            .document()
            .wires
            .iter()
            .any(|wire| wire.points.contains(&Point::origin())),
        "a split at the crossing would join both wires"
    );
}

/// A route drawn along Sheet 2's wire lies on another page: the two are not
/// folded into one, and the hidden wire keeps its id and points.
#[test]
fn a_route_drawn_along_another_sheets_wire_is_not_folded_into_it() {
    let mut state = two_sheet_host(&[], &[1]);
    let hidden = Wire::segment(1, Point::new(0, 0), Point::new(40, 0));
    state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(hidden.clone());
    state.model.schematic.init_undo_history();

    state.model.schematic.start_wire(Point::new(20, 0));
    state.model.schematic.extend_wire(Point::new(60, 0));
    finish_wire_on_active_sheet(&mut state.model).expect("the route is drawn");

    let wires = &state.model.schematic.document().wires;
    assert_eq!(wires.iter().find(|wire| wire.id == 1), Some(&hidden));
    assert_eq!(wires.len(), 2);
}

/// Only this sheet's wires can cross under the label: Sheet 2's wire through
/// the same point is on another page.
#[test]
fn another_sheets_wire_makes_no_crossing_for_the_label_tool() {
    let mut state = two_sheet_host(&[1], &[2]);
    crossing(&mut state, 1, 2);

    assert!(!label_anchor_on_unmarked_crossing(
        &canvas_parts(&mut state),
        Point::origin()
    ));
}
