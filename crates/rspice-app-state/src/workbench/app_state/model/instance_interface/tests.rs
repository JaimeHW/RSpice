//! What the update may and may not decide on the author's behalf: it re-binds
//! the interface, it carries what is wired to every pin the master still
//! names, and it refuses to invent a destination for a pin the master
//! dropped.

use super::*;
use crate::state::{
    Cell, Component, ComponentType, Library, LibraryCellInstance, LibraryManager, NetLabel, Point,
    SchematicState, SheetDefinition, View, ViewType, Wire, WireConnection,
};
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::owned::Schematic;
use std::collections::HashMap;

const MASTER_KEY: &str = "work/amp/schematic";

fn amp_master(ports: &[&str]) -> SchematicState {
    let mut master = SchematicState::default();
    for (index, name) in ports.iter().enumerate() {
        let position = Point::new(i32::try_from(index).unwrap_or(0) * 40, 0);
        let id = master.add_component(ComponentType::Port, position);
        master
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|component| component.id == id)
            .expect("the placed port is retained")
            .value = (*name).to_owned();
    }
    master
}

fn work_library() -> LibraryManager {
    let mut libraries = LibraryManager::new();
    let mut library = Library::new("work");
    let mut cell = Cell::new("amp");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    library.add_cell(cell);
    libraries.add_library(library);
    libraries
}

/// A model whose open drawing places the cell `amp` once, as X1.
fn placed_instance(ports: &[&str]) -> Model {
    let master = amp_master(ports);
    let mut binding = LibraryCellInstance::new("work", "amp", "schematic");
    binding.bind_interface(&master.interface_ports());
    let mut top = SchematicState::default();
    let id = top.add_library_cell_component(Point::new(200, 200), binding);
    top.document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("the placed instance is retained")
        .name = "X1".to_owned();
    top.session.editor.selection.select_only_component(id);
    top.recalculate_runtime_state();
    top.clear_undo_history();
    let mut model = Model::session_start();
    model.library_manager = work_library();
    let buffers = &mut model.workspace.content.schematic_buffers;
    buffers.insert(
        MASTER_KEY.to_owned(),
        Schematic::from_document(master.document().clone()),
    );
    model.schematic = top;
    model
}

fn terminal_point(model: &Model, terminal: &str) -> Point {
    let component = &model.schematic.document().components[0];
    let binding = component.library_cell.as_ref().expect("a bound cell");
    let buffers = &model.workspace.content.schematic_buffers;
    let symbol = SymbolResolver::new(model.library_manager.catalog(), buffers);
    component
        .terminal_positions_resolved(symbol.resolve_binding(binding).as_ref())
        .into_iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(terminal))
        .unwrap_or_else(|| panic!("the instance presents terminal '{terminal}'"))
        .1
}

/// Draw one wire from a terminal straight out of the body, so the segment
/// cannot pass through a sibling pin and make it look connected too, as the
/// wire tool draws it: with no record of the pin it ends on. Its id.
fn draw_wire(model: &mut Model, terminal: &str) -> u64 {
    let point = terminal_point(model, terminal);
    let centre = model.schematic.document().components[0].pos;
    let away = if point.x == centre.x {
        Point::new(point.x, point.y + if point.y < centre.y { -60 } else { 60 })
    } else {
        Point::new(point.x + if point.x < centre.x { -60 } else { 60 }, point.y)
    };
    let wire_id = model.schematic.next_id();
    model
        .schematic
        .document_mut_for_test()
        .wires
        .push(Wire::segment(wire_id, point, away));
    model.schematic.recalculate_runtime_state();
    model.schematic.clear_undo_history();
    wire_id
}

/// [`draw_wire`], with the record that the wire's first end is the pin's.
fn wire_terminal(model: &mut Model, terminal: &str) {
    let wire_id = draw_wire(model, terminal);
    let component_id = model.schematic.document().components[0].id;
    model
        .schematic
        .document_mut_for_test()
        .connections
        .push(WireConnection::new(wire_id, 0, component_id, terminal));
    model.schematic.recalculate_runtime_state();
    model.schematic.clear_undo_history();
}

fn master_document(model: &mut Model) -> &mut SchematicDocument {
    let masters = &mut model.workspace.content.schematic_buffers;
    let master = masters.get_mut(MASTER_KEY);
    master.expect("the master is there").document_mut_for_test()
}

