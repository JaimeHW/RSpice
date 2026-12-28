//! A greyed control pressed says why in a notice, the sentence its
//! hover gives, so the reason never lives only under a hovering pointer: the
//! run menu's entries, Stop, the run chip, the Runs tab's bar and every
//! greyed button of a page's bar.

use egui::accesskit::Role;

use crate::feature_tests::replay::{Control, Replay};
use crate::workbench::RSpiceApp;
use rspice_app_state::workbench::workspace::Workspace;

/// The application in Simulate, its frames settled.
fn simulate(mut app: RSpiceApp) -> Replay {
    app.state.workbench.activate(Workspace::Simulate);
    let mut replay = Replay::of(app);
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

fn named<'a>(controls: &'a [Control], label: &str) -> &'a Control {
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

/// With nothing running, the run menu's Stop is greyed; pressed, it says why
/// and stops nothing.
#[test]
fn a_greyed_run_menu_entry_pressed_says_why() {
    let mut replay = simulate(RSpiceApp::test_instance());
    let menu = replay.click("More run commands", Role::Button);
    let stop = named(&menu, "Stop");
    assert_eq!(
        stop.description, "no simulation is running",
        "the greyed entry carries its reason"
    );

    replay.click("Stop", Role::Button);

    assert_eq!(prompt(&replay), "No simulation is running.");
}

/// With no test open the run chip is greyed; pressed, it says why and opens
/// nothing.
#[test]
fn the_greyed_run_chip_pressed_says_why() {
    let mut app = RSpiceApp::test_instance();
    app.state.model.sim_setup.analysis_plan = None;
    let mut replay = simulate(app);
    let chip = replay
        .frames(Vec::new())
        .into_iter()
        .find(|control| control.role == Role::Button && control.label.starts_with("Test "))
        .expect("the toolbar draws the run chip");

    replay.click(&chip.label, Role::Button);

    assert_eq!(prompt(&replay), "No test is open.");
}

/// While the run Run started is held on the memory question, Run is greyed,
/// and pressed it names that question, not a start still under way.
#[test]
fn a_run_held_for_memory_greys_run_and_names_the_question() {
    use rspice_simulation::execution::run_memory::{MachineMemory, MemoryUse, MemoryWarning};

    let mut app = RSpiceApp::test_instance();
    app.state.runs.preflight.held_for_memory = Some(MemoryWarning {
        held: MemoryUse::Devices(2_400_000),
        needed_bytes: 48 << 30,
        memory: MachineMemory {
            installed_bytes: 32 << 30,
            free_bytes: 12 << 30,
        },
    });
    let mut replay = simulate(app);
    let run = replay
        .frames(Vec::new())
        .into_iter()
        .find(|control| control.role == Role::Button && control.label.starts_with("Run the test"))
        .expect("the toolbar draws Run");

    replay.click(&run.label, Role::Button);

    assert_eq!(
        prompt(&replay),
        "Run is waiting for your answer to the memory warning: choose Run anyway or Stop."
    );
}

/// A page's greyed bar button pressed says why in a notice: Sweep…
/// with no variable selected.
#[test]
fn a_greyed_bar_button_pressed_says_why() {
    let mut app = RSpiceApp::test_instance();
    app.state.simulate.simulation_page = rspice_app_state::state::SimulationPage::Variables;
    let mut replay = simulate(app);
    replay.app.state.workbench.prompt = None;

    replay.click("Sweep\u{2026}", Role::Button);

    assert_eq!(prompt(&replay), "Select a variable of this test first.");
}
