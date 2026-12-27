//! The toolbar's run chip: what Run runs, and the popover that picks it.
//!
//! The chip raises the plan manager through the simulate feature's command
//! and owns no dialog of its own. Its popover picks the run mode, the open
//! test and the nominal point a plain Run runs at, each through the path the
//! Simulate pages take, and its foot makes a new test or opens the setup.
//! The tests drive it as a reader does, frame by frame, and read what it did
//! from the store.

use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_flow_tests::User;
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_simulate::workbench::surfaces::simulate::page_models::{
    ModelFileAction, apply_model_file_action,
};
use rspice_app_state::product::AnalysisInstanceId;
use rspice_app_state::state::SimulationPage;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::state::DesignDockPage;
use rspice_simulation_contract::run_set::RunMode;

/// The chip's name ends so, whatever it names.
const CHIP_TAIL: &str =
    ". Choose the run mode, the test and the nominal point that the Run button uses.";
/// The popover's foot, there while it is open.
const EDIT_SETUP: &str = "Edit setup";
const TEMPERATURE_FIELD: &str = "Nominal temperature in \u{b0}C";

/// The chip's name in the last frame, and where it was drawn.
fn chip(user: &User) -> (String, egui::Rect) {
    user.named
        .iter()
        .find(|(name, _)| name.starts_with("Test ") && name.ends_with(CHIP_TAIL))
        .map(|(name, rect)| (name.clone(), *rect))
        .unwrap_or_else(|| panic!("the toolbar draws the run chip: {:?}", user.named))
}

/// A press on the chip, which opens its popover or closes it.
fn press_chip(user: &mut User) {
    let (_, at) = chip(user);
    user.press(at.center(), egui::PointerButton::Primary);
    user.settle();
}

/// Where the last frame drew `name` in the popover: between its first
/// head's ends and under it. `None` while it is closed.
fn in_popover(user: &User, name: &str) -> Option<egui::Rect> {
    let head = user
        .named
        .iter()
        .find(|(candidate, _)| candidate == "Table columns: Run mode")?
        .1;
    user.named
        .iter()
        .filter(|(candidate, rect)| {
            candidate == name
                && rect.top() >= head.top()
                && rect.left() >= head.left() - 1.0
                && rect.right() <= head.right() + 1.0
        })
        .map(|(_, rect)| *rect)
        .next()
}

/// Where the last frame drew the one thing whose name starts with `prefix`.
fn starting(user: &User, prefix: &str) -> egui::Rect {
    let found: Vec<_> = user
        .named
        .iter()
        .filter(|(name, _)| name.starts_with(prefix))
        .collect();
    assert_eq!(found.len(), 1, "one {prefix:?}: {:?}", user.named);
    found[0].1
}

fn click_at(user: &mut User, rect: egui::Rect) {
    user.press(rect.center(), egui::PointerButton::Primary);
    user.settle();
}

/// A click on what the popover names `name`.
fn click_in_popover(user: &mut User, name: &str) {
    let rect = in_popover(user, name)
        .unwrap_or_else(|| panic!("the popover shows {name:?}: {:?}", user.named));
    click_at(user, rect);
}

fn key(user: &mut User, key: egui::Key, modifiers: egui::Modifiers) {
    user.frame(vec![egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers,
    }]);
    user.settle();
}

/// A project whose active plan, Bench, runs no analysis.
fn empty_plan() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    let setup = &mut app.state.model.sim_setup;
    setup.create_plan("Bench").expect("a second plan");
    let plan = setup.stable_analysis_plan_mut().expect("the new plan");
    let ids: Vec<AnalysisInstanceId> = plan
        .instances()
        .iter()
        .map(|instance| instance.id())
        .collect();
    for id in ids {
        plan.remove(id, Vec::new()).expect("nothing refers to it");
    }
    app
}

