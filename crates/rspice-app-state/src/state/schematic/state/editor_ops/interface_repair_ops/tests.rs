//! Tests for the stale-interface repair.
//!
//! Each case is about what the repair may and may not decide on the author's
//! behalf: it re-binds the interface, it carries wiring across for every pin
//! the master still names, and it refuses to invent a destination for a pin
//! the master dropped.

use std::collections::HashMap;

use crate::state::{
    Cell, ComponentType, Library, LibraryCellInstance, LibraryManager, Point,
    SchematicReplacementError, SchematicState, SymbolResolver, View, ViewType, Wire,
    WireConnection,
};

struct Fixture {
    top: SchematicState,
    libraries: LibraryManager,
    masters: HashMap<String, SchematicState>,
}

const MASTER_KEY: &str = "work/amp/schematic";

fn amp_master(ports: &[&str]) -> SchematicState {
    let mut master = SchematicState::default();
    for (index, name) in ports.iter().enumerate() {
        let position = Point::new(i32::try_from(index).unwrap_or(0) * 40, 0);
        let id = master.add_component(ComponentType::Port, position);
        master
            .design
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

fn placed_instance(ports: &[&str]) -> Fixture {
    let master = amp_master(ports);
    let mut binding = LibraryCellInstance::new("work", "amp", "schematic");
    binding.bind_interface(&master.interface_ports());
    let mut masters = HashMap::new();
    masters.insert(MASTER_KEY.to_owned(), master);

    let mut top = SchematicState::default();
    let id = top.add_library_cell_component(Point::new(200, 200), binding);
    top.design
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("the placed instance is retained")
        .name = "X1".to_owned();
    top.session.editor.selection.select_only_component(id);
    top.recalculate_runtime_state();
    top.clear_undo_history();
    Fixture {
        top,
        libraries: work_library(),
        masters,
    }
}

fn terminal_point(fixture: &Fixture, terminal: &str) -> Point {
    let component = &fixture.top.design.document().components[0];
    let binding = component
        .library_cell
        .as_ref()
        .expect("the fixture places a bound cell instance");
    let symbol = SymbolResolver::new(&fixture.libraries, &fixture.masters).resolve_binding(binding);
    component
        .terminal_positions_resolved(symbol.as_ref())
        .into_iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(terminal))
        .unwrap_or_else(|| panic!("the instance presents terminal '{terminal}'"))
        .1
}

/// Draw one wire from a terminal straight out of the body, so the segment
/// cannot pass through a sibling pin and make it look connected too, as the
/// wire tool draws it: with no record of the pin it ends on. Its id.
fn draw_wire(fixture: &mut Fixture, terminal: &str) -> u64 {
    let point = terminal_point(fixture, terminal);
    let centre = fixture.top.design.document().components[0].pos;
    let away = if point.x == centre.x {
        Point::new(point.x, point.y + if point.y < centre.y { -60 } else { 60 })
    } else {
        Point::new(point.x + if point.x < centre.x { -60 } else { 60 }, point.y)
    };
    let wire_id = fixture.top.next_id();
    fixture
        .top
        .design
        .document_mut_for_test()
        .wires
        .push(Wire::segment(wire_id, point, away));
    fixture.top.recalculate_runtime_state();
    fixture.top.clear_undo_history();
    wire_id
}

/// [`draw_wire`], with the record that the wire's first end is the pin's.
fn wire_terminal(fixture: &mut Fixture, terminal: &str) {
    let wire_id = draw_wire(fixture, terminal);
    let component_id = fixture.top.design.document().components[0].id;
    fixture
        .top
        .design
        .document_mut_for_test()
        .connections
        .push(WireConnection::new(wire_id, 0, component_id, terminal));
    fixture.top.recalculate_runtime_state();
    fixture.top.clear_undo_history();
}

fn add_master_port(fixture: &mut Fixture, name: &str) {
    let master = fixture
        .masters
        .get_mut(MASTER_KEY)
        .expect("the fixture registers the master");
    let x = i32::try_from(master.design.document().components.len()).unwrap_or(0) * 40;
    let id = master.add_component(ComponentType::Port, Point::new(x, 0));
    master
        .design
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("the placed port is retained")
        .value = name.to_owned();
}

fn rename_master_port(fixture: &mut Fixture, from: &str, to: &str) {
    fixture
        .masters
        .get_mut(MASTER_KEY)
        .expect("the fixture registers the master")
        .design
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.value == from)
        .unwrap_or_else(|| panic!("the master declares port '{from}'"))
        .value = to.to_owned();
}

