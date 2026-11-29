//! Design's Setup tab, in whole frames of the application: the active
//! test's transient opened beside the drawing from the Run popup, its stop
//! time typed there under the Analyses page's commit rule, and Run pressed
//! without leaving Design.

use egui::accesskit::Role;
use egui::{Key, Modifiers};
use rspice_app_runs::simulation::controller::SimulationController;
use rspice_app_state::simulation::plan::AnalysisDraft;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_app_workbench::workbench::state::DesignDockPage;

use super::commit_rule::{
    PLANNED_STOP, analyses_page, field_and_focus, planned_stop, press_run_control, ran_to,
    run_to_its_end, type_into,
};
use crate::feature_tests::replay::{Replay, only};
use crate::workbench::RSpiceApp;

/// The commit rule's circuit and plan, in Design with the Inspector tab
/// showing, as a reader arrives at the drawing.
fn design() -> Replay {
    let mut replay = analyses_page();
    let workbench = &mut replay.app.state.workbench;
    workbench.activate(Workspace::Design);
    workbench.design_dock_page = DesignDockPage::Inspector;
    replay.frames(Vec::new());
    replay
}

/// The Run control's popup opened and its transient's row pressed.
fn open_transient_from_the_run_popup(replay: &mut Replay) {
    let chip = replay
        .frames(Vec::new())
        .into_iter()
        .find(|control| control.label.starts_with("Test ") && control.role == Role::Button)
        .unwrap_or_else(|| panic!("the toolbar draws the run chip"));
    replay.click(&chip.label, chip.role);
    let row = replay
        .frames(Vec::new())
        .into_iter()
        .find(|control| control.label.starts_with("Analysis: Transient"))
        .unwrap_or_else(|| panic!("the popup lists the transient"));
    replay.click(&row.label, row.role);
}

/// The `.tran` card the deck writes for the plan's transient.
fn transient_card(app: &RSpiceApp) -> String {
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the plan resolves");
    let draft = plan
        .instances()
        .iter()
        .map(|instance| instance.draft())
        .find(|draft| matches!(draft, AnalysisDraft::Transient(_)))
        .expect("the plan holds the transient");
    SimulationController::new()
        .analysis_draft_directive(&app.state.model, draft)
        .expect("the transient writes its card")
}

/// The stop time the card states: its second number.
fn card_stop(app: &RSpiceApp) -> String {
    transient_card(app)
        .split_whitespace()
        .nth(2)
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("a card with a stop: {}", transient_card(app)))
}

#[test]
fn the_run_popup_in_design_opens_the_transient_on_the_setup_tab() {
    let mut replay = design();

    open_transient_from_the_run_popup(&mut replay);

    let workbench = &replay.app.state.workbench;
    assert_eq!(workbench.workspace, Workspace::Design, "Design stays open");
    assert_eq!(workbench.design_dock_page, DesignDockPage::Setup);
    let shown = replay.frames(Vec::new());
    only(&shown, "Stop time", Role::TextInput);
    only(&shown, "All transient options\u{2026}", Role::Button);
}

#[test]
fn a_stop_time_typed_on_the_setup_tab_reaches_the_plan_and_the_deck_as_one_step_of_undo() {
    let mut replay = design();
    open_transient_from_the_run_popup(&mut replay);
    let planned_card = card_stop(&replay.app);

    type_into(&mut replay, "Stop time", "100n");
    replay.key(Key::Enter, Modifiers::NONE);

    assert_eq!(planned_stop(&replay.app), "100n");
    assert_eq!(card_stop(&replay.app), "0.0000001", "the deck runs to it");

    // The step is the setup's, which Undo takes where the setup is edited
    // in Simulate: Undo in Design steps the drawing.
    replay.app.state.workbench.activate(Workspace::Simulate);
    replay.frames(Vec::new());
    replay.app.execute_command_key(ids::UNDO);
    replay.frames(Vec::new());

    assert_eq!(
        planned_stop(&replay.app),
        PLANNED_STOP,
        "one Undo takes the whole value back, not its last keystroke"
    );
    assert_eq!(card_stop(&replay.app), planned_card);
}

#[test]
fn escape_puts_the_open_field_back_as_the_test_holds_it() {
    let mut replay = design();
    open_transient_from_the_run_popup(&mut replay);

    type_into(&mut replay, "Stop time", "100n");
    replay.key(Key::Escape, Modifiers::NONE);

    assert_eq!(planned_stop(&replay.app), PLANNED_STOP, "nothing commits");
    let (field, _) = field_and_focus(&mut replay, "Stop time");
    assert_eq!(
        field.value, PLANNED_STOP,
        "the field shows the test's value"
    );
}

#[test]
fn run_from_design_with_the_caret_in_stop_time_runs_what_the_field_shows() {
    let mut replay = design();
    open_transient_from_the_run_popup(&mut replay);
    type_into(&mut replay, "Stop time", "100n");

    press_run_control(&mut replay);

    let run = run_to_its_end(&mut replay);
    assert!(
        (ran_to(&run) - 100e-9).abs() < 1e-15,
        "the run stopped at {}",
        ran_to(&run)
    );
    assert_eq!(replay.app.state.workbench.workspace, Workspace::Design);
}