/// After Stop the chip speaks of the run that was stopped and how much of it
/// had finished, not of how the run before it ended.
#[test]
fn a_stopped_run_is_the_one_the_chip_names() {
    use rspice_app_state::state::{
        AnalysisResult, AnalysisType, RunEnded, SimulationRun, SimulationRunLifecycle,
    };

    let mut app = RSpiceApp::test_instance();
    let model = &mut app.state.model;
    let mut earlier = SimulationRun::new(1);
    earlier.add_analysis(AnalysisResult::new(1, AnalysisType::Ac, "AC"));
    earlier.lifecycle = SimulationRunLifecycle::Completed;
    let mut stopped = SimulationRun::new(2);
    stopped.add_analysis(AnalysisResult::new(1, AnalysisType::Ac, "AC"));
    stopped.add_analysis(AnalysisResult::failed(
        2,
        AnalysisType::Transient,
        "TRAN",
        "Simulation aborted by user".to_owned(),
    ));
    stopped.success = false;
    stopped.lifecycle = SimulationRunLifecycle::Aborted;
    model.simulation.retained.runs = vec![stopped, earlier].into();
    model.simulation.execution.ended = Some(RunEnded {
        run: 2,
        test: model.active_plan_revision(),
        project: model.workspace.content.project.revision().get(),
    });
    let mut user = User::new(app);
    user.settle();

    assert_eq!(
        user.named
            .iter()
            .filter(|(name, _)| name.starts_with("Run 2 stopped"))
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        [
            "Run 2 stopped, 1 of 2 finished \u{b7} Runs tab. Choose the run mode, the test and \
          the nominal point that the Run button uses."
        ]
    );
}

/// What the last gesture was answered with.
fn prompt(user: &User) -> String {
    let said = user.app.state.prompt_text().unwrap_or_default();
    said.trim_end_matches('\u{a0}').to_owned()
}

/// Type `text` into the reference temperature's field, then Enter.
fn type_temperature(user: &mut User, text: &str) {
    user.focus_on(TEMPERATURE_FIELD);
    user.frame(vec![
        egui::Event::Key {
            key: egui::Key::A,
            physical_key: Some(egui::Key::A),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        },
        egui::Event::Text(text.to_owned()),
    ]);
    key(user, egui::Key::Enter, egui::Modifiers::NONE);
}

/// The chip's line and the Run control name the nominal point alike: its
/// temperature, and the model section the run reads where a file has one.
/// The chip's single run says `27 °C · tt`, Run `27 °C with model section
/// tt`.
fn assert_names_reference(user: &User, temperature: &str, section: Option<&str>) {
    let (point, reference) = match section {
        Some(section) => (
            format!("{temperature} \u{b7} {section}"),
            format!("{temperature} with model section {section}"),
        ),
        None => (temperature.to_owned(), temperature.to_owned()),
    };
    let named = chip(user).0;
    assert!(
        named.contains(&format!(": Single run \u{b7} {point}.")),
        "{named}"
    );
    let run = format!("Run the test at {reference} (F5)");
    assert!(
        user.named.iter().any(|(name, _)| *name == run),
        "{run}: {:?}",
        user.named
            .iter()
            .map(|(name, _)| name)
            .filter(|name| name.starts_with("Run "))
            .collect::<Vec<_>>()
    );
}

/// The model libraries the project holds, none left.
fn without_libraries(app: &mut RSpiceApp) {
    let manager = &mut app.state.model.model_library_manager;
    let names: Vec<String> = manager
        .catalog()
        .libraries()
        .map(|library| library.name.clone())
        .collect();
    for name in names {
        manager.remove_library(&name);
    }
}

/// A library whose `.lib` sections are `tt`, `ss` and `hot_typical`, in the
/// project, so every test reads it, and read by the active test under `tt`.
fn bind_corner_library(app: &mut RSpiceApp) {
    app.state
        .model
        .model_library_manager
        .load_library_bytes(
            "foundry-corners.lib",
            b".lib tt\n.model nch NMOS (LEVEL=1 KP=1e-3)\n.endl tt\n\
              .lib ss\n.model nch NMOS (LEVEL=1 KP=8e-4)\n.endl ss\n\
              .lib hot_typical\n.model nch NMOS (LEVEL=1 KP=9e-4)\n.endl hot_typical\n"
                .to_vec(),
            None,
        )
        .expect("a sectioned library imports");
    apply_model_file_action(
        &mut crate::workbench::features::cx(app),
        ModelFileAction::SetSections {
            index: 0,
            sections: vec!["tt".to_owned()],
        },
    );
}