fn placed_interface(fixture: &Fixture) -> Vec<String> {
    fixture.top.design.document().components[0]
        .library_cell
        .as_ref()
        .expect("the instance stays bound")
        .terminal_order
        .clone()
}

#[test]
fn a_renamed_master_port_is_repaired_in_one_undo_step() {
    let mut fixture = placed_instance(&["IN", "OUT"]);
    wire_terminal(&mut fixture, "OUT");
    rename_master_port(&mut fixture, "IN", "INP");

    assert!(
        fixture
            .top
            .selected_instance_interface_is_stale(&fixture.libraries, &fixture.masters)
    );
    let summary = fixture
        .top
        .update_selected_instance_interface(&fixture.libraries, &fixture.masters)
        .expect("the repair applies");

    assert_eq!(
        summary,
        "X1 now presents the current work/amp interface (INP, OUT)"
    );
    assert_eq!(placed_interface(&fixture), ["INP", "OUT"]);
    assert!(
        !fixture
            .top
            .selected_instance_interface_is_stale(&fixture.libraries, &fixture.masters)
    );
    assert_eq!(
        fixture
            .top
            .design
            .document()
            .connections
            .iter()
            .map(|connection| connection.terminal_name.clone())
            .collect::<Vec<_>>(),
        ["OUT"],
        "the wiring of a surviving pin is carried across"
    );
    assert_eq!(
        fixture.top.undo_description(),
        Some("update instance interface")
    );
    assert!(fixture.top.undo());
    assert_eq!(placed_interface(&fixture), ["IN", "OUT"]);
    assert!(
        !fixture.top.can_undo(),
        "the repair records exactly one undo entry"
    );
}

#[test]
fn an_unmapped_but_connected_terminal_is_reported_by_name_and_left_disconnected() {
    let mut fixture = placed_instance(&["IN", "OUT"]);
    wire_terminal(&mut fixture, "IN");
    let drawn = fixture.top.design.document().wires[0].points.clone();
    rename_master_port(&mut fixture, "IN", "INP");

    let summary = fixture
        .top
        .update_selected_instance_interface(&fixture.libraries, &fixture.masters)
        .expect("the repair applies");

    assert_eq!(
        summary,
        "X1 now presents the current work/amp interface (INP, OUT); the master no longer names \
         IN, so that wiring was left in place and disconnected",
        "the dropped pin is named"
    );
    assert_eq!(
        fixture.top.design.document().wires[0].points,
        drawn,
        "the wire keeps the shape the author drew"
    );
    assert!(
        fixture.top.design.document().connections.is_empty(),
        "the dropped pin's connection is not guessed onto another terminal: {:?}",
        fixture.top.design.document().connections
    );
}

