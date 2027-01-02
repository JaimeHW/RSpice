//! Pointer transactions through real egui frames, navigation and persistence, drawn through a
//! whole application.

use crate::workbench::app::*;
use crate::workbench::app_state::AppState;
use egui::Context;
use rspice_app_design::workbench::app_state::interaction_state::DragType;
use rspice_app_state::state::{ComponentType, Point, SchematicState, Tool, Wire};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_ui_kit::raster::HeadlessContext as _;

#[test]
fn gesture_release_commits_selection_and_wire_vertex_moves_once() {
    for wires in [false, true] {
        let mut fixture = Fixture::new(wires);
        let original = fixture.app.state.model.schematic.clone();
        fixture.drag(if wires {
            DragType::WireVertex
        } else {
            DragType::MoveSelection
        });
        assert!(
            original.document().components
                != fixture.app.state.model.schematic.document().components
                || original.document().wires != fixture.app.state.model.schematic.document().wires
        );
        fixture.frame(vec![fixture.button(170.0, false)], true);
        assert!(!fixture.app.state.model.schematic.has_pending_operation());
        assert!(fixture.app.state.model.schematic.undo());
        assert_eq!(
            original.document().components,
            fixture.app.state.model.schematic.document().components
        );
        assert_eq!(
            original.document().wires,
            fixture.app.state.model.schematic.document().wires
        );
        assert!(!fixture.app.state.model.schematic.can_undo());
    }
}

#[test]
fn gesture_escape_restores_geometry_and_release_cannot_recommit_it() {
    let mut fixture = Fixture::new(false);
    fixture.drag(DragType::MoveSelection);
    let selection = fixture
        .app
        .state
        .model
        .schematic
        .session
        .editor
        .selection
        .clone();
    fixture.frame(
        vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
        true,
    );
    assert_eq!(
        fixture.app.state.model.schematic.document().components[0].pos,
        Point::new(100, 100)
    );
    assert_eq!(
        fixture.app.state.model.schematic.session.editor.selection,
        selection
    );
    fixture.frame(vec![fixture.button(170.0, false)], true);
    assert!(!fixture.app.state.model.schematic.can_undo());
    assert!(!fixture.app.state.model.schematic.session.is_dirty);
    fixture.drag(DragType::MoveSelection);
    fixture.frame(vec![fixture.button(170.0, false)], true);
    assert!(fixture.app.state.model.schematic.can_undo());
}

#[test]
fn gesture_returning_to_start_preserves_the_original_dirty_state() {
    for was_dirty in [false, true] {
        let mut fixture = Fixture::new(false);
        fixture.app.state.model.schematic.session.is_dirty = was_dirty;
        fixture.drag(DragType::MoveSelection);
        fixture.frame(
            vec![egui::Event::PointerMoved(
                fixture.origin + egui::vec2(100.0, 100.0),
            )],
            true,
        );
        fixture.frame(vec![fixture.button(100.0, false)], true);
        assert_eq!(
            fixture.app.state.model.schematic.document().components[0].pos,
            Point::new(100, 100)
        );
        assert_eq!(
            fixture.app.state.model.schematic.session.is_dirty,
            was_dirty
        );
        assert!(!fixture.app.state.model.schematic.can_undo());
        assert!(!fixture.app.state.model.schematic.has_pending_operation());
    }
}

/// The press copies the drag's undo baseline before the drag begins. An edit
/// made while the button is held moves the document on from that copy, so
/// the drag captures its own and undoing it keeps the edit.
#[test]
fn an_edit_while_the_button_is_held_survives_undoing_the_drag() {
    let mut fixture = Fixture::new(false);
    fixture.frame(
        vec![
            egui::Event::PointerMoved(fixture.origin + egui::vec2(100.0, 100.0)),
            fixture.button(100.0, true),
        ],
        true,
    );
    let add_wire = |schematic: &mut SchematicState| {
        schematic.document_mut_for_test().wires.push(Wire::new(
            9,
            vec![Point::new(300, 300), Point::new(340, 300)],
        ));
    };
    assert!(
        fixture
            .app
            .state
            .model
            .schematic
            .with_undo("add wire", add_wire)
    );
    let edited = fixture.app.state.model.schematic.document().wires.clone();
    for x in [110.0, 170.0] {
        fixture.frame(
            vec![egui::Event::PointerMoved(
                fixture.origin + egui::vec2(x, 100.0),
            )],
            true,
        );
    }
    assert!(fixture.app.state.schematic_drag_in_progress());
    fixture.frame(vec![fixture.button(170.0, false)], true);
    assert_ne!(
        fixture.app.state.model.schematic.document().components[0].pos,
        Point::new(100, 100)
    );

    assert!(fixture.app.state.model.schematic.undo());
    assert_eq!(
        fixture.app.state.model.schematic.document().components[0].pos,
        Point::new(100, 100)
    );
    assert_eq!(fixture.app.state.model.schematic.document().wires, edited);
    assert!(fixture.app.state.model.schematic.undo());
    assert!(!fixture.app.state.model.schematic.can_undo());
}

#[test]
fn gesture_focus_loss_and_touch_cancel_restore_the_baseline() {
    for cause in 0..2 {
        let mut fixture = Fixture::new(false);
        fixture.drag(DragType::MoveSelection);
        let events = match cause {
            0 => vec![],
            _ => vec![
                egui::Event::Touch {
                    device_id: egui::TouchDeviceId(1),
                    id: egui::TouchId(1),
                    phase: egui::TouchPhase::Cancel,
                    pos: fixture.origin + egui::vec2(170.0, 100.0),
                    force: None,
                },
                fixture.button(170.0, false),
            ],
        };
        fixture.frame(events, cause != 0);
        assert_eq!(
            fixture.app.state.model.schematic.document().components[0].pos,
            Point::new(100, 100)
        );
        assert!(!fixture.app.state.model.schematic.has_pending_operation());
        assert!(!fixture.app.state.model.schematic.can_undo());
    }
}

