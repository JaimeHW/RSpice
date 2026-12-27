//! What one sheet edit lands, as one undo entry, and what it refuses.

use super::apply_drawing_sheet_edit;
use crate::workbench::app::RSpiceApp;
use rspice_app_sheets::workbench::app::drawing_sheet_edit::transaction::*;
use rspice_app_state::state::{
    AuthoredDrawingSheetSize, DrawingSheetInheritance, DrawingSheetStandard,
    DrawingSheetTitleFieldId, DrawingSheetTransactionKind, DrawingSheetZoneMode,
    SchematicPageOrientation, SchematicSheetFormat, SheetDefinition, SheetId,
};
use rspice_app_state::state::{Cell, CellViewRef, View, ViewType};

fn governed_app_with_sheets(count: usize) -> (RSpiceApp, String, Vec<SheetId>) {
    let mut app = RSpiceApp::test_instance();
    let key = app.state.model.workspace.content.active_key();
    let designs = &mut app.state.model.workspace.content.design_management;
    let first = designs
        .bootstrap_for_cell_view(&key, "Sheet 1", [])
        .unwrap();
    let mut ids = vec![first];
    for index in 1..count {
        let catalog = designs.sheet_catalog_mut(&key).unwrap();
        let id = catalog
            .create_sheet(
                SheetDefinition {
                    name: format!("Sheet {}", index + 1),
                },
                ids.last().copied(),
            )
            .unwrap();
        ids.push(id);
    }
    designs
        .sheet_catalog_mut(&key)
        .unwrap()
        .set_active(first)
        .unwrap();
    (app, key, ids)
}

fn saved_format(app: &RSpiceApp, key: &str, id: SheetId) -> SchematicSheetFormat {
    app.state
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog(key)
        .unwrap()
        .find(id)
        .unwrap()
        .page_format()
        .clone()
}

/// Write `format` to sheet `id` of the catalog `key` names.
fn put_format(app: &mut RSpiceApp, key: &str, id: SheetId, format: SchematicSheetFormat) {
    let catalog = app
        .state
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog_mut(key)
        .unwrap();
    let revision = catalog.find(id).unwrap().revision();
    catalog
        .update_sheet_page_format(id, revision, format)
        .unwrap();
}

fn titled(format: SchematicSheetFormat, title: &str) -> SchematicSheetFormat {
    format
        .try_update(|draft| {
            draft
                .title_block
                .fields
                .get_mut(&DrawingSheetTitleFieldId::SheetTitle)
                .unwrap()
                .value = title.to_owned();
        })
        .unwrap()
}

#[test]
fn a_sheet_is_edited_only_on_a_writable_schematic() {
    let mut app = RSpiceApp::test_instance();
    assert!(drawing_sheet_editable(
        &app.state.workbench,
        &app.state.model
    ));

    app.state.model.safe_mode.activate(
        rspice_app_state::state::write_policy::LocalSafeModeOptions {
            open_project_read_only: true,
            ..Default::default()
        },
        String::new(),
    );

    assert!(app.state.model.schematic_edit_read_only());
    assert!(!drawing_sheet_editable(
        &app.state.workbench,
        &app.state.model
    ));
    assert_eq!(
        app.command_availability(
            rspice_app_workbench::workbench::framework::command_registry::ids::SHEET_PROPERTIES
        ),
        rspice_app_workbench::workbench::framework::command_registry::CommandAvailability::Disabled(
            "the active schematic is read-only"
        )
    );
    assert!(
        apply_drawing_sheet_edit(
            &mut app.state,
            DrawingSheetEdit::Orientation(SchematicPageOrientation::Portrait),
        )
        .is_err()
    );
    assert!(!app.state.model.can_undo_project_design());
}

