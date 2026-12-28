//! Cases for the symbol document's edit and reconciliation transactions.
//!
//! The claims here are about what a commit carries beyond geometry: whether
//! a pin rename reaches the instances that are wired to it, and what the pin
//! checks say about the interface the symbol answers to.

use super::*;
use crate::workbench::design::test_host::DesignTestHost;

use crate::diagnostics::LogSeverity;
use crate::state::{
    Cell, CellViewRef, Component, ComponentType, Library, LibraryCellInstance, Point,
    PortDirection, SchematicState, SymbolPin, View, ViewType, Wire, WireConnection,
};

const PARENT: &str = "work/top/schematic";

fn interface() -> Vec<PortSpec> {
    vec![
        PortSpec {
            name: "IN".to_owned(),
            direction: PortDirection::In,
        },
        PortSpec {
            name: "OUT".to_owned(),
            direction: PortDirection::Out,
        },
    ]
}

/// A cell whose schematic declares `IN` and `OUT`, with its symbol view open.
///
/// `parent_instances` are placed in a sibling sheet's stored buffer and one
/// more on the live sheet, so a transaction claiming to reach "every buffer
/// and the live sheet" is held to both.
fn state_with_open_symbol(parent_instances: usize) -> DesignTestHost {
    let mut state = DesignTestHost::default();

    let mut library = Library::new("work");
    let mut amp = Cell::new("amp");
    amp.add_view(View::new("schematic", ViewType::Schematic));
    amp.add_view(View::new("symbol", ViewType::Symbol));
    library.add_cell(amp);
    let mut top = Cell::new("top");
    top.add_view(View::new("schematic", ViewType::Schematic));
    library.add_cell(top);
    state.model.library_manager.add_library(library);

    let mut declaring = SchematicState::default();
    for (index, name) in ["IN", "OUT"].into_iter().enumerate() {
        let port = declaring.add_component(ComponentType::Port, Point::new(0, index as i32 * 20));
        declaring
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|component| component.id == port)
            .expect("port exists")
            .value = name.to_owned();
    }
    state.model.workspace.insert_schematic_editor(
        CellViewRef::new("work", "amp", "schematic").key(),
        declaring,
    );

    let mut parent = SchematicState::default();
    for index in 0..parent_instances {
        place_instance(&mut parent, 900 + index as u64, index as i32 * 100);
    }
    state
        .model
        .workspace
        .insert_schematic_editor(PARENT.to_owned(), parent);

    state.open_workspace_view(CellViewRef::new("work", "amp", "symbol"));
    // The live sheet is replaced when the view opens, so its instance is
    // placed afterwards.
    place_instance(&mut state.model.schematic, 800, 0);
    state
}

fn place_instance(schematic: &mut SchematicState, id: u64, x: i32) {
    let mut binding = LibraryCellInstance::new("work", "amp", "schematic");
    binding.bind_interface(&interface());
    schematic.document_mut_for_test().components.push(
        Component::new(id, ComponentType::CellInstance, Point::new(x, 0))
            .with_library_cell(binding),
    );
    schematic.document_mut_for_test().wires.push(Wire::segment(
        id + 50,
        Point::new(x, 0),
        Point::new(x + 10, 0),
    ));
    schematic
        .document_mut_for_test()
        .connections
        .push(WireConnection {
            wire_id: id + 50,
            point_index: 0,
            component_id: id,
            terminal_name: "OUT".to_owned(),
        });
}

fn terminal_names(state: &DesignTestHost) -> Vec<String> {
    let mut names: Vec<String> = state
        .model
        .workspace
        .content
        .schematic_buffers
        .get(PARENT)
        .expect("the parent buffer exists")
        .document()
        .connections
        .iter()
        .map(|connection| connection.terminal_name.clone())
        .collect();
    names.extend(
        state
            .model
            .schematic
            .document()
            .connections
            .iter()
            .map(|connection| connection.terminal_name.clone()),
    );
    names
}

/// The interface's own generated symbol: pin order, electrical types and
/// terminal placement all agree with the contract by construction.
fn contract_matching_document(state: &DesignTestHost) -> SymbolDocument {
    SymbolDocument::generated_from_ports(&crate::workbench::app::active_symbol_ports(&state.model))
}