#[test]
fn an_instance_that_still_matches_its_master_is_offered_no_repair() {
    let mut fixture = placed_instance(&["IN", "OUT"]);

    assert!(
        !fixture
            .top
            .selected_instance_interface_is_stale(&fixture.libraries, &fixture.masters)
    );
    assert_eq!(
        fixture
            .top
            .update_selected_instance_interface(&fixture.libraries, &fixture.masters),
        Err(SchematicReplacementError::NoChanges)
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
    let masters = HashMap::<String, SchematicState>::new();
    assert!(!top.selected_instance_interface_is_stale(&libraries, &masters));

    // The module gains `EN`, and a clean compile writes it to the view.
    libraries
        .get_library_mut("work")
        .and_then(|library| library.get_cell_mut("vamp"))
        .and_then(|cell| cell.get_view_mut("veriloga"))
        .expect("the view")
        .metadata
        .insert("veriloga.ports".to_owned(), ports(&["IN", "OUT", "EN"]));

    assert!(top.selected_instance_interface_is_stale(&libraries, &masters));
    assert_eq!(top.stale_instance_interfaces(&libraries, &masters).len(), 1);
    top.update_selected_instance_interface(&libraries, &masters)
        .expect("the repair applies");
    let repaired = top.design.document().components[0]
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
    assert!(!top.selected_instance_interface_is_stale(&libraries, &masters));
}

#[test]
fn update_all_repairs_every_stale_instance_in_one_undo_step() {
    let mut fixture = placed_instance(&["IN", "OUT"]);
    wire_terminal(&mut fixture, "OUT");
    let binding = fixture.top.design.document().components[0]
        .library_cell
        .clone()
        .expect("the fixture places a bound cell instance");
    let second = fixture
        .top
        .add_library_cell_component(Point::new(600, 200), binding);
    fixture
        .top
        .design
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == second)
        .expect("the second instance is retained")
        .name = "X2".to_owned();
    fixture.top.recalculate_runtime_state();
    fixture.top.clear_undo_history();
    rename_master_port(&mut fixture, "IN", "INP");
    assert_eq!(
        fixture
            .top
            .stale_instance_interfaces(&fixture.libraries, &fixture.masters),
        ["X1", "X2"]
    );

    let summary = fixture
        .top
        .update_all_instance_interfaces(&fixture.libraries, &fixture.masters)
        .expect("both repairs apply");

    assert_eq!(
        summary,
        "Updated 2 instances to their masters' current interfaces: X1, X2."
    );
    let interfaces = |fixture: &Fixture| {
        fixture
            .top
            .design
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
    assert_eq!(interfaces(&fixture), [["INP", "OUT"], ["INP", "OUT"]]);
    assert!(
        fixture
            .top
            .stale_instance_interfaces(&fixture.libraries, &fixture.masters)
            .is_empty()
    );
    assert_eq!(
        fixture
            .top
            .design
            .document()
            .connections
            .iter()
            .map(|connection| connection.terminal_name.clone())
            .collect::<Vec<_>>(),
        ["OUT"],
        "the wiring of a surviving pin is carried across"
    );
    assert_eq!(
        fixture.top.undo_description(),
        Some("update all instance interfaces")
    );
    assert!(fixture.top.undo());
    assert_eq!(interfaces(&fixture), [["IN", "OUT"], ["IN", "OUT"]]);
    assert!(
        !fixture.top.can_undo(),
        "every repair is one undo entry together"
    );
    assert_eq!(
        fixture
            .top
            .update_all_instance_interfaces(&fixture.libraries, &fixture.masters)
            .map(|_| ()),
        Ok(()),
        "undone, the instances are stale again"
    );
    assert_eq!(
        fixture
            .top
            .update_all_instance_interfaces(&fixture.libraries, &fixture.masters),
        Err("Every instance already presents its master's current interface.".to_owned())
    );
}

/// A wire drawn with the wire tool records no connection to the pin it ends
/// on. When a port added to the master moves that pin, Update all instances
/// carries the wire's end with it, square, as it carries a recorded one,
/// instead of refusing the instance.
#[test]
fn update_all_carries_a_wire_drawn_with_the_wire_tool() {
    let mut fixture = placed_instance(&["IN", "OUT"]);
    let before = terminal_point(&fixture, "IN");
    draw_wire(&mut fixture, "IN");
    let far = fixture.top.design.document().wires[0].points[1];
    add_master_port(&mut fixture, "EN");
    assert_eq!(
        fixture
            .top
            .stale_instance_interfaces(&fixture.libraries, &fixture.masters),
        ["X1"]
    );

    let summary = fixture
        .top
        .update_all_instance_interfaces(&fixture.libraries, &fixture.masters)
        .expect("the repair carries the drawn wire");

    assert_eq!(summary, "Updated X1 to its master's current interface.");
    let after = terminal_point(&fixture, "IN");
    assert_ne!(after, before, "the new port moves IN");
    let wire = &fixture.top.design.document().wires[0];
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
    assert!(fixture.top.design.document().connections.is_empty());
    assert!(fixture.top.undo());
    assert_eq!(
        fixture.top.design.document().wires[0].points,
        [before, far],
        "one Undo puts the wire back with the instance"
    );
}
