//! The inspector docks, painted from seeded state: Verify's, and the
//! inspector Simulate does not keep.

use egui::Vec2;
use rspice_ui_kit::raster::HeadlessContext as _;

use crate::workbench::RSpiceApp;
use rspice_app_simulate::workbench::surfaces::verify::raster::seed_monte_carlo;
use rspice_app_state::state::VerificationPage;
use rspice_app_state::workbench::workspace::Workspace;

const INSPECTOR_DEFAULT_WIDTH: f32 = 312.0;

fn verify_app(page: VerificationPage) -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Verify);
    app.state.simulate.verification_page = page;
    app
}

/// The Verify fixtures' Monte Carlo run: forty Corners & sweeps trials of
/// seed 0x1A2B against a 40 dB gain floor, judged into the verification
/// sheet.
fn verify_monte_carlo() -> RSpiceApp {
    let mut app = verify_app(VerificationPage::MonteCarlo);
    seed_monte_carlo(&mut app.state.model);
    app
}

fn verify_yield_empty() -> RSpiceApp {
    verify_app(VerificationPage::MonteCarlo)
}

fn inspector_context() -> egui::Context {
    let ctx = egui::Context::default();
    ctx.set_os(egui::os::OperatingSystem::Nix);
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx
}

/// One frame of the inspector dock at its default width, fed `events`: every
/// run of text it painted, with where it landed.
fn simulate_pass(
    ctx: &egui::Context,
    app: &mut RSpiceApp,
    events: Vec<egui::Event>,
) -> Vec<(String, egui::Rect)> {
    fn walk(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| walk(shape, out)),
            egui::Shape::Text(text) if !text.galley.text().trim().is_empty() => out.push((
                text.galley.text().to_owned(),
                egui::Rect::from_min_size(text.pos, text.galley.size()),
            )),
            _ => {}
        }
    }
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(INSPECTOR_DEFAULT_WIDTH, 800.0),
            )),
            events,
            ..Default::default()
        },
        |ui| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    rspice_app_workbench::workbench::docks::inspector::show(
                        ui,
                        app,
                        crate::feature_tests::dock_header_height(),
                    )
                });
        },
    );
    let mut painted = Vec::new();
    for shape in &output.shapes {
        walk(&shape.shape, &mut painted);
    }
    painted
}

fn simulate_text(app: &mut RSpiceApp) -> Vec<String> {
    let ctx = inspector_context();
    simulate_pass(&ctx, app, Vec::new());
    simulate_pass(&ctx, app, Vec::new())
        .into_iter()
        .map(|(text, _)| text)
        .collect()
}

/// Simulate keeps no inspector: each of its pages edits its selected row
/// itself, and a run's results are its bar's Open Run away. Verify keeps
/// its own.
#[test]
fn simulate_keeps_no_inspector_and_verify_keeps_its_own() {
    use rspice_app_workbench::workbench::layout::SurfaceDocks;
    use rspice_app_workbench::workbench::routing::surface_catalog::SurfaceId;

    assert!(!SurfaceDocks::of(SurfaceId::Simulate).inspector);
    assert!(SurfaceDocks::of(SurfaceId::Simulate).navigator);
    assert!(SurfaceDocks::of(SurfaceId::Verify).inspector);
}

fn assert_states(painted: &[String], present: &[&str], absent: &[&str]) {
    for expected in present {
        assert!(
            painted.iter().any(|text| text == expected),
            "{expected:?} is missing: {painted:?}"
        );
    }
    for gone in absent {
        assert!(
            !painted.iter().any(|text| text.contains(gone)),
            "{gone:?} is still stated: {painted:?}"
        );
    }
}

/// With no trial selected, the inspector states the campaign the view's
/// statistics came from, and nothing the table, its summary or its detail
/// already show.
#[test]
fn the_verify_inspector_states_the_monte_carlo_run_without_its_dataset_identity() {
    let painted = simulate_text(&mut verify_monte_carlo());

    assert_states(
        &painted,
        &[
            "Monte Carlo",
            "Trials",
            "40 of 40",
            "Seed",
            "6699",
            "12.4 s",
        ],
        &[
            "Run definition",
            "Wilson",
            "Dataset",
            "complete",
            "CI",
            "Worst samples",
            "Specification yields",
        ],
    );
}

#[test]
fn the_verify_inspector_says_once_that_no_monte_carlo_ran() {
    let painted = simulate_text(&mut verify_yield_empty());

    assert_states(
        &painted,
        &["Monte Carlo", "No Monte Carlo run"],
        &[
            "Unavailable",
            "Seed",
            "Worst samples",
            "Specification yields",
            "No active",
        ],
    );
}
