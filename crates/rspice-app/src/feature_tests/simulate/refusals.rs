//! Where Simulate says why it refuses: a control greyed with its reason
//! before the press, and a notice for a failure found only after acting.
//! Each driven through the whole application.

use egui::accesskit::Role;

use crate::feature_tests::replay::{Control, Replay};
use crate::workbench::RSpiceApp;
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_state::state::SimulationPage;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::CommandAvailability;
use rspice_simulation_contract::run_set::RunMode;

/// The application in Simulate on `page`, its frames settled.
fn simulate(mut app: RSpiceApp, page: SimulationPage) -> Replay {
    app.state.workbench.activate(Workspace::Simulate);
    app.state.simulate.simulation_page = page;
    let mut replay = Replay::of(app).sized(egui::vec2(1600.0, 1000.0));
    replay.frames(Vec::new());
    replay
}

fn prompt(replay: &Replay) -> String {
    replay
        .app
        .state
        .prompt_text()
        .unwrap_or_default()
        .trim_end_matches('\u{a0}')
        .to_owned()
}

/// Whether a control of the frame says `text`, as its name or its words.
fn says(controls: &[Control], text: &str) -> bool {
    controls
        .iter()
        .any(|control| control.label == text || control.value == text)
}

fn button<'a>(controls: &'a [Control], label: &str) -> &'a Control {
    controls
        .iter()
        .find(|control| control.role == Role::Button && control.label == label)
        .unwrap_or_else(|| {
            let buttons: Vec<&str> = controls
                .iter()
                .filter(|control| control.role == Role::Button)
                .map(|control| control.label.as_str())
                .collect();
            panic!("no button {label:?}: {buttons:?}")
        })
}

/// While the test has no output for a goal to read, Add goal is greyed with
/// why; pressed, it says so and adds nothing.
#[test]
fn add_goal_is_greyed_with_its_reason_while_the_test_has_no_output() {
    let mut app = RSpiceApp::test_instance();
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the test instance has a test open")
        .id();
    app.state
        .model
        .workspace
        .content
        .plan_data_mut(plan)
        .expect("the open test has its data")
        .saved_outputs
        .clear();
    let mut replay = simulate(app, SimulationPage::Optimization);
    let goals = replay
        .app
        .state
        .model
        .sim_setup
        .run_set
        .optimization
        .goals
        .len();

    let reason = "Add an output on the Outputs page first.";
    let controls = replay.frames(Vec::new());
    let add = button(&controls, "Add goal").center;
    assert!(
        !says(&controls, reason),
        "the reason waits for the pointer or a press"
    );
    replay.frames(vec![egui::Event::PointerMoved(add)]);
    replay.frames(Vec::new());
    let hovered = replay.frames(Vec::new());
    assert!(
        says(&hovered, reason),
        "the greyed button's hover says why it is greyed"
    );

    replay.click("Add goal", Role::Button);
    assert_eq!(prompt(&replay), reason);
    assert_eq!(
        replay
            .app
            .state
            .model
            .sim_setup
            .run_set
            .optimization
            .goals
            .len(),
        goals,
        "a greyed Add goal adds nothing"
    );
}

/// Run is greyed in the words the run chip says a run mode that will not run
/// in, and its key still reaches the refusal, which says the same.
#[test]
fn run_is_greyed_in_the_words_of_a_run_mode_that_will_not_run() {
    let mut app = RSpiceApp::test_instance();
    app.state.model.sim_setup.run_set.mode = RunMode::Optimization;
    app.state.model.sim_setup.run_set.optimization.goals.clear();

    let reason = "Optimization will not run: no goals set.";
    assert_eq!(
        app.command_availability(SimulateCommand::Run.key()),
        CommandAvailability::Disabled(reason)
    );
    assert!(
        app.command_key_answers(SimulateCommand::Run.key()),
        "the greyed Run's key still answers"
    );
    app.execute_command_key(SimulateCommand::Run.key());
    assert_eq!(app.state.prompt_text().map(str::trim), Some(reason));
}

