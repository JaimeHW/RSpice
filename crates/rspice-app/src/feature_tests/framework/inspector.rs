//! The inspector edits a binding, never a copy of one.
//!
//! The axis-range field's text and parser are pinned beside them, in
//! `documents/result_document/axis_range.rs`. Scroll memory is per subject and
//! bounded, so two schematic subjects cannot inherit each other's offset.

use crate::workbench::RSpiceApp;
use rspice_app_state::state::ComponentType;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::docks::inspector::*;
#[cfg(not(target_arch = "wasm32"))]
use rspice_ui_kit::raster::HeadlessContext as _;

/// The inspector dock's header names its panel to assistive technology:
/// Design's as its two pages' tabs with the inspector current, every other
/// workspace's as a heading.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn inspector_header_exposes_its_workspace_heading() {
    use egui::accesskit::Role;

    let header_nodes = |workspace: Workspace| {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut app = RSpiceApp::test_instance();
        app.state.workbench.activate(workspace);
        ctx.run_headless(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.set_width(312.0);
                header(ui, &mut app, crate::feature_tests::dock_header_height());
            });
        })
        .platform_output
        .accesskit_update
        .expect("AccessKit tree update")
        .nodes
    };

    let design = header_nodes(Workspace::Design);
    assert!(
        design.iter().any(|(_, node)| {
            node.role() == Role::Tab
                && node.label() == Some("Inspector")
                && node.is_selected() == Some(true)
        }),
        "Design's header shows the inspector's tab as the current page"
    );
    assert!(
        design
            .iter()
            .any(|(_, node)| node.role() == Role::Tab && node.label() == Some("Setup")),
        "beside the active test's setup"
    );

    let project = header_nodes(Workspace::Project);
    assert!(
        project.iter().any(|(_, node)| {
            node.role() == Role::Heading
                && node.label() == Some("Project")
                && node.level() == Some(2)
        }),
        "every other workspace names its panel in a heading"
    );
}

#[test]
fn schematic_subjects_do_not_share_inspector_scroll_state() {
    let mut app = RSpiceApp::test_instance();
    let sheet = inspector_scroll_identity(&app);
    let component_id = app.state.model.schematic.add_component(
        ComponentType::Resistor,
        rspice_app_state::state::Point::new(10, 10),
    );
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(component_id);
    let component = inspector_scroll_identity(&app);

    assert_ne!(sheet, component);
    app.state.model.schematic.session.editor.selection.clear();
    assert_eq!(sheet, inspector_scroll_identity(&app));
}

#[test]
fn inspector_scroll_memory_restores_subject_offsets_with_one_stable_widget() {
    let mut memory = InspectorScrollMemory::default();

    assert_eq!(memory.begin_subject("sheet"), Some(0.0));
    memory.record("sheet".to_owned(), 320.0);
    assert_eq!(memory.begin_subject("component:R1"), Some(0.0));
    memory.record("component:R1".to_owned(), 48.0);
    assert_eq!(memory.begin_subject("sheet"), Some(320.0));
    assert_eq!(memory.begin_subject("sheet"), None);
}

#[test]
fn inspector_scroll_memory_is_bounded_and_clamps_invalid_offsets() {
    let mut memory = InspectorScrollMemory::default();
    for index in 0..=INSPECTOR_SCROLL_HISTORY_LIMIT {
        memory.record(format!("subject:{index}"), index as f32);
    }
    memory.record("negative".to_owned(), -50.0);

    assert_eq!(memory.offsets.len(), INSPECTOR_SCROLL_HISTORY_LIMIT);
    assert_eq!(memory.begin_subject("negative"), Some(0.0));
    assert!(
        memory
            .offsets
            .iter()
            .all(|(_, offset)| offset.is_finite() && *offset >= 0.0)
    );
}

/// A compact panel row — an operating point, a node voltage, a trace's
/// statistics — holds four significant digits whatever precision the reader
/// set for the result tables, and still drops the zeros that only pad a
/// value out.
#[test]
fn a_compact_panel_readout_holds_four_significant_digits() {
    assert_eq!(compact_readout(96.86112e-6, "A"), "96.86 µA");
    assert_eq!(compact_readout(275.30774e-3, "V"), "275.3 mV");
    assert_eq!(compact_readout(310.10824e-6, "S"), "310.1 µS");
    assert_eq!(compact_readout(4.1, "V"), "4.1 V");
    assert_eq!(compact_readout(0.9, "V"), "900 mV");
}