fn pin_index(document: &SymbolDocument, name: &str) -> usize {
    document
        .pins
        .iter()
        .position(|pin| pin.name.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("{name} is declared by the interface"))
}

#[test]
fn safe_mode_locks_the_symbol_editor() {
    let mut state = state_with_open_symbol(0);
    assert!(!state.model.active_view_read_only());
    assert!(super::symbol_editor_copy_available(&state.model));

    state.model.safe_mode.active = true;
    state.model.safe_mode.applied.open_project_read_only = true;

    assert!(
        state.model.active_view_read_only(),
        "safe mode opened the project read-only, so its symbol views are too"
    );
    assert!(state.model.schematic_edit_read_only());
    assert!(
        !super::symbol_editor_copy_available(&state.model),
        "copying the cell is a project write, which safe mode refuses too"
    );

    let document = contract_matching_document(&state);
    let metadata = SymbolEditorMetadata::for_document(&document);
    assert!(
        state
            .store_active_symbol_editor_bundle(&document, &metadata)
            .is_err()
    );
    assert!(
        update_active_symbol_pins_from_contract(
            &mut state.design.symbol,
            &mut state.model,
            &mut state.workbench,
        )
        .is_err()
    );
}

#[test]
fn updating_pins_from_the_contract_adds_only_what_is_missing() {
    let mut state = state_with_open_symbol(0);
    let mut document = contract_matching_document(&state);
    let kept = document.pins[pin_index(&document, "OUT")].clone();
    document.pins.remove(pin_index(&document, "IN"));
    document.pins.push(SymbolPin::new(
        "STALE",
        PortDirection::InOut,
        Some(Point::new(0, 40)),
    ));
    let art = document.body.clone();
    let metadata = SymbolEditorMetadata::for_document(&document);
    state
        .store_active_symbol_editor_bundle(&document, &metadata)
        .expect("edit stores");

    let summary = update_active_symbol_pins_from_contract(
        &mut state.design.symbol,
        &mut state.model,
        &mut state.workbench,
    )
    .expect("the contract update runs");
    assert!(summary.contains("1 added"), "{summary}");
    assert!(summary.contains("1 left orphaned"), "{summary}");

    let updated = state
        .model
        .load_active_symbol_document()
        .expect("document loads");
    assert_eq!(updated.body, art, "body artwork is never regenerated");
    let names: Vec<&str> = updated.pins.iter().map(|pin| pin.name.as_str()).collect();
    assert!(names.contains(&"IN"), "{names:?}");
    assert!(
        names.contains(&"STALE"),
        "an orphan is kept so the symbol check can report it: {names:?}"
    );
    let added = updated.pin("IN").expect("the missing pin was created");
    assert!(added.position.is_some(), "a created pin is placed");
    assert_eq!(
        updated.pin("OUT").expect("OUT survives").position,
        kept.position,
        "an existing pin keeps its authored geometry"
    );
    assert!(
        names != ["IN", "OUT"],
        "order is only rewritten when the name sets agree exactly: {names:?}"
    );
}

#[test]
fn the_contract_update_reorders_only_on_an_exact_name_match() {
    let mut state = state_with_open_symbol(0);
    let declared: Vec<String> = crate::workbench::app::active_symbol_ports(&state.model)
        .into_iter()
        .map(|port| port.name)
        .collect();
    let mut document = contract_matching_document(&state);
    document.pins.reverse();
    let metadata = SymbolEditorMetadata::for_document(&document);
    state
        .store_active_symbol_editor_bundle(&document, &metadata)
        .expect("edit stores");

    update_active_symbol_pins_from_contract(
        &mut state.design.symbol,
        &mut state.model,
        &mut state.workbench,
    )
    .expect("the contract update runs");

    let updated = state
        .model
        .load_active_symbol_document()
        .expect("document loads");
    let names: Vec<String> = updated.pins.iter().map(|pin| pin.name.clone()).collect();
    assert_eq!(names, declared, "netlist order follows the interface");
}