/// The active plan's first library read at `section`, or at none.
fn choose_section(app: &mut RSpiceApp, section: Option<&str>) {
    apply_model_file_action(
        &mut crate::workbench::features::cx(app),
        ModelFileAction::SetSections {
            index: 0,
            sections: section.map(str::to_owned).into_iter().collect(),
        },
    );
}

/// The Test section shows with the project's one test, its radio mark on.
#[test]
fn the_test_section_shows_with_one_test() {
    let mut user = User::new(RSpiceApp::test_instance());
    let name = user
        .app
        .state
        .model
        .sim_setup
        .active_plan_name()
        .to_string();
    assert_eq!(user.app.state.model.sim_setup.plan_order().len(), 1);

    press_chip(&mut user);
    assert!(
        in_popover(&user, &name).is_some(),
        "the popover lists {name:?}: {:?}",
        user.named
    );
    assert_eq!(user.ticked(&name), Some(true));
}

/// A test picked in the popover is the one Run runs, and the chip names it.
/// The reader stays where they are, the popover open on the choice.
#[test]
fn picking_another_plan_makes_it_the_one_run_runs() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    let setup = &mut app.state.model.sim_setup;
    let first = setup.stable_analysis_plan().expect("default plan").id();
    let first_name = setup.active_plan_name().to_string();
    setup.create_plan("Corner sweep").expect("a second plan");
    let mut user = User::new(app);
    assert!(
        chip(&user).0.starts_with("Test Corner sweep: "),
        "{}",
        chip(&user).0
    );

    press_chip(&mut user);
    assert_eq!(user.ticked("Corner sweep"), Some(true));
    assert_eq!(user.ticked(&first_name), Some(false));
    click_in_popover(&mut user, &first_name);

    let setup = &user.app.state.model.sim_setup;
    assert_eq!(
        setup.stable_analysis_plan().map(|plan| plan.id()).ok(),
        Some(first)
    );
    assert!(
        chip(&user).0.starts_with(&format!("Test {first_name}: ")),
        "{}",
        chip(&user).0
    );
    assert_eq!(user.app.state.workbench.workspace, Workspace::Design);
    assert!(
        in_popover(&user, EDIT_SETUP).is_some(),
        "the popover stays open"
    );
    assert_eq!(user.ticked(&first_name), Some(true));
    assert_eq!(user.ticked("Corner sweep"), Some(false));
}

/// New test in the popover's foot, from Design, makes a test and opens it
/// on Simulate, its name open for typing in the tests list.
#[test]
fn new_test_from_design_opens_it_on_simulate_to_be_named() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    let earlier = app.state.model.sim_setup.plan_order();
    let mut user = User::new(app);

    press_chip(&mut user);
    click_in_popover(&mut user, "New test");

    assert_eq!(user.app.state.workbench.workspace, Workspace::Simulate);
    let setup = &user.app.state.model.sim_setup;
    assert_eq!(setup.plan_order().len(), earlier.len() + 1);
    let open = setup
        .stable_analysis_plan()
        .map(|plan| plan.id())
        .expect("a test is open");
    assert!(!earlier.contains(&open), "the new test is the open one");
    assert!(
        in_popover(&user, EDIT_SETUP).is_none(),
        "the popover closed"
    );

    // Its name is selected in its row, so what the reader types replaces it.
    user.frame(vec![egui::Event::Text("Load step".to_owned())]);
    key(&mut user, egui::Key::Enter, egui::Modifiers::NONE);
    assert_eq!(
        user.app
            .state
            .model
            .sim_setup
            .active_plan_name()
            .to_string(),
        "Load step"
    );
}

