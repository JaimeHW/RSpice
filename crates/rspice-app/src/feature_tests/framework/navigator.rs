//! The navigator's own header and search field: their spacing against the
//! mockup and the names they give assistive technology.

use crate::workbench::RSpiceApp;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::docks::navigator::{header, panel_search};
#[cfg(not(target_arch = "wasm32"))]
use rspice_ui_kit::raster::HeadlessContext as _;

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn navigator_heading_and_search_expose_explicit_accesskit_names() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    let mut query = String::new();
    let mut focus_pending = false;

    let nodes = ctx
        .run_headless(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.set_width(260.0);
                header(ui, &mut app, crate::feature_tests::dock_header_height());
                panel_search(
                    ui,
                    &mut query,
                    "navigator-accessibility-test",
                    "Find instance, net or port",
                    &mut focus_pending,
                );
            });
        })
        .platform_output
        .accesskit_update
        .expect("AccessKit tree update")
        .nodes;

    assert!(nodes.iter().any(|(_, node)| {
        node.role() == egui::accesskit::Role::Heading
            && node.label() == Some("Design navigator")
            && node.level() == Some(2)
    }));
    assert!(nodes.iter().any(|(_, node)| {
        node.role() == egui::accesskit::Role::TextInput
            && node.label() == Some("Find instance, net or port")
    }));
}
