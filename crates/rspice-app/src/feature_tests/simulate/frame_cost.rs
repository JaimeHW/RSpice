//! What one frame of a studio route costs the simulation model.
//!
//! A surface that resolves the same thing twice looks exactly like one that
//! resolves it once: both paint the same pixels, both pass every assertion
//! about what they say, and the only difference is how long the frame took.
//! The Analyses route expanded the declared space twice a frame for months and
//! the Run Set route six times, and nothing could have failed over it.
//!
//! So these count instead of reading. `simulation::cost_probe` records the
//! three derivations a frame is allowed to pay for once, under `#[cfg(test)]`,
//! and each route asserts its own count. A shipped build has no counter and no
//! branch.

use super::stage::show_on_stage;
use crate::workbench::RSpiceApp;
#[cfg(not(target_arch = "wasm32"))]
use rspice_ui_kit::raster::HeadlessContext as _;

/// The Analyses route expands the declared space when the run set or the
/// plan changes, not on every frame: two frames with nothing edited between
/// them expand it once, and an edited analysis or axis expands it again.
///
/// The list's Runs at cells and the editor's run-points control read which
/// points each analysis runs at, and resolving that expands the space, which
/// costs the size of the space. At 10,000 points and 30 analyses that took
/// 145 ms of every frame the route was drawn, to paint what the frame before
/// had painted.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_analyses_route_expands_the_declared_space_again_only_when_it_changes() {
    use rspice_simulation_contract::cost_probe::{Derivation, count, reset};
    use rspice_simulation_contract::run_set::RunSetDimensionKind;

    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = RSpiceApp::test_instance();
    rspice_app_state::workbench::examples::load_example(
        "Voltage Divider",
        &mut app.state.model.schematic,
    );
    app.state.sync_active_schematic_to_workspace();
    app.state.simulate.simulation_page = rspice_app_state::state::SimulationPage::Analyses;
    for dimension in &mut app.state.model.sim_setup.run_set.dimensions {
        dimension.enabled = dimension.kind() == RunSetDimensionKind::Temperature;
    }
    let frame = |app: &mut RSpiceApp| {
        ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1600.0, 1200.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| show_on_stage(ui, app));
            },
        )
    };

    reset();
    let output = frame(&mut app);
    assert!(
        !output.shapes.is_empty(),
        "the frame drew the Analyses route"
    );
    frame(&mut app);
    assert_eq!(
        count(Derivation::SpaceExpansion),
        1,
        "two frames with nothing edited expand the space once"
    );

    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("the test instance has a stable plan");
    let first = plan.instances()[0].id();
    plan.set_instance_name(first, "Renamed")
        .expect("the analysis takes a name");
    reset();
    frame(&mut app);
    assert_eq!(
        count(Derivation::SpaceExpansion),
        1,
        "an edited analysis is expanded again"
    );

    let temperature = app
        .state
        .model
        .sim_setup
        .run_set
        .dimensions
        .iter_mut()
        .find(|dimension| dimension.kind() == RunSetDimensionKind::Temperature)
        .expect("the test instance declares a temperature axis");
    temperature
        .set_values("0\n50\n100")
        .expect("the values read");
    reset();
    frame(&mut app);
    assert_eq!(
        count(Derivation::SpaceExpansion),
        1,
        "an edited axis is expanded again"
    );
}

/// One frame of one studio route, and what it made the model derive.
///
/// The counters are per thread and the routes are drawn one at a time, so a
/// frame's cost is exactly what this returns.
#[cfg(not(target_arch = "wasm32"))]
fn derivations_for_route(page: rspice_app_state::state::SimulationPage) -> (usize, usize, usize) {
    use rspice_simulation_contract::cost_probe::{Derivation, count, reset};

    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = RSpiceApp::test_instance();
    rspice_app_state::workbench::examples::load_example(
        "Voltage Divider",
        &mut app.state.model.schematic,
    );
    app.state.sync_active_schematic_to_workspace();
    app.state.simulate.simulation_page = page;
    // A declared axis, so the space is a matrix rather than a single point and
    // an expansion actually costs something.
    for dimension in &mut app.state.model.sim_setup.run_set.dimensions {
        dimension.enabled = dimension.kind()
            == rspice_simulation_contract::run_set::RunSetDimensionKind::Temperature;
    }

    reset();
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1600.0, 1200.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| show_on_stage(ui, &mut app));
        },
    );
    assert!(!output.shapes.is_empty(), "the frame drew {page:?}");
    (
        count(Derivation::SpaceExpansion),
        count(Derivation::RunSetValidation),
        count(Derivation::PlacedSources),
    )
}