/// A drag goes on while the left button is down: past the edge of the window,
/// and beside the middle button, which pans, and the right one, which opens no
/// menu then. Letting the left button go puts the part down, as one step.
#[test]
fn a_drag_lives_until_the_left_button_is_let_go() {
    let other = |fixture: &Fixture, button, x: f32, pressed| egui::Event::PointerButton {
        pos: fixture.origin + egui::vec2(x, 100.0),
        button,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let moved = |fixture: &Fixture, x: f32| {
        egui::Event::PointerMoved(fixture.origin + egui::vec2(x, 100.0))
    };
    let at = |fixture: &Fixture| {
        fixture.app.state.model.schematic.document().components[0]
            .pos
            .x
    };
    let ways = [
        None,
        Some(egui::PointerButton::Middle),
        Some(egui::PointerButton::Secondary),
    ];
    for way in ways {
        let mut fixture = Fixture::new(false);
        fixture.drag(DragType::MoveSelection);
        let carried = at(&fixture);
        assert!(carried > 100);
        for _ in 0..2 {
            match way {
                None => fixture.frame(vec![egui::Event::PointerGone], true),
                Some(button) => {
                    for pressed in [true, false] {
                        let event = other(&fixture, button, 170.0, pressed);
                        fixture.frame(vec![event], true);
                    }
                }
            }
            assert!(fixture.app.state.schematic_drag_in_progress());
            assert!(!egui::Popup::is_any_open(&fixture.ctx), "no menu");
        }
        let event = moved(&fixture, 230.0);
        fixture.frame(vec![event], true);
        let farther = at(&fixture);
        assert!(farther > carried, "it still follows: {farther}");
        fixture.frame(vec![fixture.button(230.0, false)], true);
        assert!(!fixture.app.state.model.schematic.has_pending_operation());
        assert_eq!(at(&fixture), farther);
        assert!(fixture.app.state.model.schematic.undo());
        assert_eq!(at(&fixture), 100);
        assert!(!fixture.app.state.model.schematic.can_undo());
    }
}

/// A release the window was never told of, made over another program, is
/// taken from the press that follows it: the part is put down where it is.
#[test]
fn a_drag_whose_release_was_never_told_ends_with_the_next_press() {
    let mut fixture = Fixture::new(false);
    fixture.drag(DragType::MoveSelection);
    let carried = fixture.app.state.model.schematic.document().components[0].pos;
    fixture.frame(vec![fixture.button(170.0, true)], true);
    assert!(!fixture.app.state.model.schematic.has_pending_operation());
    assert_eq!(
        fixture.app.state.model.schematic.document().components[0].pos,
        carried
    );
    assert!(fixture.app.state.model.schematic.can_undo());
}

#[test]
fn gesture_tool_and_workspace_changes_cancel_without_starting_a_new_edit() {
    for workspace_change in [false, true] {
        let mut fixture = Fixture::new(false);
        fixture.drag(DragType::MoveSelection);
        if workspace_change {
            fixture.app.state.workbench.activate(Workspace::Results);
        } else {
            fixture.app.state.model.schematic.arm_tool(Tool::Wire);
        }
        fixture.frame(vec![], true);
        assert_eq!(
            fixture.app.state.model.schematic.document().components[0].pos,
            Point::new(100, 100)
        );
        assert!(!fixture.app.state.model.schematic.has_pending_operation());
        assert!(
            !fixture
                .app
                .state
                .model
                .schematic
                .session
                .editor
                .wire_drawing
                .active
        );
    }
}

#[test]
fn gesture_stale_owner_cannot_cancel_a_new_transaction() {
    let mut fixture = Fixture::new(false);
    fixture.drag(DragType::MoveSelection);
    fixture.app.state.model.schematic.cancel_operation();
    fixture
        .app
        .state
        .model
        .schematic
        .begin_operation("new edit");
    fixture
        .app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .components[0]
        .value = "2k".to_owned();
    fixture.app.state.cancel_schematic_drag();
    assert!(fixture.app.state.model.schematic.has_pending_operation());
    assert_eq!(
        fixture.app.state.model.schematic.document().components[0].value,
        "2k"
    );
    assert!(fixture.app.state.model.schematic.end_operation());
}

#[test]
fn gesture_project_and_session_snapshots_preserve_committed_geometry() {
    let mut fixture = Fixture::new(false);
    fixture.drag(DragType::MoveSelection);
    fixture.app.state.sync_active_schematic_to_workspace();
    let project =
        rspice_app_services::workbench::lifecycle::project_lifecycle::snapshot(&fixture.app.state)
            .unwrap();
    let key = fixture.app.state.model.workspace.content.active_key();
    assert_eq!(
        project.file.workspace.schematic_buffers[&key]
            .document()
            .components[0]
            .pos,
        Point::new(100, 100)
    );
    let json = serde_json::to_string(&fixture.app.state).unwrap();
    let restored: AppState = serde_json::from_str(&json).unwrap();
    assert_eq!(
        restored.model.workspace.content.schematic_buffers[&key]
            .document()
            .components[0]
            .pos,
        Point::new(100, 100)
    );
    assert!(fixture.app.state.schematic_drag_in_progress());
    assert_ne!(
        fixture.app.state.model.schematic.document().components[0].pos,
        Point::new(100, 100)
    );
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn gesture_native_save_acceptance_rebases_cancel_and_release_dirty_state() {
    use rspice_app_services::workbench::lifecycle::project_lifecycle::{
        DestinationAuthority, SaveScope, has_unsaved_changes, save_native,
    };
    for dirty_before_drag in [false, true] {
        for completion in 0..3 {
            let mut fixture = Fixture::new(false);
            let path = std::env::temp_dir().join(format!(
                "rspice-gesture-save-{}.rspiceproj",
                uuid::Uuid::new_v4(),
            ));
            save_native(
                &mut fixture.app.state,
                SaveScope::AllDocuments,
                &path,
                DestinationAuthority::UserSelected,
            )
            .unwrap();
            if dirty_before_drag {
                fixture
                    .app
                    .state
                    .model
                    .schematic
                    .with_undo("change resistor", |schematic| {
                        schematic.document_mut_for_test().components[0].value = "2k".to_owned();
                    });
            }
            fixture.drag(DragType::MoveSelection);
            save_native(
                &mut fixture.app.state,
                SaveScope::AllDocuments,
                &path,
                DestinationAuthority::UserSelected,
            )
            .unwrap();
            let saved = rspice_app_services::io::load_project_file(&path).unwrap();
            let key = fixture.app.state.model.workspace.content.active_key();
            assert_eq!(
                saved.file.workspace.schematic_buffers[&key]
                    .document()
                    .components[0]
                    .pos,
                Point::new(100, 100)
            );
            assert!(fixture.app.state.schematic_drag_in_progress());
            assert!(has_unsaved_changes(&fixture.app.state));
            match completion {
                0 => {
                    fixture.app.state.cancel_schematic_drag();
                }
                1 => fixture.frame(
                    vec![egui::Event::PointerMoved(
                        fixture.origin + egui::vec2(100.0, 100.0),
                    )],
                    true,
                ),
                _ => {}
            }
            fixture.frame(
                vec![fixture.button(if completion == 1 { 100.0 } else { 170.0 }, false)],
                true,
            );
            assert_eq!(has_unsaved_changes(&fixture.app.state), completion == 2);
            assert_eq!(
                fixture.app.state.model.schematic.session.is_dirty,
                completion == 2,
                "dirty before drag={dirty_before_drag}, completion={completion}"
            );
            assert!(!fixture.app.state.model.schematic.has_pending_operation());
            for suffix in ["", ".bak", ".rspice.lock"] {
                let mut artifact = path.as_os_str().to_os_string();
                artifact.push(suffix);
                let _ = std::fs::remove_file(std::path::PathBuf::from(artifact));
            }
        }
    }
}

#[test]
fn gesture_previews_remain_part_of_execution_and_replacement_guards() {
    use rspice_app_services::workbench::lifecycle::project_lifecycle::{
        begin_project_replacement, generated_netlist_input_digest, validate_project_replacement,
    };
    let mut fixture = Fixture::new(false);
    let baseline = generated_netlist_input_digest(&fixture.app.state).unwrap();
    let replacement = begin_project_replacement(&mut fixture.app.state).unwrap();
    fixture.drag(DragType::MoveSelection);
    assert_ne!(
        generated_netlist_input_digest(&fixture.app.state).unwrap(),
        baseline
    );
    assert!(validate_project_replacement(&fixture.app.state, replacement).is_err());
    fixture.app.state.cancel_schematic_drag();
    assert_eq!(
        generated_netlist_input_digest(&fixture.app.state).unwrap(),
        baseline
    );
    assert!(validate_project_replacement(&fixture.app.state, replacement).is_ok());
}

#[test]
fn gesture_document_navigation_rolls_back_before_buffering_the_original() {
    let mut fixture = Fixture::new(false);
    let original = fixture
        .app
        .state
        .model
        .workspace
        .content
        .active_schematic_reference();
    let second = fixture.second_document();
    fixture.drag(DragType::MoveSelection);
    fixture.app.state.open_workspace_view(second.clone());
    assert_eq!(
        fixture.app.state.model.workspace.content.active_view,
        second
    );
    let buffer = &fixture.app.state.model.workspace.content.schematic_buffers[&original.key()];
    assert_eq!(buffer.document().components[0].pos, Point::new(100, 100));
    assert!(buffer.pending_operation_id().is_none());
    fixture.app.state.open_workspace_view(original);
    fixture.frame(vec![fixture.button(170.0, false)], true);
    assert!(!fixture.app.state.model.schematic.can_undo());
    assert_eq!(
        fixture.app.state.model.schematic.document().components[0].pos,
        Point::new(100, 100)
    );
}

#[test]
fn gesture_occurrence_and_sheet_changes_cancel_the_original_transaction() {
    use rspice_app_state::state::{SheetDefinition, ViewType};
    for occurrence_change in [false, true] {
        let mut fixture = Fixture::new(false);
        let master = fixture.enter_reused_master();
        let id = fixture.app.state.model.schematic.document().components[0].id;
        let first = fixture
            .app
            .state
            .model
            .workspace
            .content
            .design_management
            .bootstrap_for_cell_view(&master.key(), "Sheet 1", [id])
            .unwrap();
        let catalog = fixture
            .app
            .state
            .model
            .workspace
            .content
            .design_management
            .sheet_catalog_mut(&master.key())
            .unwrap();
        let second = catalog
            .create_sheet(
                SheetDefinition {
                    name: "Sheet 2".into(),
                },
                Some(first),
            )
            .unwrap();
        catalog.set_active(first).unwrap();
        fixture.drag(DragType::MoveSelection);
        if occurrence_change {
            fixture.app.state.model.workspace.ascend_one().unwrap();
            fixture.app.state.model.workspace.descend_into(
                "X2".into(),
                master,
                ViewType::Schematic,
            );
        } else {
            fixture
                .app
                .state
                .model
                .workspace
                .content
                .design_management
                .sheet_catalog_mut(&master.key())
                .unwrap()
                .set_active(second)
                .unwrap();
        }
        assert!(!fixture.app.state.schematic_drag_in_progress());
        fixture.frame(vec![fixture.button(170.0, false)], true);
        assert_eq!(
            fixture.app.state.model.schematic.document().components[0].pos,
            Point::new(100, 100)
        );
        assert!(!fixture.app.state.model.schematic.has_pending_operation());
        assert!(!fixture.app.state.model.schematic.can_undo());
    }
}

/// A sheet switch that interrupts a drag lets go of it before it writes the
/// drawing back: the buffer of the sheet left holds the geometry it had
/// before the press, and nothing is left to undo.
#[test]
fn switching_sheets_mid_drag_leaves_the_first_sheets_buffer_as_before_the_drag() {
    use rspice_app_state::state::SheetDefinition;
    let mut fixture = Fixture::new(false);
    let key = fixture
        .app
        .state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    let id = fixture.app.state.model.schematic.document().components[0].id;
    let designs = &mut fixture.app.state.model.workspace.content.design_management;
    let first = designs
        .bootstrap_for_cell_view(&key, "Sheet 1", [id])
        .unwrap();
    let catalog = designs.sheet_catalog_mut(&key).unwrap();
    let second = catalog
        .create_sheet(
            SheetDefinition {
                name: "Sheet 2".into(),
            },
            Some(first),
        )
        .unwrap();
    catalog.set_active(first).unwrap();
    fixture.drag(DragType::MoveSelection);

    let state = &mut fixture.app.state;
    rspice_app_sheets::workbench::app::actions::sheets::activate_sheet(
        &mut state.model,
        &mut state.workbench,
        &mut *state.design,
        second,
    )
    .expect("the switch publishes");

    assert!(!state.schematic_drag_in_progress());
    assert!(!state.model.schematic.has_pending_operation());
    assert!(!state.model.schematic.can_undo());
    let buffer = state.model.workspace.schematic_editor(&key).unwrap();
    assert_eq!(buffer.document().components[0].pos, Point::new(100, 100));
}

/// Copy the fixture's resistor and Paste it, with the pointer over the
/// canvas at screen `(x, 100)`.
fn float_a_pasted_resistor(fixture: &mut Fixture, x: f32) {
    let id = fixture.app.state.model.schematic.document().components[0].id;
    fixture
        .app
        .state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(id);
    fixture.app.execute_command_key(ids::COPY);
    fixture.frame(
        vec![egui::Event::PointerMoved(
            fixture.origin + egui::vec2(x, 100.0),
        )],
        true,
    );
    crate::workbench::commands::tests::paste_by_key(&mut fixture.app);
}

/// Paste floats the copy under the pointer: nothing lands until the click,
/// R turns the ghost, history waits while it floats, and the click places
/// it as one undo step where the pointer put it (audit G-1).
#[test]
fn a_paste_follows_the_pointer_turns_with_r_and_lands_on_the_click() {
    use rspice_app_state::state::Rotation;

    let mut fixture = Fixture::new(false);
    float_a_pasted_resistor(&mut fixture, 300.0);
    assert_eq!(
        fixture
            .app
            .state
            .model
            .schematic
            .document()
            .components
            .len(),
        1
    );
    let start = fixture
        .app
        .state
        .design
        .floating_paste
        .as_ref()
        .expect("the paste floats")
        .at();
    assert!(!fixture.app.command_key_enabled(ids::UNDO));

    fixture.frame(vec![key(egui::Key::R)], true);
    fixture.frame(
        vec![egui::Event::PointerMoved(
            fixture.origin + egui::vec2(400.0, 100.0),
        )],
        true,
    );
    let floating = fixture
        .app
        .state
        .design
        .floating_paste
        .as_ref()
        .expect("still floating");
    let at = floating.at();
    assert!(
        at.x > start.x && at.y == start.y,
        "the copy did not follow: {start:?} -> {at:?}"
    );
    assert_eq!(floating.objects.components[0].rotation, Rotation::R90);
    assert_eq!(
        fixture
            .app
            .state
            .model
            .schematic
            .document()
            .components
            .len(),
        1
    );

    fixture.frame(vec![fixture.button(400.0, true)], true);
    fixture.frame(vec![fixture.button(400.0, false)], true);

    assert!(fixture.app.state.design.floating_paste.is_none());
    let document = fixture.app.state.model.schematic.document();
    assert_eq!(document.components.len(), 2, "the click placed the copy");
    let pasted = &document.components[1];
    assert_eq!(pasted.rotation, Rotation::R90);
    let grid = document.grid_size;
    assert!(pasted.pos.x % grid == 0 && pasted.pos.y % grid == 0);
    assert!(fixture.app.command_key_enabled(ids::UNDO));
    assert!(
        fixture.app.state.model.schematic.undo(),
        "the paste is one undo step"
    );
    assert_eq!(
        fixture
            .app
            .state
            .model
            .schematic
            .document()
            .components
            .len(),
        1
    );
    assert!(!fixture.app.state.model.schematic.can_undo());
}

/// Carried to the canvas edge, a floating copy pans the view and keeps
/// following the pointer; with nothing carried, the same pointer pans
/// nothing (audit G-5).
#[test]
fn a_copy_carried_to_the_canvas_edge_pans_the_view() {
    let mut fixture = Fixture::new(false);
    let near_right_edge = fixture.origin + egui::vec2(590.0, 100.0);
    let pan_before = fixture.app.state.model.schematic.session.editor.pan;
    for _ in 0..3 {
        fixture.frame(vec![egui::Event::PointerMoved(near_right_edge)], true);
    }
    assert_eq!(
        fixture.app.state.model.schematic.session.editor.pan, pan_before,
        "an idle pointer at the edge moved the view"
    );

    float_a_pasted_resistor(&mut fixture, 300.0);
    fixture.frame(Vec::new(), true);
    fixture.frame(vec![egui::Event::PointerMoved(near_right_edge)], true);
    let first = fixture.app.state.model.schematic.session.editor.pan;
    let at_first = fixture
        .app
        .state
        .design
        .floating_paste
        .as_ref()
        .expect("floating")
        .at();
    for _ in 0..5 {
        fixture.frame(vec![], true);
    }
    let later = fixture.app.state.model.schematic.session.editor.pan;
    let at_later = fixture
        .app
        .state
        .design
        .floating_paste
        .as_ref()
        .expect("floating")
        .at();
    assert!(
        later.0 < first.0,
        "the view did not pan right: {first:?} -> {later:?}"
    );
    assert_eq!(later.1, first.1);
    assert!(
        at_later.x > at_first.x,
        "the copy did not ride the pan: {at_first:?} -> {at_later:?}"
    );
}

/// A label on the pointer moves the view only once the pointer is brought to
/// the edge from inside the canvas: a click or a key there ends it, as when
/// the box a net was named in closes under the pointer. The view stops once
/// the end of the sheet stands in its middle.
#[test]
fn the_view_follows_a_pointer_brought_to_the_edge_as_far_as_the_sheet() {
    let mut fixture = Fixture::new(false);
    fixture.app.state.model.schematic.arm_tool(Tool::Label);
    let inside = fixture.origin + egui::vec2(300.0, 200.0);
    let at_edge = fixture.origin + egui::vec2(590.0, 200.0);
    let pan = |fixture: &Fixture| fixture.app.state.model.schematic.session.editor.pan;
    let rest = |fixture: &mut Fixture| {
        let before = pan(fixture);
        for _ in 0..5 {
            fixture.frame(vec![], true);
        }
        pan(fixture).0 - before.0
    };

    fixture.frame(vec![egui::Event::PointerMoved(at_edge)], true);
    assert_eq!(rest(&mut fixture), 0.0, "it came from outside");
    fixture.frame(vec![egui::Event::PointerMoved(inside)], true);
    fixture.frame(vec![egui::Event::PointerMoved(at_edge)], true);
    assert!(rest(&mut fixture) < 0.0, "it was brought there");
    let key = |pressed| egui::Event::Key {
        key: egui::Key::F13,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    fixture.frame(vec![key(true), key(false)], true);
    assert_eq!(rest(&mut fixture), 0.0, "a key was pressed there");

    fixture.frame(vec![egui::Event::PointerMoved(inside)], true);
    fixture.frame(vec![egui::Event::PointerMoved(at_edge)], true);
    let model = &fixture.app.state.model;
    let right = model.active_drawing_sheet().geometry.paper.as_tuple().2;
    let zoom = model.schematic.session.editor.zoom;
    for _ in 0..2_000 {
        fixture.frame(vec![], true);
    }
    assert_eq!(rest(&mut fixture), 0.0, "there is no more of the sheet");
    let end = pan(&fixture).0 + right * zoom;
    assert!((end - 300.0).abs() < 1.0, "the sheet ends at {end}");
}

/// A selection box dragged to the canvas edge pans the view while the
/// button is held, and the box keeps growing across what comes into view.
#[test]
fn a_selection_box_held_at_the_canvas_edge_pans_the_view() {
    let mut fixture = Fixture::new(false);
    let press = fixture.origin + egui::vec2(300.0, 300.0);
    let near_right_edge = fixture.origin + egui::vec2(590.0, 300.0);
    let button = |pressed| egui::Event::PointerButton {
        pos: press,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    fixture.frame(vec![egui::Event::PointerMoved(press), button(true)], true);
    fixture.frame(
        vec![egui::Event::PointerMoved(press + egui::vec2(40.0, 0.0))],
        true,
    );
    fixture.frame(vec![egui::Event::PointerMoved(near_right_edge)], true);
    let editor = &fixture.app.state.model.schematic.session.editor;
    assert!(editor.selection_rect.is_active(), "no selection box began");
    let (first_pan, first_reach) = (editor.pan, editor.selection_rect.current.x);
    for _ in 0..5 {
        fixture.frame(vec![], true);
    }
    let editor = &fixture.app.state.model.schematic.session.editor;
    assert!(
        editor.pan.0 < first_pan.0,
        "the view did not pan right: {first_pan:?} -> {:?}",
        editor.pan
    );
    assert!(
        editor.selection_rect.current.x > first_reach,
        "the box did not grow with the pan: {first_reach} -> {}",
        editor.selection_rect.current.x
    );
}

/// A double-click on a wire shows its whole net in the inspector: every wire
/// of the net is selected and lit, and a closed inspector opens.
#[test]
fn a_double_click_on_a_wire_shows_its_net_in_the_inspector() {
    let mut fixture = Fixture::new(true);
    fixture.app.state.workbench.inspector_visible = false;
    let on_wire = fixture.origin + egui::vec2(150.0, 100.0);
    let button = |pressed| egui::Event::PointerButton {
        pos: on_wire,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    fixture.frame(vec![egui::Event::PointerMoved(on_wire), button(true)], true);
    fixture.frame(vec![button(false)], true);
    fixture.frame(vec![button(true)], true);
    fixture.frame(vec![button(false)], true);

    let editor = &fixture.app.state.model.schematic.session.editor;
    let selected: std::collections::BTreeSet<u64> =
        editor.selection.wires.iter().copied().collect();
    assert_eq!(selected, [1, 2].into(), "the whole net is selected");
    assert!(
        editor.net_highlight.selected_net_name.is_some(),
        "the net is lit"
    );
    assert!(
        fixture.app.state.workbench.inspector_visible,
        "the inspector opened"
    );
}

/// The fixture's wires named OUT, a run of the drawing as it stands that
/// holds V(OUT), and the Probe tool armed: the screen point on the net.
fn probe_out_of_a_run(fixture: &mut Fixture) -> egui::Pos2 {
    use rspice_app_state::state::{AnalysisResult, AnalysisType, RetainedTrace, SimulationRun};
    let state = &mut fixture.app.state;
    state
        .model
        .schematic
        .add_net_label(Point::new(150, 100), "OUT".to_owned());
    state.sync_active_schematic_to_workspace();
    let mut run = SimulationRun::new(1);
    run.add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
            RetainedTrace::new("V(OUT)", vec![0.0, 1.0], vec![0.0, 1.0], "#ffffff"),
        ]),
    );
    state.model.simulation.retained.runs.insert(0, run);
    state.model.simulation.place_shown_run(Some(0));
    state.model.simulation.view.active_analysis_idx = Some(0);
    let reference = state.model.workspace.content.active_view.clone();
    let topology = state.model.schematic.topology_version();
    state.model.simulation.source.cross_probe.install(
        reference,
        std::collections::HashMap::new(),
        topology,
        Vec::new(),
    );
    state.model.schematic.arm_tool(Tool::Probe);
    fixture.frame(vec![], true);
    fixture.origin + egui::vec2(170.0, 100.0)
}

/// What the last probe asked of the plot.
fn probe_plot(fixture: &Fixture) -> Option<rspice_app_design::schematic::view::ProbePlot> {
    fixture
        .app
        .state
        .workbench
        .outbox
        .peek::<rspice_app_design::schematic::view::PlotProbedTrace>()
        .map(|probed| probed.plot)
}

/// With the Probe tool a click on a net adds its signal to the plot, Shift
/// held or not, as KiCad's and PSpice's probes add each signal clicked; a
/// double-click shows it alone, and Command gives it a strip of its own.
#[test]
fn a_probe_click_adds_and_a_double_click_shows_alone() {
    use rspice_app_design::schematic::view::ProbePlot;
    let mut fixture = Fixture::new(true);
    let at = probe_out_of_a_run(&mut fixture);
    let button = |pressed, modifiers| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers,
    };
    let click = |fixture: &mut Fixture, modifiers| {
        fixture.frame(
            vec![egui::Event::PointerMoved(at), button(true, modifiers)],
            true,
        );
        fixture.frame(vec![button(false, modifiers)], true);
    };
    // Far enough apart in time that two clicks are not a double-click.
    let pause = |fixture: &mut Fixture| {
        for _ in 0..30 {
            fixture.frame(vec![], true);
        }
    };

    click(&mut fixture, egui::Modifiers::NONE);
    assert_eq!(probe_plot(&fixture), Some(ProbePlot::Show), "a click adds");
    pause(&mut fixture);
    click(&mut fixture, egui::Modifiers::SHIFT);
    assert_eq!(probe_plot(&fixture), Some(ProbePlot::Show), "so does Shift");
    pause(&mut fixture);
    click(&mut fixture, egui::Modifiers::COMMAND);
    assert_eq!(probe_plot(&fixture), Some(ProbePlot::NewStrip));
    pause(&mut fixture);
    click(&mut fixture, egui::Modifiers::NONE);
    click(&mut fixture, egui::Modifiers::NONE);
    assert_eq!(
        probe_plot(&fixture),
        Some(ProbePlot::Replace),
        "a double-click shows it alone"
    );
}

/// A Probe-tool press held well past the click time and let go where it was
/// made is a click: it probes the net under it, where it once read as a drag
/// from the net to itself and probed nothing.
#[test]
fn a_held_probe_press_let_go_in_place_probes_its_net() {
    use rspice_app_design::schematic::view::ProbePlot;
    let mut fixture = Fixture::new(true);
    let at = probe_out_of_a_run(&mut fixture);
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    fixture.frame(vec![egui::Event::PointerMoved(at), button(true)], true);
    // Held for 1.2 s, past egui's longest click.
    for _ in 0..60 {
        fixture.frame(vec![], true);
    }
    fixture.frame(vec![button(false)], true);

    assert_eq!(
        probe_plot(&fixture),
        Some(ProbePlot::Show),
        "the held press adds V(OUT) to the plot: {:?}",
        fixture.app.state.prompt_text()
    );
}

/// Press on the canvas at `press`, drag through `steps` (offsets from the
/// press, one frame each) and release at the last.
fn drag_from(fixture: &mut Fixture, press: egui::Pos2, steps: &[egui::Vec2]) {
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    fixture.frame(
        vec![egui::Event::PointerMoved(press), button(press, true)],
        true,
    );
    let mut at = press;
    for step in steps {
        at = press + *step;
        fixture.frame(vec![egui::Event::PointerMoved(at)], true);
    }
    fixture.frame(vec![button(at, false)], true);
}

/// A square route of three wires, as the wire tool stores one: a segment
/// from (100, 100) to (200, 100) with a leg down from each end.
fn square_route(fixture: &mut Fixture) -> Vec<Wire> {
    let schematic = &mut fixture.app.state.model.schematic;
    schematic.document_mut_for_test().wires = vec![
        Wire::new(1, vec![Point::new(100, 200), Point::new(100, 100)]),
        Wire::new(2, vec![Point::new(100, 100), Point::new(200, 100)]),
        Wire::new(3, vec![Point::new(200, 100), Point::new(200, 200)]),
    ];
    schematic.recalculate_runtime_state();
    schematic.clear_undo_history();
    fixture.app.state.sync_active_schematic_to_workspace();
    fixture.app.state.model.schematic.document().wires.clone()
}

/// A drag on a wire's body slides that segment sideways: the legs at its
/// ends follow it and stay square, the wire alone is selected, and the
/// whole drag is one undo step. The sideways part of the pointer's travel
/// is dropped, so the segment keeps its length and stays square.
#[test]
fn a_dragged_wire_segment_moves_and_its_neighbours_stay_square() {
    let mut fixture = Fixture::new(true);
    let drawn = square_route(&mut fixture);
    let press = fixture.origin + egui::vec2(150.0, 100.0);
    drag_from(
        &mut fixture,
        press,
        &[egui::vec2(0.0, 10.0), egui::vec2(10.0, 40.0)],
    );

    let schematic = &fixture.app.state.model.schematic;
    assert!(!schematic.has_pending_operation());
    let wires = &schematic.document().wires;
    let y = wires[1].points[0].y;
    assert!(y > 100, "the segment did not move down: {wires:?}");
    assert_eq!(
        wires
            .iter()
            .map(|wire| (wire.id, wire.points.clone()))
            .collect::<Vec<_>>(),
        vec![
            (1, vec![Point::new(100, 200), Point::new(100, y)]),
            (2, vec![Point::new(100, y), Point::new(200, y)]),
            (3, vec![Point::new(200, y), Point::new(200, 200)]),
        ],
    );
    assert_eq!(schematic.session.editor.selection.wires, [2].into());
    assert!(fixture.app.state.model.schematic.undo());
    assert_eq!(fixture.app.state.model.schematic.document().wires, drawn);
    assert!(!fixture.app.state.model.schematic.can_undo());
}

/// A mouse drag must reach the same checked stretch for both kinds of conductor.
/// In particular a bus must never translate both ends off their pins.
#[test]
fn pin_to_pin_wire_and_bus_body_drags_bend_then_undo_in_one_step() {
    use rspice_app_state::state::{Bus, BusDeclaration};
    for vector in [false, true] {
        let mut fixture = Fixture::new(false);
        let schematic = &mut fixture.app.state.model.schematic;
        schematic.add_component(ComponentType::Resistor, Point::new(300, 100));
        let doc = schematic.document_mut_for_test();
        let start = doc.components[0].terminal_positions()[1].1;
        let end = doc.components[1].terminal_positions()[0].1;
        if vector {
            doc.buses.push(
                Bus::segment(
                    9,
                    start,
                    end,
                    Some(BusDeclaration::parse("RX[7:0]").unwrap()),
                )
                .unwrap(),
            );
        } else {
            doc.wires.push(Wire::segment(9, start, end));
        }
        schematic.recalculate_runtime_state();
        schematic.clear_undo_history();
        fixture.app.state.sync_active_schematic_to_workspace();
        fixture.frame(vec![], true);
        let press = fixture.origin + egui::vec2(180.0, start.y as f32);
        drag_from(
            &mut fixture,
            press,
            &[egui::vec2(0.0, 10.0), egui::vec2(10.0, 40.0)],
        );
        let schematic = &mut fixture.app.state.model.schematic;
        let route = |state: &SchematicState| {
            if vector {
                state.document().buses[0].points.clone()
            } else {
                state.document().wires[0].points.clone()
            }
        };
        let points = route(schematic);
        assert_eq!(points.len(), 6, "vector {vector}, route {points:?}");
        assert_eq!((points[0], points[5]), (start, end));
        assert_eq!(points[2].y, points[3].y);
        assert!(points[2].y > start.y);
        assert!(schematic.undo());
        assert_eq!(route(schematic), [start, end]);
        assert!(!schematic.can_undo());
    }
}

/// A selected group grabbed by one of its wires, on its body or at a corner,
/// moves as one and stays selected; the drag does not start a selection box
/// that replaces it, nor pull the corner out of the group.
#[test]
fn a_selection_grabbed_by_one_of_its_wires_moves_as_one_and_stays_selected() {
    for x in [150.0, 100.0] {
        a_selection_grabbed_at(x);
    }
}

fn a_selection_grabbed_at(x: f32) {
    let mut fixture = Fixture::new(true);
    let drawn = fixture.app.state.model.schematic.document().wires.clone();
    let selection = &mut fixture.app.state.model.schematic.session.editor.selection;
    selection.select_wire(1);
    selection.select_wire(2);
    let press = fixture.origin + egui::vec2(x, 100.0);
    drag_from(
        &mut fixture,
        press,
        &[egui::vec2(0.0, 10.0), egui::vec2(0.0, 40.0)],
    );

    let schematic = &fixture.app.state.model.schematic;
    assert_eq!(
        schematic.session.editor.selection.wires,
        [1, 2].into(),
        "the group stayed selected"
    );
    let moved = |wire: &Wire| {
        let mut points = wire.points.clone();
        points.sort_by_key(|point| (point.x, point.y));
        points
    };
    let wires = &schematic.document().wires;
    let dy = wires
        .iter()
        .flat_map(|wire| wire.points.iter())
        .map(|point| point.y)
        .min()
        .expect("wires")
        - 100;
    assert!(dy > 0, "the group did not move: {wires:?}");
    for wire in &drawn {
        let mut expected = wire.clone();
        for point in &mut expected.points {
            point.y += dy;
        }
        assert!(
            wires.iter().any(|now| moved(now) == moved(&expected)),
            "wire {} did not move with the group: {wires:?}",
            wire.id
        );
    }
}

/// A drag carries what is selected under the press, though another object
/// lies on top of it. With Shift held it adds what it starts on to the
/// selection and carries all of it; without, that alone is taken.
#[test]
fn a_drag_keeps_the_selection_it_starts_on_or_adds_to() {
    let resistors = |fixture: &mut Fixture, at: [Point; 2]| {
        let schematic = &mut fixture.app.state.model.schematic;
        schematic.document_mut_for_test().components.clear();
        let ids = at.map(|at| schematic.add_component(ComponentType::Resistor, at));
        schematic.clear_undo_history();
        ids
    };
    let moved = |fixture: &Fixture, id: u64, from: Point| {
        let parts = &fixture.app.state.model.schematic.document().components;
        parts
            .iter()
            .find(|part| part.id == id)
            .expect("the part")
            .pos
            != from
    };
    let steps = [egui::vec2(10.0, 0.0), egui::vec2(60.0, 40.0)];
    let near = Point::new(100, 100);

    for lower in [0, 1] {
        let mut fixture = Fixture::new(false);
        let ids = resistors(&mut fixture, [near, near]);
        let selection = &mut fixture.app.state.model.schematic.session.editor.selection;
        selection.select_only_component(ids[lower]);
        let press = fixture.origin + egui::vec2(100.0, 100.0);
        drag_from(&mut fixture, press, &steps);
        assert!(moved(&fixture, ids[lower], near), "the selected one goes");
        assert!(!moved(&fixture, ids[1 - lower], near), "the other stays");
    }

    let far = Point::new(300, 100);
    for shift in [true, false] {
        let mut fixture = Fixture::new(false);
        let ids = resistors(&mut fixture, [near, far]);
        let selection = &mut fixture.app.state.model.schematic.session.editor.selection;
        selection.select_only_component(ids[1]);
        fixture.modifiers.shift = shift;
        let press = fixture.origin + egui::vec2(100.0, 100.0);
        drag_from(&mut fixture, press, &steps);
        assert!(moved(&fixture, ids[0], near));
        assert_eq!(moved(&fixture, ids[1], far), shift);
        let selection = &fixture.app.state.model.schematic.session.editor.selection;
        assert_eq!(selection.has_component(ids[1]), shift);
    }
}

/// Esc lets a floating paste go and the drawing never changed.
#[test]
fn escape_lets_a_floating_paste_go() {
    let mut fixture = Fixture::new(false);
    let before = rspice_app_state::state::SchematicSnapshot::capture(
        fixture.app.state.model.schematic.document(),
    );
    float_a_pasted_resistor(&mut fixture, 300.0);
    assert!(fixture.app.state.design.floating_paste.is_some());

    fixture.frame(vec![key(egui::Key::Escape)], true);

    assert!(fixture.app.state.design.floating_paste.is_none());
    assert!(before.is_equal_document(fixture.app.state.model.schematic.document()));
    assert!(!fixture.app.state.model.schematic.can_undo());
    fixture.frame(vec![fixture.button(400.0, true)], true);
    fixture.frame(vec![fixture.button(400.0, false)], true);
    assert_eq!(
        fixture
            .app
            .state
            .model
            .schematic
            .document()
            .components
            .len(),
        1
    );
}

/// Esc drops the tool and the canvas keeps the keyboard, so the next bare
/// key arms its tool. egui lets go of a focused widget on Escape unless the
/// widget claims the key, and the canvas's single keys act only while it
/// holds focus: after Esc, W did nothing until the canvas was clicked again.
#[test]
fn after_escape_the_canvas_still_takes_its_keys() {
    let mut fixture = Fixture::new(false);
    let empty = fixture.origin + egui::vec2(400.0, 100.0);
    fixture.frame(vec![egui::Event::PointerMoved(empty)], true);
    fixture.frame(vec![fixture.button(400.0, true)], true);
    fixture.frame(vec![fixture.button(400.0, false)], true);
    let tool = |fixture: &Fixture| fixture.app.state.model.schematic.session.editor.tool;
    let tap = |fixture: &mut Fixture, pressed: egui::Key| {
        fixture.frame(vec![key(pressed)], true);
        fixture.frame(
            vec![egui::Event::Key {
                key: pressed,
                physical_key: Some(pressed),
                pressed: false,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            true,
        );
    };

    tap(&mut fixture, egui::Key::W);
    assert_eq!(tool(&fixture), Tool::Wire);
    tap(&mut fixture, egui::Key::Escape);
    assert_eq!(tool(&fixture), Tool::Select, "Esc drops the tool");
    tap(&mut fixture, egui::Key::W);
    assert_eq!(tool(&fixture), Tool::Wire, "W after Esc arms the wire tool");
}

pub(crate) struct Fixture {
    pub(crate) ctx: Context,
    pub(crate) app: RSpiceApp,
    pub(crate) origin: egui::Pos2,
    /// The keys held while the frames are drawn.
    pub(crate) modifiers: egui::Modifiers,
    time: f64,
}

impl Fixture {
    pub(crate) fn new(wires: bool) -> Self {
        let ctx = Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        let mut app = RSpiceApp::test_instance();
        app.state.open_project_session();
        app.state.workbench.activate(Workspace::Design);
        app.state.model.schematic = SchematicState::default();
        app.state.model.schematic.session.editor.needs_fit = false;
        app.state
            .model
            .schematic
            .session
            .editor
            .needs_drawing_sheet_fit = false;
        if wires {
            app.state.model.schematic.document_mut_for_test().wires = vec![
                Wire::new(1, vec![Point::new(100, 100), Point::new(200, 100)]),
                Wire::new(2, vec![Point::new(100, 100), Point::new(100, 200)]),
            ];
            app.state.model.schematic.recalculate_runtime_state();
        } else {
            app.state
                .model
                .schematic
                .add_component(ComponentType::Resistor, Point::new(100, 100));
        }
        app.state.model.schematic.clear_undo_history();
        app.state.model.schematic.session.is_dirty = false;
        app.state.sync_active_schematic_to_workspace();
        let mut fixture = Self {
            ctx,
            app,
            origin: egui::Pos2::ZERO,
            modifiers: egui::Modifiers::NONE,
            time: 0.0,
        };
        fixture.frame(vec![], true);
        fixture
    }

    pub(crate) fn frame(&mut self, events: Vec<egui::Event>, focused: bool) {
        let _ = self.frame_output(events, focused);
    }

    /// [`Self::frame`], keeping what the frame painted.
    pub(crate) fn frame_output(
        &mut self,
        mut events: Vec<egui::Event>,
        focused: bool,
    ) -> egui::FullOutput {
        self.time += 0.02;
        events.insert(0, egui::Event::ModifiersChanged(self.modifiers));
        let Self {
            ctx,
            app,
            origin,
            modifiers: _,
            time,
        } = self;
        ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 400.0),
                )),
                events,
                focused,
                time: Some(*time),
                ..Default::default()
            },
            |ui| {
                app.state.reconcile_schematic_drag(ui.ctx(), false);
                app.handle_shortcuts(ui.ctx());
                *origin = ui.available_rect_before_wrap().min;
                if app.state.model.workspace.content.active_view_type()
                    == Some(rspice_app_state::state::ViewType::Symbol)
                {
                    rspice_app_design::schematic::symbol_editor::show(
                        ui,
                        &mut app.state.canvas_frame(),
                        None,
                    );
                } else {
                    rspice_app_design::schematic::view::render_schematic_view(
                        ui,
                        &mut app.state.canvas_frame(),
                        None,
                    );
                }
                app.state.reconcile_schematic_drag(ui.ctx(), true);
                app.state.workbench.open_field.end_frame(ui.ctx());
            },
        )
    }

    pub(crate) fn button(&self, x: f32, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos: self.origin + egui::vec2(x, 100.0),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    pub(crate) fn drag(&mut self, expected: DragType) {
        self.frame(
            vec![
                egui::Event::PointerMoved(self.origin + egui::vec2(100.0, 100.0)),
                self.button(100.0, true),
            ],
            true,
        );
        self.frame(
            vec![egui::Event::PointerMoved(
                self.origin + egui::vec2(110.0, 100.0),
            )],
            true,
        );
        self.frame(
            vec![egui::Event::PointerMoved(
                self.origin + egui::vec2(170.0, 100.0),
            )],
            true,
        );
        assert_eq!(self.app.state.design.interaction.drag.drag_type, expected);
        assert!(self.app.state.schematic_drag_in_progress());
    }

    pub(crate) fn second_document(&mut self) -> rspice_app_state::state::CellViewRef {
        use rspice_app_state::state::{Cell, CellViewRef, OpenCellView, View, ViewType};
        let original = self
            .app
            .state
            .model
            .workspace
            .content
            .active_schematic_reference();
        let reference = CellViewRef::new(&original.library, "second", "schematic");
        let mut cell = Cell::new(&reference.cell);
        cell.add_view(View::new(&reference.view, ViewType::Schematic));
        self.app
            .state
            .model
            .library_manager
            .get_library_mut(&reference.library)
            .unwrap()
            .add_cell(cell);
        self.app
            .state
            .model
            .workspace
            .content
            .open_views
            .push(OpenCellView::new(reference.clone(), ViewType::Schematic));
        self.app
            .state
            .model
            .workspace
            .insert_schematic_editor(reference.key(), SchematicState::default());
        reference
    }
    pub(crate) fn enter_reused_master(&mut self) -> rspice_app_state::state::CellViewRef {
        use rspice_app_state::state::LibraryCellInstance;
        let master = self.second_document();
        let child = self.app.state.model.schematic.clone();
        self.app.state.model.schematic = SchematicState::default();
        for x in [0, 200] {
            self.app.state.model.schematic.add_library_cell_component(
                Point::new(x, 0),
                LibraryCellInstance::new(&master.library, &master.cell, &master.view),
            );
        }
        self.app.state.sync_active_schematic_to_workspace();
        self.app
            .state
            .model
            .workspace
            .insert_schematic_editor(master.key(), child);
        self.app
            .state
            .navigation()
            .descend_into_instance(Some("X1".into()), master.clone());
        master
    }
}

