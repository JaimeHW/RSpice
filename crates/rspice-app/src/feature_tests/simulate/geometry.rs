//! Where this surface puts what it paints.
//!
//! `tests` judges what the studio says and `click_tests` what a press on it
//! does. This is the third question and the one neither can ask: two things
//! laid out by two separate measurements have to agree about the space
//! between them, and only their coordinates answer that.

use super::stage::show_on_stage;
use egui::{Rect, vec2};
use rspice_app_simulate::workbench::surfaces::simulate::ANALYSIS_CATEGORY_ORDER;
use rspice_app_simulate::workbench::surfaces::simulate::lifecycle::{
    analysis_catalog_group, insert_analysis_instance,
};

use crate::workbench::RSpiceApp;
use rspice_app_state::simulation::plan::AnalysisKind;

/// One painted line of the Analyses route: its text and where it landed.
#[derive(Clone, Debug)]
struct PaintedLine {
    text: String,
    left: f32,
    right: f32,
    top: f32,
}

/// Every line of text a rendered frame painted, and where each landed.
fn painted_lines(shapes: &[egui::epaint::ClippedShape]) -> Vec<PaintedLine> {
    fn collect(shape: &egui::epaint::Shape, out: &mut Vec<PaintedLine>) {
        match shape {
            egui::epaint::Shape::Text(text) => out.push(PaintedLine {
                text: text.galley.job.text.clone(),
                left: text.pos.x,
                right: text.pos.x + text.galley.size().x,
                top: text.pos.y,
            }),
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect(shape, out);
                }
            }
            _ => {}
        }
    }

    let mut lines = Vec::new();
    for clipped in shapes {
        collect(&clipped.shape, &mut lines);
    }
    lines
}

/// An option field states its value and no tag beside it.
///
/// Every option field once carried a tag on its caption row, and every tag
/// read `default` — including the fields holding the plan's own value, where
/// it said nothing the value did not. An empty well the engine resolves now
/// reads `default` inside itself, and a well holding a value shows only the
/// value. The row shows the option's words; its SPICE name is in the hover.
#[test]
fn an_option_field_states_default_only_inside_an_empty_well() {
    use rspice_app_state::simulation::plan::NumericOverrideOption as O;

    let lines = analyses_form_lines(AnalysisKind::Transient, ROUTE_WIDTH)
        .expect("the default plan holds a transient");
    let caption = |option: O| {
        let label = option.label();
        let shown = label.split(" \u{00b7} ").next().unwrap_or(label);
        lines
            .iter()
            .find(|line| line.text == shown)
            .unwrap_or_else(|| panic!("the transient form draws {shown:?}"))
            .clone()
    };
    // The plan states a truncation bound, so its well holds a number; the
    // plan states no LTE bound, so that well is empty.
    let valued = caption(O::Trtol);
    let empty = caption(O::LteReltol);
    // What the row shows after its label: the well's text, and nothing else.
    let beside = |row: &PaintedLine| {
        lines
            .iter()
            .filter(|line| {
                !line.text.is_empty() && (line.top - row.top).abs() < 6.0 && line.left > row.right
            })
            .map(|line| line.text.clone())
            .collect::<Vec<_>>()
    };
    for row in [&valued, &empty] {
        let beside = beside(row);
        assert!(
            beside
                .iter()
                .all(|text| !matches!(text.as_str(), "override" | "study default")),
            "{:?} carries a tag on its row: {beside:?}",
            row.text
        );
    }
    assert_eq!(
        beside(&empty),
        vec!["default".to_owned()],
        "the empty LTE well reads `default` inside itself, and nothing else does"
    );
    assert!(
        !beside(&valued).iter().any(|text| text == "default"),
        "a well holding the plan's value shows only the value"
    );
}

/// The Analyses route with one analysis of `kind` selected, at `width`.
///
/// The kind is inserted where the default plan does not hold one. `None` where
/// the plan refuses the insert, which is a kind that has no form to measure.
fn analyses_form_lines(kind: AnalysisKind, width: f32) -> Option<Vec<PaintedLine>> {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = RSpiceApp::test_instance();
    let plan = app.state.model.sim_setup.stable_analysis_plan_mut().ok()?;
    let instance = match plan
        .instances()
        .iter()
        .find(|instance| instance.kind() == kind)
    {
        Some(instance) => instance.id(),
        None => plan.insert(kind).ok()?.0,
    };
    app.state.simulate.simulation_page = rspice_app_state::state::SimulationPage::Analyses;
    app.state.simulate.active_analysis_instance = Some(instance);
    super::accessibility::open_every_option_section(&mut app);
    let mut run = || {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 2_600.0))),
                ..egui::RawInput::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| show_on_stage(ui, &mut app));
            },
        )
    };
    // The surface resolves its content width against the scrollbar track it
    // reserves, which it only knows on a second pass.
    let _ = run();
    Some(painted_lines(&run().shapes))
}

/// The window the split-route scrolling cases are drawn in.
const ROUTE_WIDTH: f32 = 1_440.0;

/// The list's first column head, as painted: the list's topmost line.
const FIRST_GROUP: &str = "Analysis";

/// The Analyses route held open in a 1440-point window across many passes, so
/// a wheel's eased scroll can run its course between two measurements.
struct AnalysesRoute {
    ctx: egui::Context,
    app: RSpiceApp,
    height: f32,
}

impl AnalysesRoute {
    fn open(mut app: RSpiceApp, height: f32) -> Self {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        app.state.simulate.simulation_page = rspice_app_state::state::SimulationPage::Analyses;
        let mut route = Self { ctx, app, height };
        route.settle(Vec::new());
        route
    }