/// An edit to a governed sheet is one presentation transaction: the sheet
/// takes it whole, nothing about the circuit moves, and one undo removes it.
#[test]
fn an_edit_is_one_exact_undoable_presentation_transaction() {
    let (mut app, key, ids) = governed_app_with_sheets(1);
    let topology = app.state.model.schematic.topology_version();
    let drc_version = app.state.model.design_checks.drc_checked_version;
    let retained_runs = app.state.model.simulation.retained.runs.len();
    let before = saved_format(&app, &key, ids[0]);

    apply_drawing_sheet_edit(&mut app.state, DrawingSheetEdit::Zones(false)).unwrap();

    let after = saved_format(&app, &key, ids[0]);
    assert_eq!(after.zones.mode, DrawingSheetZoneMode::None);
    assert_eq!(after.inheritance, DrawingSheetInheritance::Explicit);
    assert_eq!(after.authored_size, before.authored_size);
    assert_eq!(after.border, before.border);
    assert!(app.state.model.can_undo_project_design());
    assert!(app.state.model.workspace.content.project_metadata_dirty);
    assert_eq!(app.state.model.schematic.topology_version(), topology);
    assert_eq!(
        app.state.model.design_checks.drc_checked_version,
        drc_version
    );
    assert_eq!(
        app.state.model.simulation.retained.runs.len(),
        retained_runs
    );
    let receipt = app
        .state
        .model
        .workspace
        .content
        .design_management
        .drawing_sheet_settings()
        .transaction_receipts
        .last()
        .unwrap()
        .clone();
    assert_eq!(receipt.kind, DrawingSheetTransactionKind::PageSetup);
    assert_eq!(receipt.applied_sheet_ids, vec![ids[0]]);
    assert!(app.state.undo_project_design().unwrap().is_some());
    assert!(!app.state.model.can_undo_project_design());
}

/// Each edit is its own undo step.
#[test]
fn each_edit_is_its_own_undo_step() {
    let (mut app, key, ids) = governed_app_with_sheets(1);
    let before = saved_format(&app, &key, ids[0]);

    apply_drawing_sheet_edit(
        &mut app.state,
        DrawingSheetEdit::Size(DrawingSheetStandard::AnsiB),
    )
    .unwrap();
    apply_drawing_sheet_edit(
        &mut app.state,
        DrawingSheetEdit::TitleField(DrawingSheetTitleFieldId::DrawnBy, "J. Whitfield".into()),
    )
    .unwrap();

    let after = saved_format(&app, &key, ids[0]);
    assert_eq!(
        after.authored_size,
        AuthoredDrawingSheetSize::Standard {
            standard: DrawingSheetStandard::AnsiB
        }
    );
    assert_eq!(
        after.title_block.fields[&DrawingSheetTitleFieldId::DrawnBy].value,
        "J. Whitfield"
    );
    assert!(app.state.undo_project_design().unwrap().is_some());
    assert!(app.state.undo_project_design().unwrap().is_some());
    assert_eq!(saved_format(&app, &key, ids[0]), before);
}

/// The draft's validation refuses an edit in its words, and the refusal
/// leaves nothing behind.
#[test]
fn a_refused_edit_leaves_nothing_behind() {
    let (mut app, _, _) = governed_app_with_sheets(1);
    let error = apply_drawing_sheet_edit(
        &mut app.state,
        DrawingSheetEdit::CustomSize {
            width_um: 10_000,
            height_um: 10_000,
        },
    )
    .unwrap_err();
    assert!(error.contains("between 50.8 mm and 2540 mm"), "{error}");
    assert!(!app.state.model.can_undo_project_design());
}

/// A sheet's own title is edited without taking it off the project default
/// it follows; only a physical edit gives it a format of its own.
#[test]
fn an_inherited_sheets_title_edit_keeps_it_on_the_project_default() {
    let (mut app, key, ids) = governed_app_with_sheets(1);
    let inherited = app
        .state
        .model
        .workspace
        .content
        .design_management
        .drawing_sheet_settings()
        .default_format
        .clone();
    put_format(&mut app, &key, ids[0], titled(inherited, "Original title"));

    apply_drawing_sheet_edit(
        &mut app.state,
        DrawingSheetEdit::TitleField(
            DrawingSheetTitleFieldId::SheetTitle,
            "Released amplifier".to_owned(),
        ),
    )
    .unwrap();

    let saved = saved_format(&app, &key, ids[0]);
    assert_eq!(saved.inheritance, DrawingSheetInheritance::ProjectDefault);
    assert_eq!(
        saved.title_block.fields[&DrawingSheetTitleFieldId::SheetTitle].value,
        "Released amplifier"
    );

    apply_drawing_sheet_edit(
        &mut app.state,
        DrawingSheetEdit::Orientation(SchematicPageOrientation::Portrait),
    )
    .unwrap();
    assert_eq!(
        saved_format(&app, &key, ids[0]).inheritance,
        DrawingSheetInheritance::Explicit
    );
}

