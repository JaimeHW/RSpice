//! What the synchronization boundary owes the sheet catalog.
//!
//! Sheet membership is a durable design fact that lives outside the drawing,
//! so a schematic edit can destroy it without the drawing remembering
//! anything. This case pins that it comes back.

use crate::workbench::app::RSpiceApp;
use crate::workbench::app_state::AppState;
use rspice_app_state::state::{CellViewRef, ComponentType, Point, SheetDefinition, SheetId};
use rspice_app_workbench::workbench::framework::command_registry::ids;

/// A cell of two sheets, the first in view, with a part on the second.
struct TwoSheets {
    owner: CellViewRef,
    main: SheetId,
    auxiliary: SheetId,
    spare: u64,
}

fn two_sheets(state: &mut AppState) -> TwoSheets {
    state.open_project_session();
    let owner = state.model.workspace.content.active_schematic_reference();
    let key = owner.key();
    let schematic = &mut state.model.schematic;
    let kept = schematic.add_component(ComponentType::Diode, Point::new(0, 0));
    let spare = schematic.add_component(ComponentType::Diode, Point::new(400, 0));
    let sheets = &mut state.model.workspace.content.design_management;
    let main = sheets
        .bootstrap_for_cell_view(&key, "Main", [kept, spare])
        .expect("governed sheet catalog");
    let catalog = sheets
        .sheet_catalog_mut(&key)
        .expect("the catalog just bootstrapped");
    let auxiliary = catalog
        .create_sheet(
            SheetDefinition {
                name: "Auxiliary".to_owned(),
            },
            Some(main),
        )
        .expect("second sheet");
    catalog
        .assign_objects(catalog.revision(), auxiliary, [spare])
        .expect("the part joins the second sheet");
    state.sync_active_schematic_to_workspace();
    TwoSheets {
        owner,
        main,
        auxiliary,
        spare,
    }
}

fn sheet_of(state: &AppState, owner: &CellViewRef, object_id: u64) -> Option<SheetId> {
    state
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog(&owner.key())
        .expect("the cell view is governed")
        .sheet_for_object(object_id)
}

fn delete_component(state: &mut AppState, object_id: u64) {
    assert!(
        state
            .model
            .schematic
            .with_undo("delete selection", |schematic| {
                schematic
                    .document_mut_for_test()
                    .components
                    .retain(|component| component.id != object_id);
            })
    );
    state.sync_active_schematic_to_workspace();
}

/// Membership travels with the schematic step that restores an object. A part
/// undone back into existence returns to the sheet it was drawn on rather than
/// to whichever sheet the canvas happens to be showing.
#[test]
fn undoing_a_delete_returns_an_object_to_its_recorded_sheet() {
    let mut app = RSpiceApp::test_instance();
    let sheets = two_sheets(&mut app.state);
    assert_eq!(
        sheet_of(&app.state, &sheets.owner, sheets.spare),
        Some(sheets.auxiliary)
    );

    delete_component(&mut app.state, sheets.spare);
    assert_eq!(
        sheet_of(&app.state, &sheets.owner, sheets.spare),
        None,
        "a deleted object owns no sheet"
    );
    app.execute_command_key(ids::UNDO);

    assert_eq!(
        sheet_of(&app.state, &sheets.owner, sheets.spare),
        Some(sheets.auxiliary),
        "the restored part is back on the sheet it was drawn on"
    );
    assert_ne!(
        sheets.auxiliary, sheets.main,
        "and the active sheet was a different one"
    );
}