fn add_master_port(model: &mut Model, name: &str) {
    let ports = master_document(model);
    let placed = i32::try_from(ports.components.len()).expect("a few ports");
    let mut port = Component::new(
        1000 + u64::from(placed.unsigned_abs()),
        ComponentType::Port,
        Point::new(placed * 40, 0),
    );
    port.value = name.to_owned();
    ports.components.push(port);
}

fn rename_master_port(model: &mut Model, from: &str, to: &str) {
    master_document(model)
        .components
        .iter_mut()
        .find(|component| component.value == from)
        .unwrap_or_else(|| panic!("the master declares port '{from}'"))
        .value = to.to_owned();
}

fn placed_interface(model: &Model) -> Vec<String> {
    model.schematic.document().components[0]
        .library_cell
        .as_ref()
        .expect("the instance stays bound")
        .terminal_order
        .clone()
}

#[test]
fn a_renamed_master_port_is_repaired_in_one_undo_step() {
    let mut model = placed_instance(&["IN", "OUT"]);
    wire_terminal(&mut model, "OUT");
    rename_master_port(&mut model, "IN", "INP");

    assert!(model.schematic.selected_instance_interface_is_stale(
        &model.library_manager,
        &model.workspace.content.schematic_buffers
    ));
    let summary = model
        .update_selected_instance_interface()
        .expect("the repair applies");

    assert_eq!(
        summary,
        "X1 now presents the current work/amp interface (INP, OUT)"
    );
    assert_eq!(placed_interface(&model), ["INP", "OUT"]);
    assert!(!model.schematic.selected_instance_interface_is_stale(
        &model.library_manager,
        &model.workspace.content.schematic_buffers
    ));
    assert_eq!(
        model
            .schematic
            .document()
            .connections
            .iter()
            .map(|connection| connection.terminal_name.clone())
            .collect::<Vec<_>>(),
        ["OUT"],
        "the wiring of a surviving pin is carried across"
    );
    assert_eq!(
        model.schematic.undo_description(),
        Some("update instance interface")
    );
    assert!(model.schematic.undo());
    assert_eq!(placed_interface(&model), ["IN", "OUT"]);
    assert!(
        !model.schematic.can_undo(),
        "the repair records exactly one undo entry"
    );
}

#[test]
fn an_unmapped_but_connected_terminal_is_reported_by_name_and_left_disconnected() {
    let mut model = placed_instance(&["IN", "OUT"]);
    wire_terminal(&mut model, "IN");
    let drawn = model.schematic.document().wires[0].points.clone();
    rename_master_port(&mut model, "IN", "INP");

    let summary = model
        .update_selected_instance_interface()
        .expect("the repair applies");

    assert_eq!(
        summary,
        "X1 now presents the current work/amp interface (INP, OUT); the master no longer names \
         IN, so that wiring was left disconnected",
        "the dropped pin is named"
    );
    let points = &model.schematic.document().wires[0].points;
    assert_eq!(points[1], drawn[1], "the far end stays: {points:?}");
    assert_ne!(points[0], drawn[0], "the wire stops short of the new pin");
    assert!(
        model.schematic.document().connections.is_empty(),
        "the dropped pin's connection is not guessed onto another terminal: {:?}",
        model.schematic.document().connections
    );
}

#[test]
fn an_instance_that_still_matches_its_master_is_offered_no_repair() {
    let mut model = placed_instance(&["IN", "OUT"]);

    assert!(!model.schematic.selected_instance_interface_is_stale(
        &model.library_manager,
        &model.workspace.content.schematic_buffers
    ));
    assert_eq!(
        model.update_selected_instance_interface(),
        Err(SchematicReplacementError::NoChanges.to_string())
    );
}

