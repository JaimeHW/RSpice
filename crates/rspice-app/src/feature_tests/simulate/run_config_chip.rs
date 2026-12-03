//! The toolbar's run chip: what Run runs, and the popover that picks it.
//!
//! The chip raises the plan manager through the simulate feature's command
//! and owns no dialog of its own. Its popover picks the run mode, the active
//! plan, which of its analyses Run includes, and the nominal point a plain
//! Run runs at, each through the path the Simulate pages take. The tests drive it as a reader
//! does, frame by frame, and read what it did from the store.

use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_flow_tests::User;
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_simulate::workbench::surfaces::simulate::page_models::{
    ModelBindingAction, apply_model_binding_action,
};
use rspice_app_state::product::{AnalysisInstanceId, ProcessCorner};
use rspice_app_state::state::SimulationPage;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::state::DesignDockPage;
use rspice_simulation_contract::analysis_kind::AnalysisKind;
use rspice_simulation_contract::run_set::RunMode;

/// The chip's name ends so, whatever it names.
const CHIP_TAIL: &str =
    "; choose the run mode, the test, the analyses and the nominal point Run runs";
const TRANSIENT: &str = "Transient";
const TEMPERATURE_FIELD: &str = "Nominal temperature in \u{b0}C";
const PROCESS_FIELD: &str = "Nominal process";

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
/// head's ends and under it. `None` while it is closed. The navigator's own
/// Add analysis… and the Analyses page's stand elsewhere.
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

/// Each analysis of the active plan: its identity, what it is, and whether
/// Run includes it.
fn analyses(app: &RSpiceApp) -> Vec<(AnalysisInstanceId, String, bool)> {
    app.state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("an active plan")
        .instances()
        .iter()
        .map(|instance| {
            (
                instance.id(),
                format!("{:?}", instance.draft()),
                instance.enabled(),
            )
        })
        .collect()
}

/// A plan of three analyses: the 1 ms transient, then an AC sweep and the
/// operating point it linearises about.
fn three_analyses() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("the default plan");
    plan.insert(AnalysisKind::OperatingPoint)
        .expect("an operating point");
    plan.insert(AnalysisKind::Ac).expect("an AC sweep");
    app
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

