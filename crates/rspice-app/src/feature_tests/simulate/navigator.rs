//! The navigator's Simulate rail drawn over the whole application: the
//! tests over the pages, a check's findings marking the page they are about,
//! Connect rules only for a design with a discrete side, another test opened
//! from its row, and nothing derived from the design to draw it.

use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_flow_tests::User;
use rspice_app_state::state::{PreflightIssue, PreflightRemediation, PreflightReport};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::docks::navigator;
use rspice_ui_kit::raster::HeadlessContext as _;

/// Every painted run of text in the navigator, with where it landed.
fn navigator_painted_lines(width: f32, app: &mut RSpiceApp) -> Vec<(String, egui::Rect)> {
    fn collect(shape: &egui::epaint::Shape, out: &mut Vec<(String, egui::Rect)>) {
        match shape {
            egui::epaint::Shape::Text(text) => out.push((
                text.galley.job.text.clone(),
                egui::Rect::from_min_size(text.pos, text.galley.size()),
            )),
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect(shape, out);
                }
            }
            _ => {}
        }
    }

    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(width, 1400.0),
        )),
        ..Default::default()
    };
    let output = ctx.run_headless(input, |ctx| {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                ui.set_width(width);
                navigator::show(ui, app, crate::feature_tests::dock_header_height());
            });
    });
    let mut lines = Vec::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut lines);
    }
    lines
}

fn simulate_app() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Simulate);
    app
}

/// The rail's lines, its header first, in the order they stand: top to
/// bottom, and along a line left to right.
fn rail(app: &mut RSpiceApp) -> Vec<String> {
    let mut painted = navigator_painted_lines(228.0, app);
    let line = |rect: &egui::Rect| (rect.center().y / 4.0).round();
    painted.sort_by(|left, right| {
        line(&left.1)
            .total_cmp(&line(&right.1))
            .then(left.1.left().total_cmp(&right.1.left()))
    });
    painted.into_iter().map(|(text, _)| text).collect()
}

/// The open test over the pages it is set up on, in the order a test is
/// set up, under Tests and their count as the rail's first header and with
/// no title above it. The test says under its name what it runs and how.
/// Each run mode has its page, Monte Carlo and Optimization after Corners &
/// sweeps. The pages carry no counts and the rail no filter, creating slab
/// or run-set summary: what a page holds is the page's to say.
#[test]
fn the_rail_lists_the_tests_over_the_pages_of_the_open_one() {
    let mut app = simulate_app();
    let test = app.state.model.sim_setup.active_plan_name().to_string();
    let mut lines = rail(&mut app);
    let detail = lines.remove(3);
    assert!(detail.ends_with(" \u{b7} Single run"), "{detail:?}");
    assert_eq!(
        lines,
        [
            "Tests",
            "1",
            test.as_str(),
            "Setup",
            "Analyses",
            "Variables",
            "Outputs",
            "Corners & sweeps",
            "Monte Carlo",
            "Optimization",
            "Models",
            "Stimuli",
            "Options",
        ],
        "an analog design lists no Connect rules"
    );
}

/// A check's finding marks the page it is about, and the open test says
/// how many it found; a page with nothing found carries no mark.
#[test]
fn a_finding_marks_its_page_and_the_open_test_counts_it() {
    let mut app = simulate_app();
    // The check read the open test as it stands.
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the project has a test");
    let (plan_id, plan_revision) = (plan.id(), plan.revision());
    app.state.runs.preflight.report = Some(PreflightReport {
        simulation_plan_id: Some(plan_id),
        simulation_plan_revision: Some(plan_revision),
        blockers: vec![PreflightIssue {
            check: "Outputs".to_owned(),
            headline: None,
            observed: "An output names a node the design does not hold.".to_owned(),
            required: Some("Name in each output a node or part the design holds".to_owned()),
            remediation: PreflightRemediation::SavedOutput { name: None },
        }],
        ..PreflightReport::retained_for_test(0)
    });
    let painted = navigator_painted_lines(228.0, &mut app);
    let line_of = |name: &str| {
        painted
            .iter()
            .find(|(text, _)| text == name)
            .map(|(_, rect)| rect.center().y)
            .unwrap_or_else(|| panic!("the rail draws {name}"))
    };
    let on_line = |y: f32| {
        painted
            .iter()
            .filter(|(_, rect)| (rect.center().y - y).abs() < 4.0)
            .map(|(text, _)| text.as_str())
            .collect::<Vec<_>>()
    };
    let test = app.state.model.sim_setup.active_plan_name().to_string();
    assert!(on_line(line_of(&test)).contains(&"1 problem"));
    assert_eq!(
        on_line(line_of("Outputs")),
        ["Outputs"],
        "the mark is drawn, not written"
    );
    assert_eq!(on_line(line_of("Analyses")), ["Analyses"]);
}