/// The Analyses route validates its plan when the plan changes, not on every
/// frame: a second frame with nothing edited validates nothing, and an edited
/// plan is validated again. Every frame walked the whole plan for the list's
/// rows, again for the editor, and tried the editor's repair on a copy of the
/// plan, all to paint what the frame before had painted.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_analyses_route_validates_its_plan_again_only_when_it_changes() {
    use rspice_simulation_contract::cost_probe::{Derivation, count, reset};

    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = RSpiceApp::test_instance();
    rspice_app_state::workbench::examples::load_example(
        "Voltage Divider",
        &mut app.state.model.schematic,
    );
    app.state.sync_active_schematic_to_workspace();
    app.state.simulate.simulation_page = rspice_app_state::state::SimulationPage::Analyses;
    let frame = |app: &mut RSpiceApp| {
        ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1600.0, 1200.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| show_on_stage(ui, app));
            },
        )
    };

    reset();
    frame(&mut app);
    assert!(
        count(Derivation::PlanValidation) > 0,
        "the first frame validates the plan it draws"
    );
    reset();
    frame(&mut app);
    assert_eq!(
        count(Derivation::PlanValidation),
        0,
        "a frame with nothing edited validates nothing"
    );

    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("the test instance has a stable plan");
    let first = plan.instances()[0].id();
    plan.set_instance_name(first, "Renamed")
        .expect("the analysis takes a name");
    reset();
    frame(&mut app);
    assert!(
        count(Derivation::PlanValidation) > 0,
        "an edited plan is validated again"
    );
}

/// The Run Set route derives its space once and validates it once.
///
/// It expanded the declared space six times a frame and validated it seven —
/// the toolbar's status, the run-space card's worst point, the task-rate card,
/// the budgets card, the receipts card and the point table each asked, and each
/// expansion costs the size of the space rather than the size of the
/// declaration. Nothing the route paints is different for it, which is why this
/// counts rather than reads.
///
/// One resolution at the page entry, lent to every card. The expansion is kept
/// between frames against everything it was made from, so an edit anywhere in
/// it is expanded again: see
/// [`the_run_set_route_expands_its_space_again_only_when_it_changes`].
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_run_set_route_derives_its_space_once_a_frame() {
    let (expansions, validations, _) =
        derivations_for_route(rspice_app_state::state::SimulationPage::RunSet);
    assert_eq!(
        (expansions, validations),
        (1, 1),
        "the Run Set route expanded the space {expansions} times and validated it \
         {validations} times in one frame"
    );
}

/// The Outputs route reads the run set without owning it and pays for it
/// once too: its values are judged at the declared points.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_outputs_route_derives_the_space_once_a_frame() {
    use rspice_app_state::state::SimulationPage;

    let (expansions, validations, _) = derivations_for_route(SimulationPage::Outputs);
    assert!(
        expansions <= 1 && validations <= 1,
        "the Outputs route expanded the space {expansions} times and validated it \
         {validations} times in one frame"
    );
}

/// The Excitations route walks the whole design once a frame.
///
/// The walk resolves the nets of every master that places an excitation, and
/// the route asks for two lists off it — the sources and the RF ports — above a
/// heading that counts both. Each of the three asking for itself would walk the
/// design three times to paint one table, so the walk is retained against the
/// design projection it was derived from and every later reader of that
/// projection pays a pointer comparison.
///
/// Counted rather than read, because a route that walks three times paints
/// exactly the table one that walks once does.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_excitations_route_walks_the_whole_design_once_a_frame() {
    let (_, _, walks) = derivations_for_route(rspice_app_state::state::SimulationPage::Excitations);
    assert_eq!(
        walks, 1,
        "the route walked the design {walks} times to paint one ledger"
    );
}

/// The Run Set route expands the declared space when it changes, not on every
/// frame: two frames with nothing edited between them expand and check it
/// once, and an edit to an axis expands it again. Drawing 10,000 points
/// expanded them on every frame for more than a second each.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_run_set_route_expands_its_space_again_only_when_it_changes() {
    use rspice_simulation_contract::cost_probe::{Derivation, count, reset};
    use rspice_simulation_contract::run_set::RunSetDimensionKind;

    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = RSpiceApp::test_instance();
    rspice_app_state::workbench::examples::load_example(
        "Voltage Divider",
        &mut app.state.model.schematic,
    );
    app.state.sync_active_schematic_to_workspace();
    app.state.simulate.simulation_page = rspice_app_state::state::SimulationPage::RunSet;
    for dimension in &mut app.state.model.sim_setup.run_set.dimensions {
        dimension.enabled = dimension.kind() == RunSetDimensionKind::Temperature;
    }
    let frame = |app: &mut RSpiceApp| {
        ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1600.0, 1200.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| show_on_stage(ui, app));
            },
        )
    };

    reset();
    frame(&mut app);
    frame(&mut app);
    assert_eq!(
        count(Derivation::SpaceExpansion),
        1,
        "two frames with nothing edited expand the space once"
    );
    assert_eq!(count(Derivation::RunSetValidation), 1, "and check it once");

    let temperature = app
        .state
        .model
        .sim_setup
        .run_set
        .dimensions
        .iter_mut()
        .find(|dimension| dimension.kind() == RunSetDimensionKind::Temperature)
        .expect("the test instance declares a temperature axis");
    temperature
        .set_values("0\n50\n100")
        .expect("the values read");
    reset();
    frame(&mut app);
    assert_eq!(
        count(Derivation::SpaceExpansion),
        1,
        "an edited axis is expanded again"
    );
}
