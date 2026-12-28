//! The bulk-edit dialog drawn and committed through a whole application.

use crate::workbench::app::RSpiceApp;
use egui::Context;
use rspice_app_design::workbench::app::dialogs::selection::bulk_edit::tests::component;
use rspice_app_design::workbench::app::dialogs::selection::bulk_edit::*;
use rspice_ui_kit::raster::HeadlessContext as _;

/// Draw the dialog as its dialog step does.
fn render(app: &mut RSpiceApp, ctx: &Context) {
    let state = &mut app.state;
    render_selection_bulk_edit_dialog(
        &mut state.design.selection_bulk_edit,
        &mut state.design.schematic_bulk_edit_filters,
        &mut state.model,
        &mut state.workbench,
        &state.design.property_registry,
        ctx,
    );
}

#[test]
fn accessibility_tree_exposes_the_bulk_edit_actions_and_the_ticked_part() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = RSpiceApp::test_instance();
    app.state.model.schematic.document_mut_for_test().components = vec![component(1, "X1")];
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(1);
    open_selection_bulk_edit_dialog(
        &mut app.state.design.selection_bulk_edit,
        &app.state.design.schematic_bulk_edit_filters,
        &app.state.model,
    );

    // The dialog sizes itself on its first pass; the list is in the tree
    // from the next.
    let mut nodes = Vec::new();
    for _ in 0..3 {
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 900.0),
                )),
                ..egui::RawInput::default()
            },
            |ctx| render(&mut app, ctx),
        );
        nodes = output
            .platform_output
            .accesskit_update
            .expect("bulk-edit access tree")
            .nodes;
    }
    assert!(nodes.iter().any(|(_, node)| {
        node.role() == egui::accesskit::Role::Dialog && node.label() == Some(TITLE)
    }));
    let mut buttons = nodes
        .iter()
        .filter(|(_, node)| node.role() == egui::accesskit::Role::Button)
        .filter_map(|(_, node)| node.label())
        .filter(|label| [PRIMARY, "Cancel", "Save filter\u{2026}"].contains(label))
        .collect::<Vec<_>>();
    buttons.sort_unstable();
    assert_eq!(
        buttons,
        vec![PRIMARY, "Cancel"],
        "Apply and Cancel, no filter to save"
    );
    // The part selected on the canvas opens ticked: its tick is named by
    // the part's own cell.
    let checks = nodes
        .iter()
        .filter(|(_, node)| node.role() == egui::accesskit::Role::CheckBox)
        .map(|(_, node)| (node.label().map(str::to_owned), node.toggled()))
        .collect::<Vec<_>>();
    assert!(
        checks.contains(&(Some("X1".to_owned()), Some(egui::accesskit::Toggled::True))),
        "{checks:?}"
    );
}