/// In Design, Edit setup in the popover's foot opens the Setup tab beside
/// the drawing, and closes the popover.
#[test]
fn in_design_edit_setup_opens_the_setup_tab() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    app.state.workbench.design_dock_page = DesignDockPage::Inspector;
    let mut user = User::new(app);

    press_chip(&mut user);
    click_in_popover(&mut user, EDIT_SETUP);

    let workbench = &user.app.state.workbench;
    assert_eq!(workbench.workspace, Workspace::Design, "Design stays open");
    assert_eq!(workbench.design_dock_page, DesignDockPage::Setup);
    assert!(
        in_popover(&user, EDIT_SETUP).is_none(),
        "the popover closed"
    );
}

/// Outside Design, Edit setup in the popover's foot opens Simulate on the
/// Setup page last open there, and closes the popover.
#[test]
fn edit_setup_opens_simulates_setup() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Netlist);
    app.state.simulate.simulation_page = SimulationPage::Variables;
    let mut user = User::new(app);

    press_chip(&mut user);
    click_in_popover(&mut user, EDIT_SETUP);

    assert_eq!(user.app.state.workbench.workspace, Workspace::Simulate);
    assert_eq!(
        user.app.state.simulate.simulation_page,
        SimulationPage::Variables
    );
    assert!(
        in_popover(&user, EDIT_SETUP).is_none(),
        "the popover closed"
    );
}

/// A test with no analysis switched on says so on the chip, in place of
/// what Run would run.
#[test]
fn an_empty_plan_says_so_on_the_chip() {
    let user = User::new(empty_plan());
    assert!(
        chip(&user)
            .0
            .starts_with("Test Bench: No analysis included."),
        "{}",
        chip(&user).0
    );
}

/// A temperature typed into the popover is the reference the next Run runs
/// at: the solver's temperature, and what the run control and the chip say.
#[test]
fn a_temperature_typed_in_the_popover_is_the_one_the_next_run_uses() {
    let mut user = User::new(RSpiceApp::test_instance());
    press_chip(&mut user);
    type_temperature(&mut user, "85");

    let setup = &user.app.state.model.sim_setup;
    assert_eq!(setup.reference_pvt.temperature_celsius, 85.0);
    assert!(
        setup.options_block().contains("+ TEMP=85"),
        "the temperature the run states"
    );
    assert!(prompt(&user).starts_with("Nominal point changed to "));
    assert!(prompt(&user).ends_with("85 \u{b0}C."), "{}", prompt(&user));
    assert!(
        user.named.iter().any(|(name, _)| {
            name.starts_with("Run the test at ") && name.contains("85 \u{b0}C")
        }),
        "the run control runs at 85 \u{b0}C"
    );
    assert!(chip(&user).0.contains("85 \u{b0}C."), "{}", chip(&user).0);
}

/// The nominal point is a temperature: the popover's Nominal section has
/// the temperature alone, and the section a file is read at is the one
/// chosen on the test's Models page, which the chip and Run name. A file
/// with sections and none chosen names none: the run is refused until one
/// is chosen.
#[test]
fn the_nominal_point_reads_the_section_the_test_chooses() {
    let mut app = RSpiceApp::test_instance();
    without_libraries(&mut app);
    let mut user = User::new(app);
    assert_names_reference(&user, "27 \u{b0}C", None);
    press_chip(&mut user);
    assert!(in_popover(&user, TEMPERATURE_FIELD).is_some());
    assert!(
        in_popover(&user, "Table columns: Nominal").is_some(),
        "the Nominal head stands over the temperature alone: {:?}",
        user.named
    );
    press_chip(&mut user);

    bind_corner_library(&mut user.app);
    user.settle();
    assert_names_reference(&user, "27 \u{b0}C", Some("tt"));

    choose_section(&mut user.app, Some("ss"));
    user.settle();
    assert_names_reference(&user, "27 \u{b0}C", Some("ss"));
    assert_eq!(
        user.app
            .state
            .model
            .sim_setup
            .reference_pvt
            .temperature_celsius,
        27.0
    );

    choose_section(&mut user.app, None);
    user.settle();
    assert_names_reference(&user, "27 \u{b0}C", None);
}