#[test]
fn a_pin_rename_reaches_every_placed_instance() {
    let mut state = state_with_open_symbol(2);
    let document = contract_matching_document(&state);
    let metadata = SymbolEditorMetadata::for_document(&document);
    state
        .store_active_symbol_editor_bundle(&document, &metadata)
        .expect("edit stores");

    let mut renamed = document.clone();
    let out = pin_index(&renamed, "OUT");
    renamed.pins[out].name = "VOUT".to_owned();
    let before = state
        .model
        .load_active_symbol_document()
        .expect("document loads");
    crate::workbench::app::record_symbol_edit(
        &mut state.design.symbol,
        &state.model,
        &before,
        "Edit",
    );
    commit_active_symbol_edit(
        &mut state.design.symbol,
        &mut state.model,
        &mut state.workbench,
        &renamed,
        &metadata,
        &SymbolCommitIntent {
            renames: BTreeMap::from([("OUT".to_owned(), "VOUT".to_owned())]),
        },
    )
    .expect("the rename commits");

    assert_eq!(
        terminal_names(&state),
        ["VOUT", "VOUT", "VOUT"],
        "every placed instance follows the pin, in stored buffers and on the \
         live sheet alike"
    );
    for component in &state.model.schematic.document().components {
        let Some(binding) = component.library_cell.as_ref() else {
            continue;
        };
        assert!(
            binding.terminal_order.contains(&"VOUT".to_owned()),
            "the binding's netlist order follows too: {:?}",
            binding.terminal_order
        );
    }

    state
        .undo_active_symbol_document()
        .expect("undo runs on a writable view");

    assert_eq!(
        terminal_names(&state),
        ["OUT", "OUT", "OUT"],
        "undoing a rename puts the instance terminals back rather than \
         leaving them attached to a name the symbol no longer declares"
    );
}

/// A pin that only moved is a move. Inferring a rename from geometry is what
/// made a pin renamed in place invisible and a moved pin a false rename.
#[test]
fn a_moved_pin_is_not_a_rename() {
    let mut state = state_with_open_symbol(1);
    let document = contract_matching_document(&state);
    let metadata = SymbolEditorMetadata::for_document(&document);
    state
        .store_active_symbol_editor_bundle(&document, &metadata)
        .expect("edit stores");

    let mut moved = document.clone();
    let out = pin_index(&moved, "OUT");
    moved.pins[out].position = Some(Point::new(60, 0));
    state
        .store_active_symbol_editor_bundle(&moved, &metadata)
        .expect("the move commits");

    assert_eq!(
        terminal_names(&state),
        ["OUT", "OUT"],
        "a move leaves the terminal name alone"
    );
}

fn displaced_generated_pin() -> (DesignTestHost, SymbolDocument, SymbolDocument, Point, Point) {
    use rspice_design::symbol::generated::store_generated_symbol;

    let mut state = state_with_open_symbol(0);
    state.model.schematic = SchematicState::default();
    let ports = active_symbol_ports(&state.model);
    let fitted = contract_matching_document(&state);
    let mut old = fitted.clone();
    let out = pin_index(&old, "OUT");
    let tip = fitted.pins[out].position.expect("placed pin");
    let offset = Point::new(tip.x, tip.y + 10);
    old.pins[out].position = Some(offset);
    let view = state
        .model
        .library_manager
        .get_library_mut("work")
        .expect("work library")
        .get_cell_mut("amp")
        .expect("amp cell")
        .get_view_mut("symbol")
        .expect("symbol view");
    store_generated_symbol(view, &ports, |_| None).expect("generated symbol");
    old.store_in_view(view).expect("displaced pin");
    (state, old, fitted, tip, offset)
}