    fn pass(&mut self, events: Vec<egui::Event>) -> Vec<PaintedLine> {
        let app = &mut self.app;
        let output = self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(ROUTE_WIDTH, self.height),
                )),
                events,
                ..egui::RawInput::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| show_on_stage(ui, app));
            },
        );
        painted_lines(&output.shapes)
    }

    /// `events`, then passes until anything they set moving has stopped.
    fn settle(&mut self, events: Vec<egui::Event>) -> Vec<PaintedLine> {
        let mut lines = self.pass(events);
        for _ in 0..60 {
            lines = self.pass(Vec::new());
        }
        lines
    }
}

/// A plan holding one instance of every kind it accepts, which is far more
/// than a 900-point window shows, with its transient analysis selected: the
/// longest form, and one that runs past the window too.
fn crowded_plan() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("the test plan resolves");
    for kind in AnalysisKind::MANIFEST_ORDER {
        if plan
            .instances()
            .iter()
            .all(|instance| instance.kind() != kind)
        {
            let _ = plan.insert(kind);
        }
    }
    select_transient(&mut app.state);
    app
}

fn select_transient(state: &mut crate::workbench::AppState) {
    let plan = state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("the test plan resolves");
    let transient = match plan
        .instances()
        .iter()
        .find(|instance| instance.kind() == AnalysisKind::Transient)
    {
        Some(instance) => instance.id(),
        None => plan.insert(AnalysisKind::Transient).expect("transient").0,
    };
    state.simulate.active_analysis_instance = Some(transient);
}

fn top_of(lines: &[PaintedLine], text: &str) -> f32 {
    lines
        .iter()
        .find(|line| line.text == text)
        .unwrap_or_else(|| panic!("{text:?} is painted"))
        .top
}

/// An analysis made active from outside the stack is scrolled into its view.
///
/// The stack scrolls on its own now, so the analysis the catalogue inserts and
/// selects can land below what the stack shows. The catalogue's own two steps
/// are taken here — insert, then select — with the stack at its top and the
/// new row at its far end.
#[test]
fn an_analysis_made_active_below_the_stacks_view_is_scrolled_into_it() {
    // The list's head stays put over its rows, so the first row is what
    // moves when the list scrolls. Named, so no other line says the same.
    let first_row = "Top row";
    let mut app = crowded_plan();
    {
        let plan = app
            .state
            .model
            .sim_setup
            .stable_analysis_plan_mut()
            .expect("the test plan resolves");
        let top = plan.instances()[0].id();
        plan.set_instance_name(top, first_row)
            .expect("the first analysis takes a name");
    }
    let mut route = AnalysesRoute::open(app, 900.0);
    let first = route.settle(Vec::new());
    let top = top_of(&first, first_row);
    // The lowest group the plan holds a kind in, and of its kinds the one the
    // plan took last: Monte Carlo, which hangs from no other analysis, so its
    // new instance lands at the list's foot rather than under a transient.
    let last_kind = {
        let plan = route
            .app
            .state
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("the test plan resolves");
        let insertable = plan
            .instances()
            .iter()
            .map(|instance| instance.kind())
            .collect::<Vec<_>>();
        ANALYSIS_CATEGORY_ORDER
            .into_iter()
            .rev()
            .find_map(|group| {
                insertable
                    .iter()
                    .rev()
                    .copied()
                    .find(|kind| analysis_catalog_group(*kind) == group)
            })
            .expect("the plan holds an analysis")
    };
    let inserted = insert_analysis_instance(
        &mut crate::workbench::features::cx(&mut route.app),
        last_kind,
    )
    .expect("a second instance of the kind inserts");
    route.app.state.simulate.active_analysis_instance = Some(inserted);

    let after = route.settle(Vec::new());
    let moved = after
        .iter()
        .find(|line| line.text == first_row)
        .map(|line| line.top);
    assert!(
        moved.is_none_or(|moved| moved < top - 40.0),
        "the list scrolled down to the new row: its first row stayed at {moved:?}"
    );
}

/// The Analyses route drawn in a 1440-point window whose docks leave the
/// centre `centre` points wide, at the window's right edge.
fn analyses_route_in_centre(centre: f32) -> Vec<PaintedLine> {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = RSpiceApp::test_instance();
    app.state.simulate.simulation_page = rspice_app_state::state::SimulationPage::Analyses;
    let mut run = || {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(ROUTE_WIDTH, 900.0),
                )),
                ..egui::RawInput::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        let rect = Rect::from_min_max(
                            egui::pos2(ROUTE_WIDTH - centre, 0.0),
                            egui::pos2(ROUTE_WIDTH, 900.0),
                        );
                        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                            show_on_stage(ui, &mut app);
                        });
                    });
            },
        )
    };
    let _ = run();
    painted_lines(&run().shapes)
}

/// On a desktop window the analyses list stays a column left of the
/// editor, however narrow the docks leave the centre: at 1440 with a centre
/// narrower than a phone's window the list's group stands beside the
/// editor's first field, not over it.
#[test]
fn a_desktop_window_keeps_the_analyses_list_beside_the_editor() {
    for centre in [800.0, 560.0, 480.0] {
        let lines = analyses_route_in_centre(centre);
        let group = lines
            .iter()
            .find(|line| line.text == FIRST_GROUP)
            .unwrap_or_else(|| panic!("{FIRST_GROUP:?} is painted at {centre}"));
        let field = lines
            .iter()
            .find(|line| line.text == "Stop time")
            .unwrap_or_else(|| panic!("the editor's first field is painted at {centre}"));
        assert!(
            field.left > group.right,
            "centre {centre}: the editor's field starts right of the list ({} > {})",
            field.left,
            group.right
        );
        assert!(
            field.top < group.top + 400.0,
            "centre {centre}: the editor is beside the list, not under it"
        );
    }
}