/// A temperature the reference refuses, or words that are none, leave the
/// reference as it was and say why.
#[test]
fn a_refused_temperature_leaves_the_reference_as_it_was() {
    let mut user = User::new(RSpiceApp::test_instance());
    let before = user.app.state.model.sim_setup.reference_pvt;
    press_chip(&mut user);

    type_temperature(&mut user, "-300");
    assert_eq!(user.app.state.model.sim_setup.reference_pvt, before);
    assert!(
        prompt(&user).starts_with("Nominal point was not changed: ")
            && prompt(&user).contains("absolute zero"),
        "{}",
        prompt(&user)
    );

    type_temperature(&mut user, "warm");
    assert_eq!(user.app.state.model.sim_setup.reference_pvt, before);
    assert!(
        prompt(&user).contains("'warm' is not a number"),
        "{}",
        prompt(&user)
    );
}

/// Kelvin and Fahrenheit are converted, and nothing is simulated at absolute
/// zero.
#[test]
fn a_nominal_temperature_is_read_in_the_unit_it_is_typed_in() {
    let mut user = User::new(RSpiceApp::test_instance());
    press_chip(&mut user);
    let celsius = |user: &User| {
        user.app
            .state
            .model
            .sim_setup
            .reference_pvt
            .temperature_celsius
    };
    type_temperature(&mut user, "300 K");
    assert!((celsius(&user) - 26.85).abs() < 1e-9, "{}", celsius(&user));
    type_temperature(&mut user, "77 F");
    assert!((celsius(&user) - 25.0).abs() < 1e-9, "{}", celsius(&user));
    type_temperature(&mut user, "0 K");
    assert!((celsius(&user) - 25.0).abs() < 1e-9, "{}", celsius(&user));
    assert!(
        prompt(&user).contains("above absolute zero"),
        "{}",
        prompt(&user)
    );
}

/// The run mode Run uses, as the store holds it.
fn run_mode(user: &User) -> RunMode {
    user.app.state.model.sim_setup.run_set.mode
}

/// A press on a mode's row in the popover makes Run use that mode, and the
/// chip's line names it; the arrows and Enter choose as a press does, and
/// the palette's command as well. The popover stays open on the choice.
#[test]
fn choosing_a_mode_in_the_popover_makes_run_use_it() {
    let mut user = User::new(RSpiceApp::test_instance());
    assert_eq!(run_mode(&user), RunMode::SweepsAndCorners);
    press_chip(&mut user);
    user.expect("Corners & sweeps: single run");

    let monte_carlo = starting(&user, "Monte Carlo: ");
    click_at(&mut user, monte_carlo);
    assert_eq!(run_mode(&user), RunMode::MonteCarlo);
    assert!(
        chip(&user).0.contains(": Monte Carlo \u{b7} "),
        "{}",
        chip(&user).0
    );
    assert!(
        in_popover(&user, EDIT_SETUP).is_some(),
        "the popover stays open"
    );

    key(&mut user, egui::Key::ArrowDown, egui::Modifiers::NONE);
    key(&mut user, egui::Key::Enter, egui::Modifiers::NONE);
    assert_eq!(run_mode(&user), RunMode::Optimization);
    key(&mut user, egui::Key::ArrowUp, egui::Modifiers::NONE);
    key(&mut user, egui::Key::ArrowUp, egui::Modifiers::NONE);
    key(&mut user, egui::Key::Enter, egui::Modifiers::NONE);
    assert_eq!(run_mode(&user), RunMode::SweepsAndCorners);

    user.app
        .execute_command_key(SimulateCommand::RunMode(RunMode::MonteCarlo).key());
    user.settle();
    assert_eq!(run_mode(&user), RunMode::MonteCarlo);
}