/// A run set sheet that does not read raises one failure notice, titled for
/// what did not happen and saying why, and changes nothing.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_run_set_sheet_that_does_not_read_raises_one_notice() {
    use rspice_app_services::io::file_exchange::{ScriptedChoice, script_next_choice};

    let directory =
        std::env::temp_dir().join(format!("rspice-run-set-import-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).expect("the scratch directory is made");
    let sheet = directory.join("corners.csv");
    std::fs::write(&sheet, "not,a,run,set\r\n").expect("the sheet is written");

    let mut replay = simulate(RSpiceApp::test_instance(), SimulationPage::RunSet);
    let before = replay.app.state.model.sim_setup.run_set.clone();
    replay.app.state.workbench.toasts = Default::default();

    script_next_choice(ScriptedChoice::Chose(sheet));
    replay.click("Import\u{2026}", Role::Button);
    replay.frames(Vec::new());
    let ctx = replay.ctx().clone();
    replay.app.state.drain_notices(&ctx);
    std::fs::remove_dir_all(&directory).ok();

    let toasts = replay.app.state.workbench.toasts.queued();
    assert_eq!(toasts.len(), 1, "one notice for one import");
    assert_eq!(toasts[0].title(), "Rows and corners not imported");
    assert_eq!(
        replay.app.state.model.sim_setup.run_set, before,
        "nothing was imported"
    );
}

/// A name the plan refuses stays in the row's field with why beside it, and
/// the field keeps the keyboard to change it: the analysis keeps its name
/// until a name holds.
#[test]
fn a_refused_name_stays_in_its_field_with_the_reason() {
    use egui::{Key, Modifiers};
    use rspice_app_state::simulation::plan::AnalysisKind;

    let mut app = RSpiceApp::test_instance();
    {
        let plan = app
            .state
            .model
            .sim_setup
            .stable_analysis_plan_mut()
            .expect("the test instance has a stable plan");
        while plan.instances().len() < 2 {
            plan.insert(AnalysisKind::Transient)
                .expect("a transient inserts");
        }
        let second = plan.instances()[1].id();
        plan.set_instance_name(second, "Second row")
            .expect("the second row takes a name");
    }
    let name = |app: &RSpiceApp, row: usize| {
        let plan = app
            .state
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("plan");
        plan.instances()[row].display_name().to_owned()
    };
    let taken = name(&app, 0);
    let reason = format!("Another analysis is already called \"{taken}\"; choose another name.");
    let mut replay = simulate(app, SimulationPage::Analyses);

    let row = replay
        .frames(Vec::new())
        .into_iter()
        .find(|control| control.label.starts_with("Analysis: Second row,"))
        .expect("the second row")
        .center;
    replay.press_at(row);
    replay.key(Key::F2, Modifiers::NONE);
    replay.key(Key::A, Modifiers::COMMAND);
    replay.type_text(&taken);
    let refused = replay.key(Key::Enter, Modifiers::NONE);
    assert_eq!(
        name(&replay.app, 1),
        "Second row",
        "the refused name is not taken"
    );
    let field = refused
        .iter()
        .find(|control| control.label == "Analysis" && control.value == taken)
        .expect("the field keeps the refused name")
        .rect;
    // The Console keeps the reason; the line under the row goes with it.
    let under_the_row = |controls: &[Control]| {
        controls.iter().any(|control| {
            control.label == reason && (control.rect.top() - field.bottom()).abs() < field.height()
        })
    };
    assert!(under_the_row(&refused), "the line under the row says why");

    // The field kept the keyboard: what is typed now follows the name.
    replay.key(Key::End, Modifiers::NONE);
    replay.type_text(" 2");
    let held = replay.key(Key::Enter, Modifiers::NONE);
    assert_eq!(name(&replay.app, 1), format!("{taken} 2"));
    assert!(!under_the_row(&held), "a name that holds says nothing");
}
