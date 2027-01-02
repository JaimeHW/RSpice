//! Design's Setup tab, in whole frames of the application: the active
//! test's transient opened beside the drawing on the tab itself, its stop
//! time typed there under the Analyses page's commit rule, Undo and Redo
//! taking the newest step across the drawing and the setup, and Run pressed
//! without leaving Design.

use egui::accesskit::Role;
use egui::{Key, Modifiers};
use rspice_app_runs::simulation::controller::SimulationController;
use rspice_app_state::simulation::plan::AnalysisDraft;
use rspice_app_state::state::{ComponentType, Point, Tool};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_app_workbench::workbench::framework::host::Host;
use rspice_app_workbench::workbench::state::DesignDockPage;

use super::commit_rule::{
    PLANNED_STOP, analyses_page, field_and_focus, planned_stop, press_run_control, ran_to,
    run_to_its_end, type_into,
};
use crate::feature_tests::replay::{Control, PRIMARY, Replay, only};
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

/// The dock's Setup tab opened and its transient's row pressed.
fn open_transient_on_the_setup_tab(replay: &mut Replay) {
    replay.click("Setup", Role::Tab);
    let row = replay
        .frames(Vec::new())
        .into_iter()
        .find(|control| control.label.starts_with("Analyses: Transient"))
        .unwrap_or_else(|| panic!("the Setup tab lists the transient"));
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
fn the_setup_tab_opens_the_transient_beside_the_drawing() {
    let mut replay = design();

    open_transient_on_the_setup_tab(&mut replay);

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
    open_transient_on_the_setup_tab(&mut replay);
    let planned_card = card_stop(&replay.app);

    type_into(&mut replay, "Stop time", "100n");
    replay.key(Key::Enter, Modifiers::NONE);

    assert_eq!(planned_stop(&replay.app), "100n");
    assert_eq!(card_stop(&replay.app), "0.0000001", "the deck runs to it");

    replay.key(Key::Z, PRIMARY);

    assert_eq!(
        planned_stop(&replay.app),
        PLANNED_STOP,
        "one Undo takes the whole value back, not its last keystroke"
    );
    assert_eq!(card_stop(&replay.app), planned_card);
}

/// A wire laid down on the drawing, as one step of its history.
fn draw_a_wire(replay: &mut Replay) -> u64 {
    let schematic = &mut replay.app.state.model.schematic;
    schematic.init_undo_history();
    schematic.arm_tool(Tool::Wire);
    schematic.start_wire(Point::new(0, 200));
    schematic.extend_wire(Point::new(200, 200));
    let wire = schematic
        .finish_wire(|_| false)
        .expect("the wire is laid down");
    schematic.arm_tool(Tool::Select);
    replay.frames(Vec::new());
    wire
}

fn wire_stands(app: &RSpiceApp, wire: u64) -> bool {
    app.state
        .model
        .schematic
        .document()
        .wires
        .iter()
        .any(|drawn| drawn.id == wire)
}

#[test]
fn undo_and_redo_in_design_take_the_newest_step_across_the_drawing_and_the_setup() {
    let mut replay = design();
    let wire = draw_a_wire(&mut replay);
    open_transient_on_the_setup_tab(&mut replay);
    type_into(&mut replay, "Stop time", "100n");
    replay.key(Key::Enter, Modifiers::NONE);
    assert_eq!(planned_stop(&replay.app), "100n");
    assert_eq!(
        Host::menu_label(&replay.app, ids::UNDO),
        "Undo Analyses edit",
        "the Edit menu names the setup step Undo takes"
    );

    replay.key(Key::Z, PRIMARY);
    assert_eq!(
        planned_stop(&replay.app),
        PLANNED_STOP,
        "the setup edit first"
    );
    assert!(wire_stands(&replay.app, wire), "the drawing step stays");
    assert_eq!(Host::menu_label(&replay.app, ids::UNDO), "Undo draw wire");

    replay.key(Key::Z, PRIMARY);
    assert!(
        !wire_stands(&replay.app, wire),
        "then the drawing step before it"
    );
    assert_eq!(planned_stop(&replay.app), PLANNED_STOP);
    assert_eq!(
        Host::menu_label(&replay.app, ids::REDO),
        "Redo draw wire",
        "Redo takes the step undone last"
    );

    replay.app.execute_command_key(ids::REDO);
    replay.frames(Vec::new());
    assert!(
        wire_stands(&replay.app, wire),
        "the drawing step comes back first"
    );
    assert_eq!(planned_stop(&replay.app), PLANNED_STOP);
    assert_eq!(
        Host::menu_label(&replay.app, ids::REDO),
        "Redo Analyses edit"
    );

    replay.app.execute_command_key(ids::REDO);
    replay.frames(Vec::new());
    assert_eq!(planned_stop(&replay.app), "100n", "then the setup edit");
    assert!(wire_stands(&replay.app, wire));
    assert!(
        !replay.app.command_key_enabled(ids::REDO),
        "nothing is left to redo"
    );
    assert_eq!(
        Host::menu_label(&replay.app, ids::UNDO),
        "Undo Analyses edit"
    );
}

/// A click on a row of the Setup tab leaves the keyboard with the row's
/// table, and Undo still takes the drawing's step: only a text field keeps
/// the Edit keys from the drawing.
#[test]
fn undo_after_a_click_on_a_setup_row_takes_the_drawing_step() {
    let mut replay = design();
    let wire = draw_a_wire(&mut replay);
    open_transient_on_the_setup_tab(&mut replay);
    let ctx = replay.ctx();
    assert!(
        ctx.memory(|memory| memory.focused().is_some()) && !ctx.text_edit_focused(),
        "the row's table holds the keyboard"
    );

    replay.key(Key::Z, PRIMARY);

    assert!(
        !wire_stands(&replay.app, wire),
        "Undo takes the drawing step"
    );
}

/// Select all from a focused row of the Setup tab is the row's table's own:
/// that table selects one row, so the key does nothing, and the drawing
/// behind stays as it was, as a focused list on the Mac keeps Cmd+A.
#[test]
fn select_all_from_a_setup_row_leaves_the_drawing_unselected() {
    let mut replay = design();
    draw_a_wire(&mut replay);
    open_transient_on_the_setup_tab(&mut replay);

    replay.key(Key::A, PRIMARY);

    let selection = &replay.app.state.model.schematic.session.editor.selection;
    assert!(
        selection.is_empty(),
        "the drawing stays unselected, {} selected",
        selection.count()
    );
    assert_eq!(
        replay.app.state.workbench.design_dock_page,
        DesignDockPage::Setup
    );
}

/// A text field on the Setup tab keeps the Edit keys: Undo there takes back
/// the typing and leaves the drawing as it is.
#[test]
fn undo_in_a_setup_field_takes_back_the_typing_and_leaves_the_drawing() {
    let mut replay = design();
    let wire = draw_a_wire(&mut replay);
    open_transient_on_the_setup_tab(&mut replay);
    type_into(&mut replay, "Stop time", "100n");

    replay.key(Key::Z, PRIMARY);

    assert!(wire_stands(&replay.app, wire), "the drawing step stays");
    assert_eq!(planned_stop(&replay.app), PLANNED_STOP);
}

/// The fixture's resistor, selected so the inspector shows it.
fn select_the_resistor(replay: &mut Replay) -> u64 {
    let schematic = &mut replay.app.state.model.schematic;
    let id = schematic
        .document()
        .components
        .iter()
        .find(|component| component.kind == ComponentType::Resistor)
        .map(|component| component.id)
        .expect("the fixture draws a resistor");
    schematic.session.editor.selection.select_component(id);
    replay.frames(Vec::new());
    id
}

fn value_of(app: &RSpiceApp, id: u64) -> String {
    app.state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == id)
        .map(|component| component.value.clone())
        .expect("the part")
}

