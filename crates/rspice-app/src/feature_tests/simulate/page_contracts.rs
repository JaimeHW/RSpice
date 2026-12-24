//! The Simulation Studio setup pages drawn over the whole application: every
//! route renders its own heading without an identity clash, the page's own
//! subject reaches the screen, and the records paint what the plan holds.
//! The other page sweeps draw through the render helpers here.

use super::stage::show_on_stage;
use crate::workbench::RSpiceApp;
use egui::{Rect, vec2};
use rspice_app_simulate::workbench::surfaces::simulate::fixtures::plan_id;
use rspice_app_state::state::SimulationPage;
use rspice_ui_kit::raster::HeadlessContext as _;

/// Render one page and collect the text it painted.
pub(super) fn render(page: SimulationPage, width: f32) -> String {
    render_with(page, width, |_| {})
}

/// The rendered viewport's height.
///
/// Every page draws inside a `ScrollArea`, which paints only what is visible,
/// so a page taller than this frame is collected in part and a test asserting
/// on its lower half fails for a reason that has nothing to do with the page.
/// The measure is therefore taller than the tallest page rather than tuned to
/// a particular one: what a test wants to see is the whole page.
pub(super) const RENDER_VIEWPORT_HEIGHT: f32 = 2600.0;

/// Render one page over an app the caller has seeded first.
///
/// A registry page shows its record editor only once something is selected, so
/// a test that wants to see those controls has to put a record in the plan and
/// select it before the frame runs.
pub(super) fn render_with(
    page: SimulationPage,
    width: f32,
    seed: impl FnOnce(&mut RSpiceApp),
) -> String {
    fn collect(shape: &egui::epaint::Shape, rendered: &mut String) {
        match shape {
            egui::epaint::Shape::Text(text) => {
                rendered.push_str(&text.galley.job.text);
                rendered.push('\n');
            }
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect(shape, rendered);
                }
            }
            _ => {}
        }
    }

    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = RSpiceApp::test_instance();
    app.state.simulate.simulation_page = page;
    seed(&mut app);
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(width, RENDER_VIEWPORT_HEIGHT),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    show_on_stage(ui, &mut app);
                });
        },
    );
    let mut rendered = String::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut rendered);
    }
    rendered
}

/// Every field of an authored record has to reach the screen, not just exist
/// in the model. These two pages are the only place a record can be changed,
/// so a field that silently stopped painting would take its capability with
/// it.
#[test]
fn a_selected_record_paints_every_field_of_its_contract() {
    use rspice_app_state::state::{
        DesignVariable, DesignVariableQuantity, SavedOutput, SavedOutputCompatibility,
    };

    let rendered = render_with(SimulationPage::Outputs, 1200.0, |app| {
        let id = plan_id(&app.state.model);
        let output = SavedOutput::new(
            "vout",
            "V(out)",
            SavedOutputCompatibility::AllCompatibleAnalyses,
        )
        .expect("valid saved output");
        app.state
            .model
            .workspace
            .content
            .add_saved_output(id, output)
            .expect("the plan accepts it");
        app.state.simulate.selected_saved_output = Some("vout".to_owned());
    });
    // An output's whole record is its row: every column heads the table, and
    // the row holds its name, its expression and the analyses it applies to.
    for shown in [
        "Name",
        "Expression",
        "Analyses",
        "Plot",
        "Save",
        "Limit",
        "Value",
        "Status",
        "vout",
        "V(out)",
        "All",
    ] {
        assert!(
            rendered.lines().any(|line| line == shown),
            "the output's {shown:?} did not reach the screen:\n{rendered}"
        );
    }

    let rendered = render_with(SimulationPage::Variables, 1200.0, |app| {
        let id = plan_id(&app.state.model);
        let variable = DesignVariable::new(
            "rload",
            "1kohm",
            DesignVariableQuantity::Resistance,
            "load resistance",
            None,
            false,
        )
        .expect("valid design variable");
        app.state
            .model
            .workspace
            .content
            .add_design_variable(id, variable)
            .expect("the plan accepts it");
        app.state.simulate.selected_design_variable = Some("rload".to_owned());
    });
    // A variable's whole record is its row: every column heads the table, and
    // the row holds the value as typed, what it resolves to and its words.
    for shown in [
        "Name",
        "Value",
        "Resolved",
        "Min",
        "Max",
        "Tunable",
        "Description",
        "rload",
        "1kohm",
        "1.000 k\u{3a9}",
        "load resistance",
    ] {
        assert!(
            rendered.lines().any(|line| line == shown),
            "the variable's {shown:?} did not reach the screen:\n{rendered}"
        );
    }
    assert_eq!(
        rendered.lines().filter(|line| *line == "\u{2014}").count(),
        2,
        "an unbounded variable's Min and Max are each an absent value:\n{rendered}"
    );
}

/// Every page opens with the one bar, which names the test; the page names
/// itself once, on its open row in the rail.
#[test]
fn every_setup_route_opens_with_the_bar_without_an_identity_clash() {
    for page in SimulationPage::NAVIGATION {
        if page == SimulationPage::Analyses {
            continue;
        }
        for width in [720.0, 1200.0] {
            let rendered = render(page, width);
            assert!(
                rendered.lines().any(|line| line == "Default test"),
                "{page:?} at {width}px did not open with the bar naming the test:\n{rendered}"
            );
            assert!(
                !rendered.contains("First use of")
                    && !rendered.contains("Second use of")
                    && !rendered.contains("Double use of"),
                "{page:?} rendered an egui ID-clash diagnostic at {width}px:\n{rendered}"
            );
        }
    }
}

/// Every field of `SimulationOptions` that reaches the engine has a field on
/// the Options page, because this page is its only editor: the bypass
/// voltage and TNOM were once reachable solely through a modal that could
/// not be opened, so every field is checked by name and a layout change
/// cannot quietly strand one again. The form's sections and the two grids
/// stand under their own headers.
#[test]
fn the_options_page_carries_every_option_the_engine_reads() {
    let rendered = render(SimulationPage::Solver, 1200.0);
    for words in [
        "Tolerances",
        "Preset",
        "Fast",
        "Balanced",
        "Accurate",
        "Robust",
        "Relative tolerance",
        "Voltage tolerance",
        "Current tolerance",
        "Charge tolerance",
        "Residual tolerance",
        "Convergence aids",
        "Homotopy",
        "GMIN",
        "Newton damping",
        "DC iterations",
        "Node shunt to ground",
        "Device bypass",
        "Bypass tolerance",
        "Bypass voltage",
        "Time integration",
        "Default method",
        "Minimum timestep",
        "Maximum timestep",
        "Timestep iterations",
        "Truncation factor",
        "Relative step error",
        "Absolute step error",
        "Matrix",
        "Solver",
        "Pivot threshold",
        "Absolute pivot",
        "Temperature and netlist",
        "TNOM",
        "Netlist dialect",
        "Random seed",
        "Initial conditions",
        "Node sets",
        "Add node\u{2026}",
    ] {
        assert!(
            rendered.contains(words),
            "the Options page did not state {words:?}:\n{rendered}"
        );
    }
}

/// With no test open, which only a broken project reaches, the Analyses
/// page says so in sentences, not in the plan's lower-case fragments.
#[test]
fn with_no_test_open_the_analyses_page_says_so_in_sentences() {
    let rendered = render_with(SimulationPage::Analyses, 1600.0, |app| {
        app.state.model.sim_setup.analysis_plan = None;
    });
    assert!(rendered.contains("No test is open."), "{rendered}");
    assert!(!rendered.contains("no test is open"), "{rendered}");
}