/// The prompt the status line holds.
fn prompt(user: &User) -> String {
    user.app
        .state
        .workbench
        .prompt
        .as_ref()
        .map(|prompt| prompt.text.trim_end_matches('\u{a0}').to_owned())
        .unwrap_or_default()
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

/// The chip's line and the Run control name the nominal point alike, Run
/// as `reference`, `TT · 27 °C`, and the chip's single run as
/// `27 °C TT`: the process only where the nominal offers one.
fn assert_names_reference(user: &User, reference: &str) {
    let point = match reference.split_once(" \u{b7} ") {
        Some((process, temperature)) => format!("{temperature} {process}"),
        None => reference.to_owned(),
    };
    let named = chip(user).0;
    assert!(
        named.contains(&format!(", Single run \u{b7} {point};")),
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

/// The sections the Process select lists, in its order, read from its list
/// opened and closed again.
fn process_sections(user: &mut User) -> Vec<String> {
    let select = in_popover(user, PROCESS_FIELD).expect("the popover offers the process");
    click_at(user, select);
    // The list drops from the select's foot, its rows inset by its frame.
    let under = |rect: &egui::Rect| {
        rect.top() >= select.bottom() - 1.0 && (rect.left() - select.left()).abs() <= 16.0
    };
    let mut listed: Vec<(f32, String)> = user
        .named
        .iter()
        .filter(|(name, rect)| {
            under(rect) && ["FF", "FS", "TT", "SF", "SS"].contains(&name.as_str())
        })
        .map(|(name, rect)| (rect.top(), name.clone()))
        .collect();
    assert!(
        !listed.is_empty(),
        "the select lists the sections: {:?}",
        user.named
    );
    listed.sort_by(|a, b| a.0.total_cmp(&b.0));
    click_at(user, select);
    listed.into_iter().map(|(_, name)| name).collect()
}

/// Pick `section` in the Process select: open its list, press the section.
fn pick_process(user: &mut User, section: &str) {
    let select = in_popover(user, PROCESS_FIELD).expect("the popover offers the process");
    click_at(user, select);
    let option = user
        .named
        .iter()
        .find(|(name, rect)| {
            name == section
                && rect.top() >= select.bottom() - 1.0
                && (rect.left() - select.left()).abs() <= 16.0
        })
        .map(|(_, rect)| *rect)
        .unwrap_or_else(|| panic!("the list offers {section}: {:?}", user.named));
    click_at(user, option);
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

/// A library whose `.lib` sections are the typical and slow corners and one
/// whose name is none of the five a reference can name, bound to the active
/// plan as the Models page binds it: at the section it pins, typical.
fn bind_corner_library(app: &mut RSpiceApp) {
    let name = app
        .state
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
    apply_model_binding_action(
        &mut crate::workbench::features::cx(app),
        ModelBindingAction::Attach(name),
    );
}

/// The active plan's first library left to the reference process, as the
/// Models page's Automatic choice leaves it.
fn follow_the_reference(app: &mut RSpiceApp) {
    apply_model_binding_action(
        &mut crate::workbench::features::cx(app),
        ModelBindingAction::SetCorner {
            index: 0,
            corner: None,
        },
    );
}

/// A plan picked in the popover is the one Run runs, and the chip names it.
#[test]
fn picking_another_plan_makes_it_the_one_run_runs() {
    let mut app = RSpiceApp::test_instance();
    let setup = &mut app.state.model.sim_setup;
    let first = setup.stable_analysis_plan().expect("default plan").id();
    let first_name = setup.active_plan_name().to_string();
    setup.create_plan("Corner sweep").expect("a second plan");
    let mut user = User::new(app);
    assert!(
        chip(&user).0.starts_with("Test Corner sweep, "),
        "{}",
        chip(&user).0
    );

    press_chip(&mut user);
    user.expect("Test: Corner sweep, Active");
    click_in_popover(&mut user, &format!("Test: {first_name}"));

    let setup = &user.app.state.model.sim_setup;
    assert_eq!(
        setup.stable_analysis_plan().map(|plan| plan.id()).ok(),
        Some(first)
    );
    assert!(
        chip(&user).0.starts_with(&format!("Test {first_name}, ")),
        "{}",
        chip(&user).0
    );
    user.expect(&format!("Test: {first_name}, Active"));
    user.expect("Test: Corner sweep");
}

/// Unticking an analysis leaves it in the plan, disabled, and Run leaves it
/// out; ticking it again puts it back as it was. Its settings never move.
#[test]
fn unticking_an_analysis_keeps_it_in_the_plan_and_out_of_the_run() {
    let mut user = User::new(three_analyses());
    let before = analyses(&user.app);
    let transient = before[0].0;

    press_chip(&mut user);
    assert_eq!(user.ticked(TRANSIENT), Some(true));
    click_in_popover(&mut user, TRANSIENT);

    let after = analyses(&user.app);
    assert_eq!(after.len(), before.len(), "the plan still holds it");
    for ((id, draft, enabled), (was_id, was_draft, was_enabled)) in after.iter().zip(&before) {
        assert_eq!(id, was_id);
        assert_eq!(draft, was_draft, "settings untouched");
        assert_eq!(*enabled, *was_enabled && *id != transient);
    }
    assert!(
        !user
            .app
            .state
            .model
            .sim_setup
            .enabled_analysis_instances()
            .any(|instance| instance.id() == transient),
        "Run leaves it out"
    );
    assert_eq!(user.ticked(TRANSIENT), Some(false));

    click_in_popover(&mut user, TRANSIENT);
    assert_eq!(analyses(&user.app), before);
    assert_eq!(user.ticked(TRANSIENT), Some(true));
}

/// Outside Design, a click on an analysis row's words opens it on
/// Simulate › Analyses, selected there, and closes the popover.
#[test]
fn a_rows_words_open_the_analysis_on_the_analyses_page() {
    let mut app = three_analyses();
    app.state.workbench.activate(Workspace::Simulate);
    app.state.simulate.simulation_page = SimulationPage::Outputs;
    let ac = analyses(&app)
        .into_iter()
        .find(|(_, draft, _)| draft.starts_with("Ac("))
        .expect("the sweep")
        .0;
    let mut user = User::new(app);

    press_chip(&mut user);
    let row = starting(&user, "Analysis: AC");
    click_at(&mut user, row);

    let app = &user.app;
    assert_eq!(app.state.workbench.workspace, Workspace::Simulate);
    assert_eq!(app.state.simulate.simulation_page, SimulationPage::Analyses);
    assert_eq!(app.state.simulate.active_analysis_instance, Some(ac));
    assert!(
        in_popover(&user, "Add analysis\u{2026}").is_none(),
        "the popover closed"
    );
}

/// In Design, a click on an analysis row's words opens its fields on the
/// Setup tab beside the drawing, and Edit setup opens the tab.
#[test]
fn in_design_the_popup_opens_the_setup_tab() {
    let mut app = three_analyses();
    app.state.workbench.activate(Workspace::Design);
    let mut user = User::new(app);

    press_chip(&mut user);
    let row = starting(&user, "Analysis: AC");
    click_at(&mut user, row);

    let workbench = &user.app.state.workbench;
    assert_eq!(workbench.workspace, Workspace::Design, "Design stays open");
    assert_eq!(workbench.design_dock_page, DesignDockPage::Setup);
    assert!(
        in_popover(&user, "Add analysis\u{2026}").is_none(),
        "the popover closed"
    );
    assert!(
        user.find("All AC options\u{2026}").is_some(),
        "the sweep's fields are open on the tab: {:?}",
        user.named
    );

    user.app.state.workbench.design_dock_page = DesignDockPage::Inspector;
    user.settle();
    press_chip(&mut user);
    click_in_popover(&mut user, "Edit setup");

    assert_eq!(
        user.app.state.workbench.design_dock_page,
        DesignDockPage::Setup
    );
    assert!(
        in_popover(&user, "Edit setup").is_none(),
        "the popover closed"
    );
}

/// Outside Design, Edit setup in the popover's foot opens Simulate on the
/// Setup page last open there, and closes the popover.
#[test]
fn edit_setup_opens_simulates_setup() {
    let mut app = three_analyses();
    app.state.workbench.activate(Workspace::Netlist);
    app.state.simulate.simulation_page = SimulationPage::Variables;
    let mut user = User::new(app);

    press_chip(&mut user);
    click_in_popover(&mut user, "Edit setup");

    assert_eq!(user.app.state.workbench.workspace, Workspace::Simulate);
    assert_eq!(
        user.app.state.simulate.simulation_page,
        SimulationPage::Variables
    );
    assert!(
        in_popover(&user, "Edit setup").is_none(),
        "the popover closed"
    );
}

/// A plan with no analysis opens its popover on one line saying so, and
/// Add analysis… there opens the analysis catalogue.
#[test]
fn an_empty_plan_says_so_and_adds_from_the_catalogue() {
    let mut user = User::new(empty_plan());
    assert!(
        chip(&user)
            .0
            .starts_with("Test Bench, No analysis included;"),
        "{}",
        chip(&user).0
    );

    press_chip(&mut user);
    assert!(in_popover(&user, "This test runs no analysis.").is_some());
    let add = in_popover(&user, "Add analysis\u{2026}").expect("the popover offers Add analysis…");
    click_at(&mut user, add);

    assert!(user.app.state.model.sim_setup.session.palette_open);
    assert!(in_popover(&user, "This test runs no analysis.").is_none());
}

/// Nothing the popover answers replaces an analysis or removes one: every
/// key its list takes, on every row, and every tick box, twice.
#[test]
fn no_popover_path_replaces_or_removes_an_analysis() {
    let mut user = User::new(three_analyses());
    let before = analyses(&user.app);

    press_chip(&mut user);
    // The popover opens on the run mode; Tab takes the keyboard on to the
    // analyses.
    key(&mut user, egui::Key::Tab, egui::Modifiers::NONE);
    for _ in 0..before.len() {
        for pressed in [
            egui::Key::Space,
            egui::Key::Space,
            egui::Key::Delete,
            egui::Key::Backspace,
            egui::Key::F2,
        ] {
            key(&mut user, pressed, egui::Modifiers::NONE);
        }
        key(&mut user, egui::Key::ArrowDown, egui::Modifiers::NONE);
    }
    for name in [TRANSIENT, "Operating point", "AC"] {
        click_in_popover(&mut user, name);
        click_in_popover(&mut user, name);
    }
    key(&mut user, egui::Key::Enter, egui::Modifiers::NONE);

    assert_eq!(analyses(&user.app), before);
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
    assert!(chip(&user).0.contains("85 \u{b0}C;"), "{}", chip(&user).0);
}

/// The process shows only where it changes what the run binds: over a
/// library the plan leaves to the reference process, and then it offers the
/// corners that library defines that a reference can name. A library pinned
/// to a section binds that section at every process.
#[test]
fn the_process_shows_only_where_it_changes_what_the_run_binds() {
    let mut app = RSpiceApp::test_instance();
    without_libraries(&mut app);
    let mut user = User::new(app);
    assert_names_reference(&user, "27 \u{b0}C");
    press_chip(&mut user);
    assert!(in_popover(&user, TEMPERATURE_FIELD).is_some());
    assert!(
        in_popover(&user, PROCESS_FIELD).is_none(),
        "no process to pick"
    );
    press_chip(&mut user);

    bind_corner_library(&mut user.app);
    user.settle();
    assert_names_reference(&user, "27 \u{b0}C");

    follow_the_reference(&mut user.app);
    user.settle();
    assert_names_reference(&user, "TT \u{b7} 27 \u{b0}C");
    press_chip(&mut user);
    assert_eq!(process_sections(&mut user), ["TT", "SS"]);
    pick_process(&mut user, "SS");

    let reference = user.app.state.model.sim_setup.reference_pvt;
    assert_eq!(reference.process, ProcessCorner::SS);
    assert_eq!(reference.temperature_celsius, 27.0);
    assert_names_reference(&user, "SS \u{b7} 27 \u{b0}C");
}

/// A PDK whose model sources are contracted by process makes the process a
/// choice with no library corner anywhere: the run binds the PDK's sources
/// for the process the reference names.
#[test]
fn a_pdk_that_binds_by_process_shows_the_process_without_library_corners() {
    let mut app = RSpiceApp::test_instance();
    without_libraries(&mut app);
    app.state.model.provision_test_project_technology_contract();
    assert!(
        app.state
            .model
            .model_library_manager
            .catalog()
            .libraries()
            .all(|library| library.corners.is_empty())
    );
    let mut user = User::new(app);

    assert_names_reference(&user, "TT \u{b7} 27 \u{b0}C");
    press_chip(&mut user);
    assert_eq!(process_sections(&mut user), ["FF", "FS", "TT", "SF", "SS"]);
    pick_process(&mut user, "FF");
    assert_eq!(
        user.app.state.model.sim_setup.reference_pvt.process,
        ProcessCorner::FF
    );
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
        prompt(&user).contains("is not a temperature"),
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
        chip(&user).0.contains(", Monte Carlo \u{b7} "),
        "{}",
        chip(&user).0
    );
    assert!(
        in_popover(&user, "Add analysis\u{2026}").is_some(),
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
            .contains(", Optimization \u{b7} no goals set;"),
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
    assert!(in_popover(&user, "Add analysis\u{2026}").is_none());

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
    assert!(in_popover(&user, "Add analysis\u{2026}").is_none());
}

/// Paired rows of different lengths make no points: the chip and the
/// Corners & sweeps row say why in the run set's own words, not a count.
#[test]
fn corners_that_make_no_points_say_why_instead_of_a_count() {
    use rspice_simulation_contract::run_set::{
        RunSetCompositionMode, RunSetDimension, RunSetDimensionKind,
    };
    let mut app = RSpiceApp::test_instance();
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
    run_set.dimensions.push(RunSetDimension::new(
        "paired-process",
        RunSetDimensionKind::ProcessSection,
        &["SS", "TT"],
    ));
    let mut user = User::new(app);
    assert!(
        chip(&user)
            .0
            .contains(", Corners & sweeps \u{b7} paired rows need the same number of values;"),
        "{}",
        chip(&user).0
    );
    press_chip(&mut user);
    user.expect("Corners & sweeps: Paired rows need the same number of values");
}
