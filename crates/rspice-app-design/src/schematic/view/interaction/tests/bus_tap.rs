//! Bus-tap batch context, live geometry validation and atomic undo.

use super::*;
use crate::schematic::view::requests;
use crate::workbench::design::test_host::{DesignTestHost, canvas_parts};

fn armed_bus_tap_state(sheets: bool) -> DesignTestHost {
    let mut state = DesignTestHost::default();
    let master = crate::state::CellViewRef::new("work", "tap_parent", "schematic");
    state
        .model
        .workspace
        .descend_into("X1".to_owned(), master.clone(), ViewType::Schematic);
    let bus_id = state
        .model
        .schematic
        .add_bus(vec![Point::new(0, 0), Point::new(120, 0)], None)
        .unwrap();
    let wire_id = state
        .model
        .schematic
        .add_wire(vec![Point::new(0, 20), Point::new(120, 20)])
        .unwrap();
    state.model.schematic.clear_undo_history();
    if sheets {
        state
            .model
            .workspace
            .content
            .design_management
            .bootstrap_for_cell_view(&master.key(), "Sheet 1", [bus_id, wire_id])
            .unwrap();
    }
    state.sync_active_schematic_to_workspace();
    let configuration = crate::state::PendingBusTap::new(
        BusDeclaration::parse("DATA[7:0]").unwrap(),
        BusSlice::parse("DATA[3]").unwrap(),
        BusTapOrientation::Automatic,
    )
    .unwrap();
    state.model.schematic.session.editor.pending_bus_tap = Some(
        rspice_schematic_editor::session::bus::PendingBusTapPlacement::new(
            configuration,
            requests::editor_request_source(&state),
        ),
    );
    state.model.schematic.arm_tool(Tool::BusTap);
    state
}

/// A bus is fanned out before its wires are drawn: each tap stands with an
/// open end, and is reported as not connected until a wire is drawn from it.
#[test]
fn a_tap_placed_before_its_wire_is_connected_by_drawing_the_wire() {
    use rspice_design::connectivity::{ConnectivityDiagnosticKind, extract};

    let mut state = armed_bus_tap_state(false);
    let wire = state.model.schematic.document().wires[0].id;
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_wire(wire);
    assert!(state.model.schematic.delete_selection());
    handle_bus_tap_click(&mut canvas_parts(&mut state), Point::new(18, 1), 10);
    let end = state.model.schematic.document().bus_taps[0].connection_point;
    assert_eq!(end, Point::new(20, 10));

    let schematic = &mut state.model.schematic;
    let open = |schematic: &crate::state::SchematicState| {
        extract(schematic.document(), |_| None, |_| None)
            .diagnostics
            .iter()
            .filter(|found| found.kind == ConnectivityDiagnosticKind::DanglingBusTap)
            .count()
    };
    assert_eq!(open(schematic), 1);
    schematic.add_wire(vec![end, Point::new(20, 60)]).unwrap();
    assert_eq!(open(schematic), 0);
}

#[test]
fn bus_tap_batch_revalidates_live_geometry_and_preserves_atomic_undo() {
    for sheets in [false, true] {
        let mut state = armed_bus_tap_state(sheets);
        let source = requests::editor_request_source(&state);
        for (x, bits) in [(20, "DATA[3]"), (60, "DATA[2]")] {
            handle_bus_tap_click(&mut canvas_parts(&mut state), Point::new(x, 0), 6);
            let tap = state.model.schematic.document().bus_taps.last().unwrap();
            assert_eq!(tap.bus_point, Point::new(x, 0));
            assert_eq!(tap.connection_point, Point::new(x, 20));
            assert_eq!(tap.orientation, BusTapOrientation::Down);
            assert_eq!(tap.slice.to_string(), bits);
            state.sync_active_schematic_to_workspace();
        }
        assert_eq!(state.model.schematic.document().bus_taps.len(), 2);
        let current = requests::editor_request_source(&state);
        assert_ne!(source.content_version, current.content_version);
        assert_ne!(source.topology_version, current.topology_version);
        if sheets {
            assert_ne!(source.sheet, current.sheet);
        }
        assert!(
            state
                .model
                .schematic
                .session
                .editor
                .pending_bus_tap
                .as_ref()
                .unwrap()
                .authority
                .matches(&current)
        );
        assert!(state.model.schematic.undo());
        state.sync_active_schematic_to_workspace();
        assert_eq!(state.model.schematic.document().bus_taps.len(), 1);
        // A live declaration conflict refuses the click without adding history.
        let bus = state.model.schematic.document().buses[0].clone();
        state
            .model
            .schematic
            .edit_bus_properties(
                &bus,
                Some(BusDeclaration::parse("ADDR[7:0]").unwrap()),
                &|_| true,
            )
            .unwrap();
        let version = state.model.schematic.content_version();
        handle_bus_tap_click(&mut canvas_parts(&mut state), Point::new(100, 0), 6);
        assert_eq!(state.model.schematic.document().bus_taps.len(), 1);
        assert_eq!(state.model.schematic.content_version(), version);
        assert_eq!(state.model.schematic.session.editor.tool, Tool::BusTap);
        assert!(state.model.schematic.undo());
        state.sync_active_schematic_to_workspace();
        handle_bus_tap_click(&mut canvas_parts(&mut state), Point::new(100, 0), 6);
        assert_eq!(state.model.schematic.document().bus_taps.len(), 2);
        assert!(state.model.schematic.undo());
        assert!(state.model.schematic.undo());
        assert!(state.model.schematic.document().bus_taps.is_empty());
        assert!(
            state.model.schematic.document().buses[0]
                .declaration
                .is_none()
        );
        assert!(!state.model.schematic.can_undo());
    }
}