/// Connect rules converts at a design's analog/digital boundaries, so the
/// rail lists it only where the design has a discrete side: a connectrules
/// block in the project's sources, here.
#[test]
fn connect_rules_is_listed_only_for_a_design_with_a_discrete_side() {
    let mut app = simulate_app();
    assert!(!rail(&mut app).iter().any(|line| line == "Connect rules"));

    let source = rspice_app_state::state::ProjectSourceDocument::try_new(
        "rules.vams",
        "`include \"disciplines.vams\"\nconnectrules mixed;\n  connect d2a;\nendconnectrules\n",
    )
    .expect("a source document");
    app.state
        .model
        .workspace
        .content
        .project_sources
        .insert(source)
        .expect("the project takes the source");
    let lines = rail(&mut app);
    let options = lines.iter().position(|line| line == "Options");
    assert_eq!(
        lines.iter().position(|line| line == "Connect rules"),
        options.map(|at| at + 1),
        "{lines:?}"
    );
}

/// Pressing another test's row opens that test, its own analyses and
/// settings with it.
#[test]
fn pressing_another_tests_row_opens_it() {
    let mut app = simulate_app();
    let first = app.state.model.sim_setup.active_plan_name().to_string();
    app.state
        .model
        .sim_setup
        .create_plan("Corner sweep")
        .expect("the catalog takes a second test");
    assert_eq!(
        app.state.model.sim_setup.active_plan_name().as_str(),
        "Corner sweep",
        "a new test opens"
    );
    let lines = rail(&mut app);
    assert!(lines.contains(&first), "{lines:?}");

    let mut user = User::new(app);
    // The row, not its check box, which shares its name.
    user.click_role(&first, egui::accesskit::Role::Button);
    assert_eq!(
        user.app
            .state
            .model
            .sim_setup
            .active_plan_name()
            .to_string(),
        first
    );
}

/// Escape on a test's name being typed into its row drops what was typed,
/// and Enter keeps it: no shortcut takes the Escape first.
#[test]
fn escape_on_a_tests_name_typed_into_its_row_keeps_the_name() {
    fn stroke(user: &mut User, key: egui::Key) {
        user.frame(
            [true, false]
                .map(|pressed| egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                })
                .to_vec(),
        );
    }
    fn rename(user: &mut User, name: &str, typed: &str, closing: egui::Key) -> String {
        // The row, not its check box, which shares its name.
        user.focus_on_role(name, egui::accesskit::Role::Button);
        stroke(user, egui::Key::F2);
        user.frame(vec![egui::Event::Text(typed.to_owned())]);
        stroke(user, closing);
        user.settle();
        user.app
            .state
            .model
            .sim_setup
            .active_plan_name()
            .to_string()
    }

    let app = simulate_app();
    let name = app.state.model.sim_setup.active_plan_name().to_string();
    let mut user = User::new(app);
    assert_eq!(
        rename(&mut user, &name, "qq", egui::Key::Escape),
        name,
        "Escape kept the name typed into the row"
    );
    assert_eq!(rename(&mut user, &name, "qq", egui::Key::Enter), "qq");
}

/// The rail draws from what the state holds: once the run set of a change has
/// been checked, it validates none and walks no design to draw a row.
#[test]
fn the_rail_derives_nothing_from_the_design_to_draw() {
    use rspice_simulation_contract::cost_probe::{Derivation, count, reset};

    let mut app = simulate_app();
    rspice_app_state::workbench::examples::load_example(
        "Voltage Divider",
        &mut app.state.model.schematic,
    );
    app.state.sync_active_schematic_to_workspace();

    let _ = navigator_painted_lines(228.0, &mut app);
    reset();
    let painted = navigator_painted_lines(228.0, &mut app);
    assert!(painted.iter().any(|(text, _)| text == "Setup"));
    assert_eq!(count(Derivation::RunSetValidation), 0);
    assert_eq!(count(Derivation::PlacedSources), 0);
}

/// The Simulate menu holds the tests list's own New test, Compare with\u{2026},
/// Export setup\u{2026} and Import setup\u{2026}, on the open test, so none lives
/// only under a right-click: New test adds a test and opens it.
#[test]
fn the_simulate_menu_holds_the_tests_lists_rows() {
    use crate::feature_tests::replay::{Replay, only};
    use egui::accesskit::Role;

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Simulate);
    let earlier = app.state.model.sim_setup.plan_order();
    let mut replay = Replay::of(app);

    let menu = replay.click("Simulate", Role::MenuItem);
    for row in [
        "New test",
        "Compare with\u{2026}",
        "Export setup\u{2026}",
        "Import setup\u{2026}",
    ] {
        only(&menu, row, Role::MenuItem);
    }
    replay.click("New test", Role::MenuItem);

    let setup = &replay.app.state.model.sim_setup;
    assert_eq!(
        setup.plan_order().len(),
        earlier.len() + 1,
        "a test is added"
    );
    let open = setup
        .stable_analysis_plan()
        .map(|plan| plan.id())
        .expect("a test is open");
    assert!(!earlier.contains(&open), "the new test is the open one");
}