/// A Verilog-A master has no schematic; its interface is the one its view
/// states. The repair used to know schematic masters only, so an instance
/// placed before a module gained a port could never be brought up to date.
#[test]
fn an_instance_of_a_verilog_a_master_is_repaired_to_the_views_interface() {
    let ports = |names: &[&str]| {
        serde_json::to_string(
            &names
                .iter()
                .map(|name| {
                    serde_json::json!({
                        "name": name,
                        "direction": if *name == "OUT" { "out" } else { "in" },
                        "discipline": "electrical",
                        "carrier": "electrical",
                    })
                })
                .collect::<Vec<_>>(),
        )
        .expect("the interface encodes")
    };
    let mut libraries = LibraryManager::new();
    let mut library = Library::new("work");
    let mut cell = Cell::new("vamp");
    let mut view = View::new("veriloga", ViewType::VerilogA);
    view.metadata
        .insert("veriloga.ports".to_owned(), ports(&["IN", "OUT"]));
    cell.add_view(view);
    library.add_cell(cell);
    libraries.add_library(library);
    let mut binding = LibraryCellInstance::new("work", "vamp", "veriloga");
    binding.bind_interface(
        &rspice_design::library::metadata::metadata_ports(
            &libraries
                .get_library("work")
                .unwrap()
                .get_cell("vamp")
                .unwrap()
                .get_view("veriloga")
                .unwrap()
                .metadata,
        )
        .expect("the view states its ports"),
    );
    let mut top = SchematicState::default();
    let id = top.add_library_cell_component(Point::new(200, 200), binding);
    top.session.editor.selection.select_only_component(id);
    top.recalculate_runtime_state();
    top.clear_undo_history();
    let mut model = Model::session_start();
    model.library_manager = libraries;
    model.schematic = top;
    let masters = HashMap::<String, SchematicState>::new();
    let is_stale = |model: &Model| {
        model
            .schematic
            .selected_instance_interface_is_stale(&model.library_manager, &masters)
    };
    assert!(!is_stale(&model));

    // The module gains `EN`, and a clean compile writes it to the view.
    model
        .library_manager
        .get_library_mut("work")
        .and_then(|library| library.get_cell_mut("vamp"))
        .and_then(|cell| cell.get_view_mut("veriloga"))
        .expect("the view")
        .metadata
        .insert("veriloga.ports".to_owned(), ports(&["IN", "OUT", "EN"]));

    assert!(is_stale(&model));
    model
        .update_selected_instance_interface()
        .expect("the repair applies");
    let repaired = model.schematic.document().components[0]
        .library_cell
        .as_ref()
        .expect("the instance stays bound");
    assert_eq!(repaired.terminal_order, ["IN", "OUT", "EN"]);
    assert_eq!(
        repaired.terminal_dirs,
        [
            crate::state::PortDirection::In,
            crate::state::PortDirection::Out,
            crate::state::PortDirection::In,
        ]
    );
    assert!(!is_stale(&model));
}