/// The first edit to a schematic's sheet gives it its governed sheet, with
/// the edit on it, the project's values moved to the project, and a physical
/// edit taking it off the project default.
#[test]
fn the_first_edit_gives_the_schematic_its_governed_sheet() {
    let mut app = RSpiceApp::test_instance();
    let key = app.state.model.workspace.content.active_key();
    let mut settings = app
        .state
        .model
        .workspace
        .content
        .design_management
        .drawing_sheet_settings()
        .clone();
    settings.title_block_field_values.insert(
        DrawingSheetTitleFieldId::Organization,
        "Previous organization".to_owned(),
    );
    let revision = app
        .state
        .model
        .workspace
        .content
        .design_management
        .revision();
    app.state
        .model
        .workspace
        .content
        .design_management
        .update_drawing_sheet_settings(revision, settings)
        .unwrap();

    apply_drawing_sheet_edit(
        &mut app.state,
        DrawingSheetEdit::TitleField(
            DrawingSheetTitleFieldId::Organization,
            "Example Labs".to_owned(),
        ),
    )
    .unwrap();

    let designs = &app.state.model.workspace.content.design_management;
    let sheet = designs.sheet_catalog(&key).unwrap().active().unwrap();
    assert_eq!(
        sheet.page_format().title_block.fields[&DrawingSheetTitleFieldId::Organization].value,
        ""
    );
    assert_eq!(
        designs.drawing_sheet_settings().title_block_field_values
            [&DrawingSheetTitleFieldId::Organization],
        "Example Labs"
    );
    assert!(app.state.model.can_undo_project_design());

    let mut app = RSpiceApp::test_instance();
    apply_drawing_sheet_edit(
        &mut app.state,
        DrawingSheetEdit::Orientation(SchematicPageOrientation::Portrait),
    )
    .unwrap();
    let sheet = app
        .state
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog(&key)
        .and_then(|catalog| catalog.active())
        .expect("the first edit gives the schematic its governed sheet")
        .page_format()
        .clone();
    assert_eq!(sheet.inheritance, DrawingSheetInheritance::Explicit);
    assert_eq!(sheet.orientation, SchematicPageOrientation::Portrait);
    assert_eq!(
        app.state.model.active_drawing_sheet().format.orientation,
        SchematicPageOrientation::Portrait
    );
}

/// The first edit to the sheet of a drawing that has none of its own leaves
/// the values every sheet shares as the project holds them.
#[test]
fn the_first_edit_of_another_drawings_sheet_keeps_the_projects_title_values() {
    let mut app = RSpiceApp::test_instance();
    let owner = DrawingSheetTitleFieldId::Organization;
    apply_drawing_sheet_edit(
        &mut app.state,
        DrawingSheetEdit::TitleField(owner, "Acme".to_owned()),
    )
    .unwrap();
    let shared = |app: &RSpiceApp| {
        app.state
            .model
            .workspace
            .content
            .design_management
            .drawing_sheet_settings()
            .title_block_field_values
            .clone()
    };
    let before = shared(&app);
    assert_eq!(before[&owner], "Acme");

    let second = CellViewRef::new("user", "second", "schematic");
    let mut cell = Cell::new("second");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    app.state
        .model
        .library_manager
        .get_library_mut("user")
        .expect("user library")
        .add_cell(cell);
    app.state
        .model
        .workspace
        .open_view(second.clone(), ViewType::Schematic);
    app.state.restore_active_schematic_from_workspace();
    assert_eq!(
        app.state.model.workspace.content.active_key(),
        second.key(),
        "the second drawing is in front"
    );
    apply_drawing_sheet_edit(
        &mut app.state,
        DrawingSheetEdit::Orientation(SchematicPageOrientation::Portrait),
    )
    .unwrap();
    assert_eq!(shared(&app), before);
    assert_eq!(
        app.state.model.active_drawing_sheet().format.orientation,
        SchematicPageOrientation::Portrait
    );
}

/// A one-off size takes the edges typed for it.
#[test]
fn a_one_off_size_takes_its_edges() {
    let (mut app, key, ids) = governed_app_with_sheets(1);
    apply_drawing_sheet_edit(
        &mut app.state,
        DrawingSheetEdit::CustomSize {
            width_um: 250_000,
            height_um: 400_000,
        },
    )
    .unwrap();

    let format = saved_format(&app, &key, ids[0]);
    assert_eq!(format.authored_size.label(), "Custom size");
    assert_eq!(format.oriented_dimensions_um(), (250_000, 400_000));
}

/// An edit that changes nothing leaves no history.
#[test]
fn an_edit_that_changes_nothing_leaves_no_history() {
    let (mut app, _, _) = governed_app_with_sheets(1);
    apply_drawing_sheet_edit(
        &mut app.state,
        DrawingSheetEdit::Orientation(SchematicPageOrientation::Landscape),
    )
    .unwrap();
    assert!(!app.state.model.can_undo_project_design());
}