/// A bus fans out one click per bit: each single-bit tap arms the next bit
/// down the bus, and the last bit puts the tool down.
#[test]
fn each_tap_arms_the_next_bit_and_the_last_bit_ends_the_tool() {
    let mut state = DesignTestHost::default();
    state
        .model
        .schematic
        .add_bus(vec![Point::new(0, 0), Point::new(120, 0)], None)
        .unwrap();
    let stubs = [10, 40, 70, 100];
    for x in stubs {
        state
            .model
            .schematic
            .add_wire(vec![Point::new(x - 5, 20), Point::new(x + 5, 20)])
            .unwrap();
    }
    state.model.schematic.clear_undo_history();
    state.sync_active_schematic_to_workspace();
    let configuration = crate::state::PendingBusTap::new(
        BusDeclaration::parse("DATA[3:0]").unwrap(),
        BusSlice::parse("DATA[3]").unwrap(),
        BusTapOrientation::Automatic,
    )
    .unwrap();
    state.model.schematic.session.editor.pending_bus_tap = Some(
        rspice_schematic_editor::session::bus::PendingBusTapPlacement::new(
            configuration,
            requests::editor_request_source(&state),
        ),
    );
    state.model.schematic.arm_tool(Tool::BusTap);

    for (x, bits) in stubs
        .into_iter()
        .zip(["DATA[3]", "DATA[2]", "DATA[1]", "DATA[0]"])
    {
        assert_eq!(
            state.model.schematic.session.editor.tool,
            Tool::BusTap,
            "{bits}"
        );
        handle_bus_tap_click(&mut canvas_parts(&mut state), Point::new(x, 0), 6);
        let tap = state.model.schematic.document().bus_taps.last().unwrap();
        assert_eq!(tap.slice.to_string(), bits);
        assert_eq!(tap.connection_point, Point::new(x, 20));
        state.sync_active_schematic_to_workspace();
    }
    assert_eq!(state.model.schematic.document().bus_taps.len(), 4);
    assert_eq!(state.model.schematic.session.editor.tool, Tool::Select);
}

#[test]
fn bus_tap_click_cannot_commit_after_its_context_or_permission_changes() {
    for change in [
        "design",
        "buffer",
        "occurrence",
        "sheet",
        "read-only",
        "safe-mode",
        "missing",
        "tool",
    ] {
        let mut state = armed_bus_tap_state(true);
        match change {
            "design" => state.model.design_execution_epoch += 1,
            "buffer" => state.model.active_schematic_epoch += 1,
            "occurrence" => {
                let master = state.model.workspace.content.active_schematic_reference();
                state.model.workspace.ascend_one().unwrap();
                state
                    .model
                    .workspace
                    .descend_into("X2".to_owned(), master, ViewType::Schematic);
            }
            "sheet" => {
                let master = state.model.workspace.content.active_schematic_reference();
                let catalog = state
                    .model
                    .workspace
                    .content
                    .design_management
                    .sheet_catalog_mut(&master.key())
                    .unwrap();
                let second = catalog
                    .create_sheet(
                        SheetDefinition {
                            name: "Sheet 2".to_owned(),
                        },
                        catalog.active_sheet_id(),
                    )
                    .unwrap();
                catalog.set_active(second).unwrap();
            }
            "read-only" => state.model.schematic.session.read_only = true,
            "safe-mode" => state.model.safe_mode.activate(
                crate::state::write_policy::LocalSafeModeOptions {
                    open_project_read_only: true,
                    ..Default::default()
                },
                "bus-tap test".to_owned(),
            ),
            "missing" => state.model.schematic.session.editor.pending_bus_tap = None,
            "tool" => state.model.schematic.session.editor.tool = Tool::Wire,
            _ => unreachable!(),
        }
        let content = state.model.schematic.content_version();
        let topology = state.model.schematic.topology_version();
        handle_bus_tap_click(&mut canvas_parts(&mut state), Point::new(20, 0), 6);
        assert!(
            state.model.schematic.document().bus_taps.is_empty(),
            "{change}"
        );
        assert!(
            state.model.schematic.document().buses[0]
                .declaration
                .is_none(),
            "{change}"
        );
        assert_eq!(state.model.schematic.content_version(), content, "{change}");
        assert_eq!(
            state.model.schematic.topology_version(),
            topology,
            "{change}"
        );
        assert!(!state.model.schematic.can_undo(), "{change}");
        if change != "missing" {
            assert_eq!(
                state.model.schematic.session.editor.tool,
                Tool::Select,
                "{change}"
            );
            assert!(
                state
                    .model
                    .schematic
                    .session
                    .editor
                    .pending_bus_tap
                    .is_none(),
                "{change}"
            );
        }
    }
}