/// An optimization with no goal will not run: its row says so, and Run
/// refuses it in the same words before anything is prepared.
#[test]
fn run_refuses_a_mode_that_is_not_ready_with_its_rows_reason() {
    let mut app = RSpiceApp::test_instance();
    app.state.model.sim_setup.run_set.mode = RunMode::Optimization;
    app.state.model.sim_setup.run_set.optimization.goals.clear();
    let mut user = User::new(app);
    assert!(
        chip(&user)
            .0
            .contains(": Optimization \u{b7} no goals set."),
        "{}",
        chip(&user).0
    );
    press_chip(&mut user);
    user.expect("Optimization: No goals set");
    press_chip(&mut user);

    let runs = user.app.state.model.simulation.retained.runs.len();
    user.app.execute_command_key(SimulateCommand::Run.key());
    user.settle();
    assert_eq!(prompt(&user), "Optimization will not run: no goals set.");
    assert_eq!(
        user.app.state.model.simulation.execution.status,
        "Run blocked"
    );
    assert_eq!(
        user.app.state.model.simulation.retained.runs.len(),
        runs,
        "nothing ran"
    );
}

/// A press on why a mode will not run opens the page that fixes it, and a
/// mode row's menu opens its page; both close the popover.
#[test]
fn the_mode_rows_open_their_setup_pages() {
    let mut app = RSpiceApp::test_instance();
    app.state.model.sim_setup.run_set.optimization.goals.clear();
    let mut user = User::new(app);

    press_chip(&mut user);
    let reason = user.expect("Open Optimization at its goals");
    click_at(&mut user, reason);
    assert_eq!(user.app.state.workbench.workspace, Workspace::Simulate);
    assert_eq!(
        user.app.state.simulate.simulation_page,
        SimulationPage::Optimization
    );
    assert_eq!(
        run_mode(&user),
        RunMode::SweepsAndCorners,
        "opening a page chooses nothing"
    );
    assert!(in_popover(&user, EDIT_SETUP).is_none());

    press_chip(&mut user);
    let row = starting(&user, "Monte Carlo: ");
    user.press(row.center(), egui::PointerButton::Secondary);
    user.settle();
    let open = user.expect("Open Monte Carlo setup");
    click_at(&mut user, open);
    assert_eq!(
        user.app.state.simulate.simulation_page,
        SimulationPage::MonteCarlo
    );
    assert_eq!(run_mode(&user), RunMode::SweepsAndCorners);
    assert!(in_popover(&user, EDIT_SETUP).is_none());
}

/// Paired rows of different lengths make no points: the chip and the
/// Corners & sweeps row say why in the run set's own short words, not a
/// count.
#[test]
fn corners_that_make_no_points_say_why_instead_of_a_count() {
    use rspice_simulation_contract::run_set::{
        AxisTarget, RunSetCompositionMode, RunSetDimension, RunSetDimensionKind,
    };
    let mut app = RSpiceApp::test_instance();
    let file = app
        .state
        .model
        .model_library_manager
        .load_library_bytes(
            "corners.lib",
            b".lib SS\n.model dx d(is=1e-16)\n.endl SS\n.lib TT\n.model dx d(is=1e-14)\n.endl TT\n"
                .to_vec(),
            None,
        )
        .expect("the corner file loads");
    let run_set = &mut app.state.model.sim_setup.run_set;
    for dimension in &mut run_set.dimensions {
        dimension.enabled = false;
    }
    run_set.composition.mode = RunSetCompositionMode::Zipped;
    run_set.dimensions.push(RunSetDimension::new(
        "paired-temperature",
        RunSetDimensionKind::Temperature,
        &["-40", "27", "125"],
    ));
    let mut sections = RunSetDimension::new(
        "paired-sections",
        RunSetDimensionKind::ModelSection,
        &["SS", "TT"],
    );
    sections.target = AxisTarget::ModelFile {
        file: Some(file.clone()),
    };
    sections.name = file;
    run_set.dimensions.push(sections);
    let mut user = User::new(app);
    assert!(
        chip(&user)
            .0
            .contains(": Corners & sweeps \u{b7} paired rows don't match."),
        "{}",
        chip(&user).0
    );
    press_chip(&mut user);
    user.expect("Corners & sweeps: Paired rows don't match");
}