#[test]
fn auto_layout_spacing_is_part_of_the_undo_step() {
    let (mut state, _, default, _, _) = displaced_generated_pin();
    let spacing = BlockSpacing {
        pitch: 40,
        padding: 20,
    };
    let reference = state.model.workspace.content.active_view.clone();
    let ports = active_symbol_ports(&state.model);
    let preview = state
        .model
        .spaced_symbol_document(&reference, &ports, spacing);
    assert_ne!(preview.body_bounds(), default.body_bounds());
    apply_generated_layout(
        &mut state.design.symbol,
        &mut state.model,
        spacing,
        &preview,
    )
    .expect("apply");
    assert_eq!(
        state.model.generated_symbol_document(&reference, &ports),
        preview
    );
    assert!(state.undo_active_symbol_document().expect("undo"));
    assert_eq!(
        state.model.generated_symbol_document(&reference, &ports),
        default
    );
}

#[test]
fn auto_layout_refuses_to_detach_a_bus_without_recording_an_edit() {
    use rspice_design::schematic::bus::Bus;

    let (mut state, old, fitted, _, offset) = displaced_generated_pin();
    let mut parent = SchematicState::default();
    place_instance(&mut parent, 900, 0);
    let drawing = parent.document_mut_for_test();
    drawing.wires.clear();
    drawing.connections.clear();
    drawing
        .buses
        .push(Bus::segment(960, offset, Point::new(offset.x + 80, offset.y), None).expect("bus"));
    state
        .model
        .workspace
        .insert_schematic_editor(PARENT.to_owned(), parent);
    let reason = apply_generated_layout(
        &mut state.design.symbol,
        &mut state.model,
        BlockSpacing::default(),
        &fitted,
    )
    .expect_err("the bus cannot follow");
    assert!(reason.contains("bus"), "{reason}");
    assert_eq!(
        state.model.load_active_symbol_document().expect("symbol"),
        old
    );
    assert!(!state.can_undo_active_symbol_document());
}

#[test]
fn auto_layout_moves_a_wired_pin_and_undo_restores_the_generated_symbol() {
    use rspice_design::symbol::generated::is_generated_symbol;

    let (mut state, old, fitted, tip, offset) = displaced_generated_pin();
    let mut parent = SchematicState::default();
    place_instance(&mut parent, 900, 0);
    parent.document_mut_for_test().wires[0].points = vec![offset, Point::new(tip.x + 80, offset.y)];
    state
        .model
        .workspace
        .insert_schematic_editor(PARENT.to_owned(), parent);
    let connected = |state: &DesignTestHost, at| {
        state.model.workspace.content.schematic_buffers[PARENT]
            .document()
            .wires
            .iter()
            .any(|wire| wire.points.first() == Some(&at) || wire.points.last() == Some(&at))
    };
    assert!(connected(&state, offset));
    assert!(
        apply_generated_layout(
            &mut state.design.symbol,
            &mut state.model,
            BlockSpacing::default(),
            &old
        )
        .is_err(),
        "the preview is stale"
    );
    assert!(!state.can_undo_active_symbol_document());
    apply_generated_layout(
        &mut state.design.symbol,
        &mut state.model,
        BlockSpacing::default(),
        &fitted,
    )
    .expect("refit");
    assert_eq!(
        state.model.load_active_symbol_document().expect("symbol"),
        fitted
    );
    assert!(connected(&state, tip));
    assert!(is_generated_symbol(
        state
            .model
            .library_manager
            .get_library("work")
            .expect("work library")
            .get_cell("amp")
            .expect("amp cell")
            .get_view("symbol")
            .expect("symbol view")
    ));
    assert!(state.undo_active_symbol_document().expect("undo"));
    assert_eq!(
        state.model.load_active_symbol_document().expect("symbol"),
        old
    );
    assert!(connected(&state, offset));
}

/// A symbol seeded from an interface reads back from its view unchanged.
#[test]
fn a_generated_symbol_round_trips_through_its_view() {
    let ports = interface();

    let direct = SymbolDocument::generated_from_ports(&ports);
    let mut view = View::new("symbol", ViewType::Symbol);
    direct.store_in_view(&mut view).expect("stores");
    let round_tripped = SymbolDocument::load_from_view(&view).expect("loads");

    assert_eq!(direct, round_tripped);
}