fn key(key: egui::Key) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }
}

/// With nothing selected, M, Ctrl+R and Delete act on the part under the
/// pointer, as KiCad's keys do, and take it as a click would; over empty
/// sheet they still do nothing. They were disabled with "select an editable
/// object" until the part had been clicked first.
#[test]
fn with_nothing_selected_the_keys_act_on_the_part_under_the_pointer() {
    let mut fixture = Fixture::new(false);
    fixture.ctx.set_os(egui::os::OperatingSystem::Nix);
    let part = fixture.app.state.model.schematic.document().components[0].clone();
    let selection = |fixture: &Fixture| {
        fixture
            .app
            .state
            .model
            .schematic
            .session
            .editor
            .selection
            .clone()
    };
    let rest = |fixture: &mut Fixture, x: f32, y: f32| {
        let at = fixture.origin + egui::vec2(x, y);
        fixture.frame(vec![egui::Event::PointerMoved(at)], true);
        fixture.frame(vec![], true);
    };
    let press = |fixture: &mut Fixture, key: egui::Key, modifiers: egui::Modifiers| {
        for pressed in [true, false] {
            fixture.frame(
                vec![egui::Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed,
                    repeat: false,
                    modifiers,
                }],
                true,
            );
        }
    };
    let ctrl = egui::Modifiers {
        command: true,
        ctrl: true,
        ..egui::Modifiers::NONE
    };

    // A click on empty sheet gives the canvas the keyboard; over empty
    // sheet, M has nothing to act on.
    rest(&mut fixture, 400.0, 100.0);
    fixture.frame(vec![fixture.button(400.0, true)], true);
    fixture.frame(vec![fixture.button(400.0, false)], true);
    press(&mut fixture, egui::Key::M, egui::Modifiers::NONE);
    assert!(!fixture.app.state.design.move_selection.armed);

    // M over the part: Move carries it.
    rest(&mut fixture, 100.0, 100.0);
    assert!(selection(&fixture).is_empty());
    press(&mut fixture, egui::Key::M, egui::Modifiers::NONE);
    assert!(fixture.app.state.design.move_selection.armed);
    assert_eq!(
        fixture.app.state.model.schematic.session.editor.tool,
        Tool::MoveSelection
    );
    assert_eq!(selection(&fixture).single_component(), Some(part.id));
    press(&mut fixture, egui::Key::Escape, egui::Modifiers::NONE);
    fixture
        .app
        .state
        .model
        .schematic
        .session
        .editor
        .selection
        .clear();

    // Ctrl+R over the part turns it.
    rest(&mut fixture, 100.0, 100.0);
    press(&mut fixture, egui::Key::R, ctrl);
    assert_eq!(
        fixture.app.state.model.schematic.document().components[0].rotation,
        part.rotation.rotate_cw()
    );
    fixture
        .app
        .state
        .model
        .schematic
        .session
        .editor
        .selection
        .clear();

    // Delete over the part takes it away.
    rest(&mut fixture, 100.0, 100.0);
    press(&mut fixture, egui::Key::Delete, egui::Modifiers::NONE);
    assert!(
        fixture
            .app
            .state
            .model
            .schematic
            .document()
            .components
            .is_empty()
    );
}

