//! A command that acts on the selection, given straight after Undo or Redo,
//! acts on the parts the step kept selected: the parts that were selected
//! and still stand, and nothing else.

use crate::workbench::RSpiceApp;
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_state::state::{ComponentType, Point, Rotation};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;

/// Three resistors in a row on the Design workspace, with no history.
fn three_resistors() -> (RSpiceApp, [u64; 3]) {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Design);
    let schematic = &mut app.state.model.schematic;
    let parts =
        [0, 200, 400].map(|x| schematic.add_component(ComponentType::Resistor, Point::new(x, 0)));
    schematic.clear_undo_history();
    (app, parts)
}

fn select(app: &mut RSpiceApp, parts: &[u64]) {
    let selection = &mut app.state.model.schematic.session.editor.selection;
    selection.clear();
    for part in parts {
        selection.select_component(*part);
    }
}

/// The parts on the drawing, in drawing order.
fn standing(app: &RSpiceApp) -> Vec<u64> {
    app.state
        .model
        .schematic
        .document()
        .components
        .iter()
        .map(|part| part.id)
        .collect()
}

fn rotation(app: &RSpiceApp, part: u64) -> Rotation {
    app.state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == part)
        .map(|component| component.rotation)
        .expect("the part stands")
}

#[test]
fn delete_after_undo_deletes_the_parts_undo_kept_selected() {
    let (mut app, [r1, r2, r3]) = three_resistors();
    select(&mut app, &[r1, r2]);
    app.execute_command_key(DesignCommand::RotateSelection.key());
    app.execute_command_key(ids::UNDO);

    app.execute_command_key(ids::DELETE);

    assert_eq!(
        standing(&app),
        vec![r3],
        "Delete takes the two parts the Undo kept selected, and only those"
    );
}

#[test]
fn delete_after_undo_spares_what_the_undo_took_away_and_what_was_never_selected() {
    let (mut app, [r1, r2, r3]) = three_resistors();
    let mut placed = None;
    app.state.model.schematic.with_undo("Place", |schematic| {
        placed = Some(schematic.add_component(ComponentType::Resistor, Point::new(600, 0)));
    });
    let placed = placed.expect("the part is placed");
    select(&mut app, &[r1, placed]);

    app.execute_command_key(ids::UNDO);
    assert_eq!(
        standing(&app),
        vec![r1, r2, r3],
        "the Undo takes the placed part away"
    );
    app.execute_command_key(ids::DELETE);

    assert_eq!(
        standing(&app),
        vec![r2, r3],
        "Delete takes the one selected part still standing"
    );
}

#[test]
fn rotate_after_undo_and_redo_turns_the_parts_kept_selected() {
    let (mut app, [r1, r2, r3]) = three_resistors();
    let upright = rotation(&app, r1);
    let turned = upright.rotate_cw();
    select(&mut app, &[r1, r2]);
    app.execute_command_key(DesignCommand::RotateSelection.key());

    app.execute_command_key(ids::UNDO);
    app.execute_command_key(DesignCommand::RotateSelection.key());
    assert_eq!(
        [r1, r2, r3].map(|part| rotation(&app, part)),
        [turned, turned, upright],
        "after Undo, Rotate turns the two parts it turned before"
    );

    app.execute_command_key(ids::UNDO);
    app.execute_command_key(ids::REDO);
    app.execute_command_key(DesignCommand::RotateSelection.key());
    assert_eq!(
        [r1, r2, r3].map(|part| rotation(&app, part)),
        [turned.rotate_cw(), turned.rotate_cw(), upright],
        "after Redo, Rotate turns the same two parts again"
    );
}

#[test]
fn properties_after_undo_opens_the_part_undo_kept_selected() {
    let (mut app, [_, r2, _]) = three_resistors();
    select(&mut app, &[r2]);
    app.execute_command_key(DesignCommand::RotateSelection.key());
    app.execute_command_key(ids::UNDO);

    app.execute_command_key(DesignCommand::ObjectProperties.key());

    let dialog = &app.state.design.tabbed_property_dialog;
    assert!(dialog.open, "Properties opens over the kept part");
    assert_eq!(
        dialog.component_id,
        Some(r2),
        "and edits the part the Undo kept selected"
    );
}