/// A symbol view whose paired schematic declares `count` ports that the
/// symbol places none of, so the pin checks report one finding per port.
fn state_with_unplaced_amp_symbol_pins(count: usize) -> DesignTestHost {
    let mut state = DesignTestHost::default();

    let mut library = Library::new("work");
    let mut amp = Cell::new("amp");
    amp.add_view(View::new("schematic", ViewType::Schematic));
    amp.add_view(View::new("symbol", ViewType::Symbol));
    library.add_cell(amp);
    state.model.library_manager.add_library(library);

    let mut schematic = SchematicState::default();
    for index in 0..count {
        let port_id = schematic.add_component(ComponentType::Port, Point::new(index as i32, 0));
        schematic
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|component| component.id == port_id)
            .expect("port exists")
            .value = format!("P{index}");
    }
    state.model.workspace.insert_schematic_editor(
        CellViewRef::new("work", "amp", "schematic").key(),
        schematic,
    );
    state.open_workspace_view(CellViewRef::new("work", "amp", "symbol"));
    state
        .store_active_symbol_document(&SymbolDocument::default())
        .expect("symbol document stores");
    state
}

/// Every finding becomes a published record and the Console gets one line.
///
/// The check used to write one anchored log row per finding as well, capped
/// at fifty. That put each finding on the Problems page twice — once from
/// the result and once from the log — counted it twice in the tab strip, and
/// left the findings past the cap reachable only through the navigation
/// commands, while the result always carried every one.
#[test]
fn symbol_pin_checks_keep_every_finding_and_log_one_line() {
    let mut state = state_with_unplaced_amp_symbol_pins(55);

    let facts = state.slot_facts();
    run_active_symbol_pin_checks(&mut state.model, facts);

    assert_eq!(
        active_symbol_pin_finding_count(&state.model),
        Some(55),
        "every finding is a record, not a receipt the page has to be told about",
    );
    let entries: Vec<_> = state.model.log_buffer.entries().collect();
    assert!(
        entries.iter().all(|entry| entry.anchor.is_none()),
        "a finding is a published record, not a line copied into the log",
    );
    let lines: Vec<_> = entries
        .iter()
        .filter(|entry| entry.message.contains("Symbol pin check:"))
        .collect();
    assert_eq!(
        lines.len(),
        1,
        "one line for the check, not one per finding"
    );
    assert_eq!(
        lines[0].severity,
        LogSeverity::Info,
        "a check having run is an event, not a problem of its own",
    );
    assert!(lines[0].message.contains("55 findings"));
}

/// The pin findings are decided by the stamps of what the checks read: a
/// reading with no edit digests nothing, and an edit to the artwork or to the
/// drawing the contract is read from stales them.
#[test]
fn pin_findings_digest_nothing_while_idle_and_stale_on_either_input() {
    use crate::workbench::app_state::diagnostic_store::digest_memo::{
        computed_digests, reset_computed_digests,
    };

    let subject = CellViewRef::new("work", "amp", "symbol");
    let current = |state: &DesignTestHost| {
        let batch = state
            .model
            .diagnostics
            .batch(&DiagnosticInputs::SymbolPins {
                subject: subject.clone(),
            })
            .expect("the pin checks published");
        state.diagnostic_batch_standing(batch).is_current()
    };
    let mut state = state_with_unplaced_amp_symbol_pins(1);
    let facts = state.slot_facts();
    run_active_symbol_pin_checks(&mut state.model, facts);
    assert!(current(&state));

    reset_computed_digests();
    assert!(current(&state));
    assert_eq!(
        computed_digests(),
        0,
        "a reading with no edit digests nothing"
    );

    state
        .store_active_symbol_document(&SymbolDocument {
            pins: vec![SymbolPin::new(
                "P0",
                PortDirection::In,
                Some(Point::new(0, 0)),
            )],
            ..SymbolDocument::default()
        })
        .expect("symbol document stores");
    assert!(
        !current(&state),
        "an edit to the artwork stales the findings"
    );

    let facts = state.slot_facts();
    run_active_symbol_pin_checks(&mut state.model, facts);
    assert!(current(&state));
    state.model.workspace.insert_schematic_editor(
        CellViewRef::new("work", "amp", "schematic").key(),
        SchematicState::default(),
    );
    assert!(
        !current(&state),
        "an edit to the drawing the contract is read from stales the findings"
    );
}