/// A value typed into the inspector and not entered is applied as the dock
/// turns to its Setup page, as moving to another field applies it, and it
/// is the newest step of Undo.
#[test]
fn a_value_typed_in_the_inspector_is_applied_as_the_dock_turns_to_setup() {
    let mut replay = design();
    let resistor = select_the_resistor(&mut replay);
    let drawn = value_of(&replay.app, resistor);
    type_into(&mut replay, "Resistance, Ω", "2k");
    assert_eq!(
        value_of(&replay.app, resistor),
        drawn,
        "typed, not yet applied"
    );

    replay.click("Setup", Role::Tab);

    assert_eq!(value_of(&replay.app, resistor), "2k");
    replay.key(Key::Z, PRIMARY);
    assert_eq!(
        value_of(&replay.app, resistor),
        drawn,
        "Undo takes the value back"
    );
}

/// A value typed on the Setup page and not entered commits as the dock
/// turns back to its Inspector page, as Tab commits it.
#[test]
fn a_value_typed_on_the_setup_page_commits_as_the_dock_turns_to_the_inspector() {
    let mut replay = design();
    open_transient_on_the_setup_tab(&mut replay);
    type_into(&mut replay, "Stop time", "100n");
    assert_eq!(
        planned_stop(&replay.app),
        PLANNED_STOP,
        "typed, not yet applied"
    );

    replay.click("Inspector", Role::Tab);

    assert_eq!(planned_stop(&replay.app), "100n");
}