/// A Mac's delete key is Backspace: it deletes what is selected, but while a
/// wire is being drawn it takes back the wire's last point.
#[test]
fn on_a_mac_backspace_deletes_and_first_takes_back_a_point_of_the_wire() {
    let mut fixture = Fixture::new(false);
    fixture.ctx.set_os(egui::os::OperatingSystem::Mac);
    let click = |fixture: &mut Fixture, x: f32| {
        let at = fixture.origin + egui::vec2(x, 100.0);
        fixture.frame(vec![egui::Event::PointerMoved(at)], true);
        fixture.frame(vec![fixture.button(x, true)], true);
        fixture.frame(vec![fixture.button(x, false)], true);
    };
    click(&mut fixture, 100.0);
    let selected = |fixture: &Fixture| {
        let editor = &fixture.app.state.model.schematic.session.editor;
        editor.selection.single_component()
    };
    let parts = |fixture: &Fixture| {
        fixture
            .app
            .state
            .model
            .schematic
            .document()
            .components
            .len()
    };
    assert!(selected(&fixture).is_some());

    fixture.app.state.model.schematic.arm_tool(Tool::Wire);
    fixture
        .app
        .state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(1);
    let points = |fixture: &Fixture| {
        let drawing = &fixture
            .app
            .state
            .model
            .schematic
            .session
            .editor
            .wire_drawing;
        drawing.active.then_some(drawing.points.len())
    };
    click(&mut fixture, 300.0);
    click(&mut fixture, 400.0);
    let drawn = points(&fixture).expect("a wire is being drawn");
    assert!(drawn > 1);
    fixture.frame(vec![key(egui::Key::Backspace)], true);
    assert!(points(&fixture).is_none_or(|left| left < drawn));
    assert_eq!(parts(&fixture), 1);

    fixture.app.state.model.schematic.cancel_tool();
    click(&mut fixture, 100.0);
    assert!(selected(&fixture).is_some());
    fixture.frame(vec![key(egui::Key::Backspace)], true);
    assert_eq!(parts(&fixture), 0);
}
