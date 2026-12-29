//! Following an off-sheet connector to its partner on another sheet, from
//! the reference the canvas letters after its tab and from the inspector's
//! Partners row, drawn through the whole application.

use super::gestures_drawn::Fixture;
use crate::feature_tests::replay::Replay;
use crate::workbench::RSpiceApp;
use crate::workbench::app_state::AppState;
use egui::accesskit::Role;
use rspice_app_state::state::{
    CrossSheetPortDirection, NetLabel, Point, SheetDefinition, SheetId, Wire,
};
use rspice_app_state::workbench::workspace::Workspace;

/// Two sheets, each with a wire and an off-sheet connector BIAS on it:
/// connector 2 on Sheet 1, which is in front, and connector 3 on Sheet 2.
fn two_sheets_joined_by_bias(state: &mut AppState) -> (SheetId, SheetId) {
    let document = state.model.schematic.document_mut_for_test();
    document.wires = vec![
        Wire::new(1, vec![Point::new(100, 100), Point::new(200, 100)]),
        Wire::new(4, vec![Point::new(100, 200), Point::new(200, 200)]),
    ];
    document.net_labels = vec![
        NetLabel::off_sheet(
            2,
            Point::new(200, 100),
            "BIAS",
            CrossSheetPortDirection::Output,
        ),
        NetLabel::off_sheet(
            3,
            Point::new(100, 200),
            "BIAS",
            CrossSheetPortDirection::Input,
        ),
    ];
    state.model.schematic.recalculate_runtime_state();
    let key = state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    let designs = &mut state.model.workspace.content.design_management;
    let first = designs
        .bootstrap_for_cell_view(&key, "Sheet 1", [1, 2, 3, 4])
        .expect("first sheet");
    let catalog = designs.sheet_catalog_mut(&key).expect("sheet catalog");
    let second = catalog
        .create_sheet(
            SheetDefinition {
                name: "Sheet 2".to_owned(),
            },
            Some(first),
        )
        .expect("second sheet");
    catalog
        .assign_objects(catalog.revision(), second, [3, 4])
        .expect("the partner goes to Sheet 2");
    catalog.set_active(first).expect("Sheet 1 in front");
    state.sync_active_schematic_to_workspace();
    (first, second)
}

/// Where the reader stands after following: the sheet in front and the
/// connectors selected.
fn arrived(state: &AppState) -> (Option<SheetId>, Vec<u64>) {
    (
        state.model.active_sheet_id(),
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .net_labels
            .iter()
            .copied()
            .collect(),
    )
}

/// A click on the reference an off-sheet connector letters by its flag,
/// `p2 ...`, brings Sheet 2 forward with the partner alone selected, as a
/// click on an intersheet reference does in KiCad.
#[test]
fn a_click_on_an_off_sheet_reference_goes_to_the_partner() {
    let mut fixture = Fixture::new(true);
    let (_, second) = two_sheets_joined_by_bias(&mut fixture.app.state);
    fixture.frame(Vec::new(), true);

    let symbols = fixture.app.state.model.frame_symbol_context();
    let references = fixture.app.state.model.placed_partner_references(&symbols);
    let lettered = references.get(&2).expect("connector 2 names its partner");
    assert!(lettered.text.starts_with("p2"), "{lettered:?}");
    let editor = &fixture.app.state.model.schematic.session.editor;
    let viewport = rspice_schematic_editor::view::coordinates::viewport_from_camera(
        editor.pan,
        editor.zoom,
        egui::Rect::from_min_size(fixture.origin, egui::vec2(600.0, 400.0)),
        fixture.ctx.pixels_per_point(),
    );
    let label = fixture.app.state.model.schematic.document().net_labels[0].clone();
    let reference = rspice_schematic_editor::view::net_labels::partner_reference_rect(
        &fixture.ctx,
        &viewport,
        &label,
        lettered,
    )
    .expect("the reference is lettered");
    let at = reference.left_center() + egui::vec2(reference.width() * 0.3, 0.0);
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    fixture.frame(vec![egui::Event::PointerMoved(at), button(true)], true);
    fixture.frame(vec![button(false)], true);
    fixture.frame(Vec::new(), true);

    assert_eq!(
        arrived(&fixture.app.state),
        (Some(second), vec![3]),
        "Sheet 2 is in front with its BIAS connector selected"
    );
}

/// A page in the inspector's Partners row is a link to the connector of the
/// net standing on that page.
#[test]
fn a_page_in_the_partners_row_goes_to_the_partner() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Design);
    app.state.workbench.inspector_visible = true;
    let (_, second) = two_sheets_joined_by_bias(&mut app.state);
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_net_label(2);
    let mut replay = Replay::of(app);
    replay.frames(Vec::new());

    replay.click("p2", Role::Link);

    assert_eq!(
        arrived(&replay.app.state),
        (Some(second), vec![3]),
        "Sheet 2 is in front with its BIAS connector selected"
    );
}