#[test]
fn update_all_repairs_every_stale_instance_in_one_undo_step() {
    let mut model = placed_instance(&["IN", "OUT"]);
    wire_terminal(&mut model, "OUT");
    let binding = model.schematic.document().components[0]
        .library_cell
        .clone()
        .expect("the drawing places a bound cell instance");
    let second = model
        .schematic
        .add_library_cell_component(Point::new(600, 200), binding);
    model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == second)
        .expect("the second instance is retained")
        .name = "X2".to_owned();
    model.schematic.recalculate_runtime_state();
    model.schematic.clear_undo_history();
    rename_master_port(&mut model, "IN", "INP");
    assert_eq!(
        model.schematic.stale_instance_interfaces(
            &model.library_manager,
            &model.workspace.content.schematic_buffers
        ),
        ["X1", "X2"]
    );

    let summary = model
        .update_all_instance_interfaces()
        .expect("both repairs apply");

    assert_eq!(
        summary,
        "Updated 2 instances to their masters' current interfaces: X1, X2."
    );
    let interfaces = |model: &Model| {
        model
            .schematic
            .document()
            .components
            .iter()
            .map(|component| {
                component
                    .library_cell
                    .as_ref()
                    .expect("the instances stay bound")
                    .terminal_order
                    .clone()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(interfaces(&model), [["INP", "OUT"], ["INP", "OUT"]]);
    assert!(
        model
            .schematic
            .stale_instance_interfaces(
                &model.library_manager,
                &model.workspace.content.schematic_buffers
            )
            .is_empty()
    );
    assert_eq!(
        model
            .schematic
            .document()
            .connections
            .iter()
            .map(|connection| connection.terminal_name.clone())
            .collect::<Vec<_>>(),
        ["OUT"],
        "the wiring of a surviving pin is carried across"
    );
    assert_eq!(
        model.schematic.undo_description(),
        Some("update all instance interfaces")
    );
    assert!(model.schematic.undo());
    assert_eq!(interfaces(&model), [["IN", "OUT"], ["IN", "OUT"]]);
    assert!(
        !model.schematic.can_undo(),
        "every repair is one undo entry together"
    );
    assert_eq!(
        model.update_all_instance_interfaces().map(|_| ()),
        Ok(()),
        "undone, the instances are stale again"
    );
    assert_eq!(
        model.update_all_instance_interfaces(),
        Err("Every instance already presents its master's current interface.".to_owned())
    );
}

/// A wire drawn with the wire tool records no connection to the pin it ends
/// on. When a port added to the master moves that pin, Update all instances
/// carries the wire's end with it, square, as it carries a recorded one,
/// instead of refusing the instance.
#[test]
fn update_all_carries_a_wire_drawn_with_the_wire_tool() {
    let mut model = placed_instance(&["IN", "OUT"]);
    let before = terminal_point(&model, "IN");
    draw_wire(&mut model, "IN");
    let far = model.schematic.document().wires[0].points[1];
    add_master_port(&mut model, "EN");
    assert_eq!(
        model.schematic.stale_instance_interfaces(
            &model.library_manager,
            &model.workspace.content.schematic_buffers
        ),
        ["X1"]
    );

    let summary = model
        .update_all_instance_interfaces()
        .expect("the repair carries the drawn wire");

    assert_eq!(summary, "Updated X1 to its master's current interface.");
    let after = terminal_point(&model, "IN");
    assert_ne!(after, before, "the new port moves IN");
    let wire = &model.schematic.document().wires[0];
    assert_eq!(
        wire.points.first(),
        Some(&after),
        "the wire still ends on IN"
    );
    assert_eq!(wire.points.last(), Some(&far), "its other end stays");
    assert!(
        wire.points
            .windows(2)
            .all(|pair| pair[0].x == pair[1].x || pair[0].y == pair[1].y),
        "the wire stays square: {:?}",
        wire.points
    );
    assert!(model.schematic.document().connections.is_empty());
    assert!(model.schematic.undo());
    assert_eq!(
        model.schematic.document().wires[0].points,
        [before, far],
        "one Undo puts the wire back with the instance"
    );
}

/// A label on a pin, and a part set against another, are connected to those
/// pins as a wire is, and stay with them.
#[test]
fn a_label_and_a_part_on_a_pin_stay_connected_to_it() {
    let mut model = placed_instance(&["IN", "OUT"]);
    let (input, output) = (terminal_point(&model, "IN"), terminal_point(&model, "OUT"));
    let mut resistor = Component::new(50, ComponentType::Resistor, Point::origin());
    // Beside the body, on the side OUT stands on.
    let outward = output.x > model.schematic.document().components[0].pos.x;
    let pins = resistor.terminal_positions();
    let met = if outward { pins[0].1 } else { pins[1].1 };
    resistor.pos = Point::new(output.x - met.x, output.y - met.y);
    let document = model.schematic.document_mut_for_test();
    document.net_labels.push(NetLabel::new(51, input, "SIGNAL"));
    document.components.push(resistor);
    model.schematic.recalculate_runtime_state();
    model.schematic.clear_undo_history();
    add_master_port(&mut model, "EN");

    model
        .update_selected_instance_interface()
        .expect("the wiring follows");

    let moved = [("IN", input), ("OUT", output)];
    assert!(
        moved
            .iter()
            .any(|(pin, at)| terminal_point(&model, pin) != *at),
        "another pin moves the first two"
    );
    let nets = model.active_design_nets();
    let instance = model.schematic.document().components[0].id;
    let on_net = |part: u64, pin: Option<&str>| {
        nets.iter()
            .find(|net| {
                net.terminals.iter().any(|terminal| {
                    terminal.component_id == part && pin.is_none_or(|pin| terminal.pin == pin)
                })
            })
            .map(|net| net.name.clone())
    };
    assert_eq!(on_net(instance, Some("IN")).as_deref(), Some("SIGNAL"));
    let output_net = nets.iter().find(|net| {
        let mut terminals = net.terminals.iter();
        terminals.any(|terminal| terminal.component_id == instance && terminal.pin == "OUT")
    });
    let output_net = output_net.expect("OUT is on a net");
    let mut parts = output_net.terminals.iter();
    assert!(
        parts.any(|terminal| terminal.component_id == 50),
        "{output_net:?}"
    );
}

/// A pin the master gained would stand on a wire of another net. That
/// instance is updated a little way off, and the others where they stand.
#[test]
fn an_instance_whose_new_pin_would_stand_on_another_net_steps_aside() {
    let mut model = placed_instance(&["IN", "OUT"]);
    let clear = {
        let mut updated = placed_instance(&["IN", "OUT"]);
        add_master_port(&mut updated, "EN");
        updated
            .update_selected_instance_interface()
            .expect("nothing is in the way");
        terminal_point(&updated, "EN")
    };
    let binding = model.schematic.document().components[0]
        .library_cell
        .clone();
    let second = model.schematic.add_library_cell_component(
        Point::new(1000, 200),
        binding.expect("the drawing places a bound cell instance"),
    );
    let document = model.schematic.document_mut_for_test();
    for component in &mut document.components {
        if component.id == second {
            component.name = "X2".to_owned();
        }
    }
    let below = Point::new(clear.x, clear.y + 200);
    document.wires.push(Wire::segment(60, clear, below));
    document.net_labels.push(NetLabel::new(61, below, "CLOCK"));
    model.schematic.recalculate_runtime_state();
    model.schematic.clear_undo_history();
    add_master_port(&mut model, "EN");
    let part = |model: &Model, name: &str| {
        let mut parts = model.schematic.document().components.iter();
        let part = parts.find(|part| part.name == name).expect("it is placed");
        let binding = part.library_cell.as_ref().expect("it stays bound");
        (part.pos, binding.terminal_order.clone())
    };
    let (first, second) = (part(&model, "X1").0, part(&model, "X2").0);

    model
        .update_all_instance_interfaces()
        .expect("both are updated");

    let (now, interface) = part(&model, "X1");
    assert_ne!(now, first);
    assert_eq!(interface, ["IN", "OUT", "EN"]);
    let gained = terminal_point(&model, "EN");
    let wires = &model.schematic.document().wires;
    assert!(!wires.iter().any(|wire| wire.contains_point(gained)));
    let updated = ["IN", "OUT", "EN"].map(str::to_owned).to_vec();
    assert_eq!(part(&model, "X2"), (second, updated));
    assert!(model.schematic.undo());
    assert_eq!(part(&model, "X1").0, first);
}

/// The sheets are drawn over the same place. An instance on the sheet out of
/// view is updated on that sheet, and a wire of the sheet in view that ends
/// where its pin stands is not taken along.
#[test]
fn an_instance_on_another_sheet_leaves_the_wires_of_this_one() {
    let mut model = placed_instance(&["IN", "OUT"]);
    let own = draw_wire(&mut model, "IN");
    let instance = model.schematic.document().components[0].id;
    let points = model.schematic.document().wires[0].points.clone();
    let above = Wire::new(700, points);
    model
        .schematic
        .document_mut_for_test()
        .wires
        .push(above.clone());
    model.schematic.clear_undo_history();
    let key = model.workspace.content.active_schematic_reference().key();
    let sheets = &mut model.workspace.content.design_management;
    let front = sheets
        .bootstrap_for_cell_view(&key, "Sheet 1", [700, own, instance])
        .expect("a sheet");
    let catalog = sheets.sheet_catalog_mut(&key).expect("the sheets");
    let name = "Sheet 2".to_owned();
    let second = catalog
        .create_sheet(SheetDefinition { name }, Some(front))
        .expect("a second sheet");
    catalog
        .assign_objects(catalog.revision(), second, [own, instance])
        .expect("the instance and its wire on it");
    catalog.set_active(front).expect("the first in front");
    add_master_port(&mut model, "EN");

    model
        .update_all_instance_interfaces()
        .expect("the instance is updated on its sheet");

    let input = terminal_point(&model, "IN");
    let wires = &model.schematic.document().wires;
    assert!(wires.contains(&above), "{wires:?}");
    let own = wires.iter().find(|wire| wire.id == own);
    assert_eq!(own.and_then(|wire| wire.start()), Some(input));
}
