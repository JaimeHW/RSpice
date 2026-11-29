//! Tests for the simulation studio's workflow dialogs.
//!
//! A workflow dialog is a plan edit with a control that commits it, so what
//! these pin is when that control is live: an edit the plan would refuse, or
//! one that would change nothing, must not be offered as if it would.

use crate::workbench::RSpiceApp;
use egui::Rect;
use egui::vec2;
use rspice_app_simulate::workbench::simulate::SimulateFeature;
use rspice_app_simulate::workbench::surfaces::simulate::catalog::ANALYSIS_CATALOG_SEARCH_LABEL;

/// The simulation plan workflows as the frame's dialog walk draws them, with
/// what they raised answered straight after.
pub(crate) fn show_workflow_dialogs_on_stage(ctx: &egui::Context, app: &mut RSpiceApp) {
    SimulateFeature::render_workflow_dialogs(&mut crate::workbench::features::cx(app), ctx);
    app.after_contribution();
}

/// The catalogue opens over a plan that does not resolve.
///
/// It has to. The control that arms it is drawn on all nine setup routes and
/// sits in the Simulate menu, and `palette_open` withdraws the application's
/// keyboard the moment it is set — so a host that gave up when the plan could
/// not be read would leave the reader inside a modal with no window, no search
/// field and no Escape. The catalogue lists every kind whatever the plan
/// holds, and the insert itself refuses in its own words if the plan still
/// cannot take it.
#[test]
fn the_analysis_catalogue_opens_over_a_plan_that_does_not_resolve() {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let mut app = RSpiceApp::test_instance();
    app.state.model.sim_setup.analysis_plan = None;
    assert!(
        app.state.model.sim_setup.stable_analysis_plan().is_err(),
        "the fixture is a project whose plan has no stable analysis identity"
    );
    app.state.model.sim_setup.session.palette_open = true;

    let mut run = || {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1_200.0, 900.0))),
                ..egui::RawInput::default()
            },
            |ctx| show_workflow_dialogs_on_stage(ctx, &mut app),
        )
    };
    // A content-height surface lays out against its previous measurement.
    let _ = run();
    let nodes = run()
        .platform_output
        .accesskit_update
        .map(|update| update.nodes)
        .unwrap_or_default();

    assert!(
        nodes.iter().any(|(_, node)| node
            .label()
            .is_some_and(|label| label == ANALYSIS_CATALOG_SEARCH_LABEL)),
        "the catalogue is drawn, and the field it focuses announces itself"
    );
    let offers = nodes
        .iter()
        .filter(|(_, node)| {
            node.label()
                .is_some_and(|label| label.starts_with("Analysis: "))
        })
        .count();
    assert!(
        offers > 8,
        "the catalogue still lists what the plan could take; it offered {offers} rows"
    );
}

/// Add variable… opens a new design variable with nothing written in: its
/// name, value, what it is for and its bounds are the author's, so none is
/// there for them to delete first.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_new_design_variable_opens_with_nothing_written_in() {
    use egui::accesskit::Role;

    let mut e = crate::feature_tests::engineer::Engineer::new_project("variables");
    e.setup_page("Variables");
    e.press("Add variable\u{2026}", Role::Button);
    let shown = e.step(Vec::new()).to_vec();
    for field in ["Name", "Expression", "Description", "Allowed range"] {
        let control = shown
            .iter()
            .find(|control| control.role == Role::TextInput && control.label == field)
            .unwrap_or_else(|| panic!("the dialog has no {field} field"));
        assert_eq!(control.value, "", "{field} opens empty");
    }
}