/// A step of the tests list is a setup step too: in Design, Undo takes a
/// rename newer than the drawing's last step before that step.
#[test]
fn undo_in_design_takes_a_newer_tests_list_step_before_the_drawing() {
    let mut replay = design();
    let wire = draw_a_wire(&mut replay);
    let model = &mut replay.app.state.model;
    let test = model
        .sim_setup
        .stable_analysis_plan()
        .expect("an open test")
        .id();
    let name = model.sim_setup.active_plan_name().as_str().to_owned();
    model
        .rename_test(test, "renamed")
        .expect("the test renames");
    replay.frames(Vec::new());

    replay.key(Key::Z, PRIMARY);
    assert_eq!(
        replay.app.state.model.sim_setup.active_plan_name().as_str(),
        name,
        "the rename first"
    );
    assert!(wire_stands(&replay.app, wire), "the drawing step stays");

    replay.key(Key::Z, PRIMARY);
    assert!(
        !wire_stands(&replay.app, wire),
        "then the drawing step before it"
    );
}

#[test]
fn escape_puts_the_open_field_back_as_the_test_holds_it() {
    let mut replay = design();
    open_transient_on_the_setup_tab(&mut replay);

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
    open_transient_on_the_setup_tab(&mut replay);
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

/// The names of the outputs the active test holds.
fn outputs(app: &RSpiceApp) -> Vec<String> {
    let model = &app.state.model;
    let plan = rspice_app_simulate::workbench::surfaces::simulate::fixtures::plan_id(model);
    model
        .workspace
        .content
        .plan_data(plan)
        .map(|payload| {
            payload
                .saved_outputs
                .iter()
                .map(|output| output.name.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// The Setup tab with the active test's output `vout` listed, and its row
/// pressed: where the row stands.
fn select_the_output_row(replay: &mut Replay) -> egui::Pos2 {
    let model = &mut replay.app.state.model;
    let plan = rspice_app_simulate::workbench::surfaces::simulate::fixtures::plan_id(model);
    let output = rspice_app_state::state::SavedOutput::new(
        "vout",
        "V(out)",
        rspice_app_state::state::SavedOutputCompatibility::AllCompatibleAnalyses,
    )
    .expect("a valid output");
    model
        .workspace
        .content
        .add_saved_output(plan, output)
        .expect("the plan accepts the output");
    replay.click("Setup", Role::Tab);
    let row = replay
        .frames(Vec::new())
        .into_iter()
        .find(|control| control.label.starts_with("Outputs: vout"))
        .unwrap_or_else(|| panic!("the Setup tab lists the output"));
    replay.click(&row.label, row.role);
    row.center
}

/// Whether the Setup tab draws the output row.
fn draws_the_output(controls: &[Control]) -> bool {
    controls
        .iter()
        .any(|control| control.label.starts_with("Outputs: vout"))
}

/// Delete on a selected output row of the Setup tab deletes the output, as
/// it deletes an analysis or a variable there, and one Undo brings it back.
#[test]
fn delete_on_a_selected_output_row_deletes_the_output() {
    let mut replay = design();
    select_the_output_row(&mut replay);

    let drawn = replay.key(Key::Delete, Modifiers::NONE);

    assert!(!draws_the_output(&drawn), "the row is gone from the tab");
    assert!(outputs(&replay.app).is_empty(), "the output is gone");
    let drawn = replay.key(Key::Z, PRIMARY);
    assert!(draws_the_output(&drawn), "one Undo draws the row again");
    assert_eq!(outputs(&replay.app), ["vout"], "one Undo brings it back");
}

/// The row's menu opened and dismissed with Escape leaves the keyboard on
/// the outputs: Delete still deletes the selected output.
#[test]
fn delete_after_escape_from_an_output_rows_menu_deletes_the_output() {
    let mut replay = design();
    let at = select_the_output_row(&mut replay);
    let press = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Secondary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    replay.frames(vec![egui::Event::PointerMoved(at), press(true)]);
    let menu = replay.frames(vec![press(false)]);
    assert!(
        menu.iter().any(|control| control.label == "Delete"),
        "the row's menu is open"
    );
    let dismissed = replay.key(Key::Escape, Modifiers::NONE);
    assert!(
        !dismissed.iter().any(|control| control.label == "Delete"),
        "Escape closes the menu"
    );

    let drawn = replay.key(Key::Delete, Modifiers::NONE);

    assert!(!draws_the_output(&drawn), "the row is gone from the tab");
    assert!(outputs(&replay.app).is_empty(), "the output is gone");
}

/// The active test's variables, as name and value.
fn variables(app: &RSpiceApp) -> Vec<(String, String)> {
    let model = &app.state.model;
    let plan = rspice_app_simulate::workbench::surfaces::simulate::fixtures::plan_id(model);
    model
        .workspace
        .content
        .plan_data(plan)
        .map(|payload| {
            payload
                .design_variables
                .iter()
                .map(|variable| (variable.name.clone(), variable.expression.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// Press the row `label` of the menu a head opened: it lies below the head,
/// whose own button that adds goes by the same name.
fn press_menu_row(replay: &mut Replay, label: &str) {
    let controls = replay.frames(Vec::new());
    let row = controls
        .iter()
        .filter(|control| control.label == label && control.role == Role::Button)
        .max_by(|left, right| left.center.y.total_cmp(&right.center.y))
        .expect("the menu's row");
    replay.press_at(row.center);
}

/// A press on the Variables head of the Setup tab opens its menu, whose
/// Add variable opens the Variables page with a new row begun: a name and
/// a value typed there make the variable.
#[test]
fn the_variables_head_adds_a_variable_on_its_page() {
    let mut replay = design();
    replay.click("Setup", Role::Tab);

    replay.click("Variables, column menu", Role::Button);
    press_menu_row(&mut replay, "Add variable\u{2026}");
    replay.type_text("RL");
    replay.key(Key::Enter, Modifiers::NONE);
    replay.type_text("10k");
    replay.key(Key::Enter, Modifiers::NONE);

    assert_eq!(replay.app.state.workbench.workspace, Workspace::Simulate);
    assert_eq!(
        replay.app.state.simulate.simulation_page,
        rspice_app_state::state::SimulationPage::Variables
    );
    assert_eq!(
        variables(&replay.app),
        [("RL".to_owned(), "10k".to_owned())]
    );
}

/// A press on the Outputs head opens its menu, whose Add output opens the
/// Outputs page with a new row begun: a name and an expression typed there
/// make the output.
#[test]
fn the_outputs_head_adds_an_output_on_its_page() {
    let mut replay = design();
    replay.click("Setup", Role::Tab);

    replay.click("Outputs, column menu", Role::Button);
    press_menu_row(&mut replay, "Add output\u{2026}");
    replay.type_text("vout");
    replay.key(Key::Enter, Modifiers::NONE);
    replay.type_text("V(out)");
    replay.key(Key::Enter, Modifiers::NONE);

    assert_eq!(replay.app.state.workbench.workspace, Workspace::Simulate);
    assert_eq!(outputs(&replay.app), ["vout"]);
}

/// A press on the Analyses head opens its menu, whose Add analysis opens
/// the list of analyses over the drawing.
#[test]
fn the_analyses_head_opens_the_list_of_analyses_over_the_drawing() {
    let mut replay = design();
    replay.click("Setup", Role::Tab);

    replay.click("Analyses, column menu", Role::Button);
    press_menu_row(&mut replay, "Add analysis\u{2026}");

    assert!(replay.app.state.model.sim_setup.session.palette_open);
    assert_eq!(replay.app.state.workbench.workspace, Workspace::Design);
}

/// The Edit menu names a step taken on the Setup tab for the page that
/// lists what it changed, not for the Simulate page last open: an output
/// deleted there is an Outputs edit.
#[test]
fn the_edit_menu_names_a_setup_tab_step_for_what_it_changed() {
    let mut replay = design();
    select_the_output_row(&mut replay);

    replay.key(Key::Delete, Modifiers::NONE);

    assert_eq!(
        Host::menu_label(&replay.app, ids::UNDO),
        "Undo Outputs edit"
    );
}

/// The inspector field's own Undo stops at the value the design holds: a
/// value entered, more typed in the field, then Cmd+Z twice leaves the
/// entered value in the field, never the one from before it.
#[test]
fn undo_in_an_inspector_field_stops_at_the_value_the_design_holds() {
    let mut replay = design();
    let resistor = select_the_resistor(&mut replay);
    type_into(&mut replay, "Resistance, Ω", "4k");
    replay.key(Key::Enter, Modifiers::NONE);
    assert_eq!(value_of(&replay.app, resistor), "4k");
    type_into(&mut replay, "Resistance, Ω", "5k");

    replay.key(Key::Z, PRIMARY);
    replay.key(Key::Z, PRIMARY);

    let (field, _) = field_and_focus(&mut replay, "Resistance, Ω");
    assert_eq!(field.value, "4k", "the field stops at the entered value");
    replay.click("Setup", Role::Tab);
    assert_eq!(
        value_of(&replay.app, resistor),
        "4k",
        "leaving it changes nothing"
    );
}

/// Undo of a value entered in the inspector leaves its part selected, so
/// the inspector shows the value taken back; Redo does the same.
#[test]
fn undo_of_an_inspector_value_keeps_its_part_in_the_inspector() {
    let mut replay = design();
    let resistor = select_the_resistor(&mut replay);
    let drawn = value_of(&replay.app, resistor);
    type_into(&mut replay, "Resistance, Ω", "2k");
    replay.key(Key::Enter, Modifiers::NONE);

    replay.key(Key::Z, PRIMARY);

    let (field, _) = field_and_focus(&mut replay, "Resistance, Ω");
    assert_eq!(
        field.value, drawn,
        "the inspector shows the value taken back"
    );
    replay.key(Key::Z, PRIMARY | Modifiers::SHIFT);
    let (field, _) = field_and_focus(&mut replay, "Resistance, Ω");
    assert_eq!(field.value, "2k", "and the value Redo brings again");
}
