//! What the Corners & sweeps page promises, read off the frame it draws: the
//! axes it declares, every point they make, how many of those run, and a
//! value that does not read kept on its row.

use rspice_simulation_contract::run_set::{RunSetAction, RunSetDimensionKind, dispatch};

use super::page_contracts::render_with;
use crate::feature_tests::replay::{Replay, only};
use egui::accesskit::Role;
use rspice_app_state::state::SimulationPage;
use rspice_app_state::workbench::workspace::Workspace;

/// Switch on the process, supply and temperature axes: 27 points.
fn three_axes(app: &mut crate::workbench::RSpiceApp) {
    for dimension in &mut app.state.model.sim_setup.run_set.dimensions {
        dimension.enabled = matches!(
            dimension.kind(),
            RunSetDimensionKind::ProcessSection
                | RunSetDimensionKind::Supply
                | RunSetDimensionKind::Temperature
        );
    }
}

/// Every axis is a row, and the band counts every point they make.
#[test]
fn the_page_lists_every_axis_and_counts_every_point() {
    let rendered = render_with(SimulationPage::RunSet, 1600.0, three_axes);
    for fragment in [
        "Process section",
        "Supply voltage",
        "Temperature",
        "Points",
        "27 of 27 on",
    ] {
        assert!(
            rendered.contains(fragment),
            "the page omitted {fragment:?}:\n{rendered}"
        );
    }
}

/// A value a project holds that does not read stays on screen, on the row
/// that holds it. Dropping it would leave the reader with an error about a
/// value they could no longer see.
#[test]
fn a_value_that_does_not_read_stays_on_its_row() {
    let rendered = render_with(SimulationPage::RunSet, 1600.0, |app| {
        let held = &mut app.state.model.sim_setup.run_set.dimensions[2];
        let mut stored = rspice_simulation_contract::run_set::RunSetDimension::new(
            held.id.clone(),
            held.kind(),
            &["-40", "warm", "125"],
        );
        stored.name.clone_from(&held.name);
        stored.target = held.target.clone();
        stored.enabled = true;
        *held = stored;
    });
    assert!(
        rendered.contains("-40, warm, 125"),
        "the invalid value stays visible as written:\n{rendered}"
    );
    assert!(
        !rendered.contains("RUNSET-"),
        "a stable code belongs to the log, not to the page:\n{rendered}"
    );
}

/// Switching an axis off moves the band's count and the point table
/// together: both read one declaration.
#[test]
fn switching_an_axis_off_moves_the_count_with_the_points() {
    let rendered = render_with(SimulationPage::RunSet, 1600.0, |app| {
        three_axes(app);
        let id = app.state.model.sim_setup.run_set.dimensions[1].id.clone();
        dispatch(
            &mut app.state.model.sim_setup.run_set,
            RunSetAction::SetEnabled { id, enabled: false },
        );
    });
    assert!(
        rendered.contains("9 of 9 on"),
        "3 process × 3 temperature is nine points:\n{rendered}"
    );
}

/// A cleared point is still listed, and not counted as running.
#[test]
fn a_cleared_point_is_listed_and_not_counted() {
    let rendered = render_with(SimulationPage::RunSet, 1600.0, |app| {
        three_axes(app);
        let state = &mut app.state.model.sim_setup.run_set;
        let key = rspice_simulation_contract::run_set::compose(state).expect("the axes expand")[0]
            .point_key();
        dispatch(state, RunSetAction::ExcludePoint { key });
    });
    assert!(
        rendered.contains("26 of 27 on"),
        "the cleared point is one of the 27 and does not run:\n{rendered}"
    );
}

/// The page states what the axes resolve to and nothing it made up: no
/// execution budgets, no per-task rate card, no "Validate and preview" step,
/// no invalid-value policy, and no modelled duration or storage.
#[test]
fn the_page_states_no_budgets_preview_policy_or_modelled_cost() {
    let rendered = render_with(SimulationPage::RunSet, 1600.0, three_axes);
    for gone in [
        "Execution budgets",
        "Task rate",
        "Validate and preview",
        "Invalid-value policy",
        "preview",
        "MiB",
        "The first 40",
    ] {
        assert!(
            !rendered.contains(gone),
            "the page still states {gone:?}:\n{rendered}"
        );
    }
}

/// The page on its own bar, in a window wide enough for every button of it.
fn run_set_page(seed: impl FnOnce(&mut crate::workbench::RSpiceApp)) -> Replay {
    let mut app = crate::workbench::RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Simulate);
    app.state.simulate.simulation_page = SimulationPage::RunSet;
    seed(&mut app);
    let mut replay = Replay::of(app).sized(egui::vec2(2400.0, 1000.0));
    replay.frames(Vec::new());
    replay.app.state.workbench.prompt = None;
    replay
}

fn said(replay: &Replay) -> String {
    replay
        .app
        .state
        .prompt_text()
        .unwrap_or_default()
        .trim_end_matches('\u{a0}')
        .to_owned()
}

fn row_names(replay: &Replay) -> Vec<String> {
    replay
        .app
        .state
        .model
        .sim_setup
        .run_set
        .dimensions
        .iter()
        .map(|dimension| dimension.name.clone())
        .collect()
}

/// The bar's Row menu moves and copies the selected row; with no row
/// selected it is greyed, and pressed it says why, as a greyed row of it
/// does.
#[test]
fn the_row_menu_moves_and_duplicates_the_selected_row() {
    use rspice_app_state::state::{DesignVariable, DesignVariableQuantity};

    // The parameter row sweeps CLOAD, which its copy reads too.
    let mut replay = run_set_page(|app| {
        let plan = app
            .state
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("the test instance has a stable plan")
            .id();
        let variable = DesignVariable::new(
            "CLOAD",
            "1p",
            DesignVariableQuantity::Dimensionless,
            "",
            None,
            false,
        )
        .expect("a valid variable");
        app.state
            .model
            .workspace
            .content
            .add_design_variable(plan, variable)
            .expect("the plan accepts it");
    });
    let before = row_names(&replay);
    assert!(
        before.len() > 1,
        "the test instance declares rows: {before:?}"
    );

    replay.click("Row", Role::Button);
    assert_eq!(said(&replay), "Select a row first.");

    let dimensions = &replay.app.state.model.sim_setup.run_set.dimensions;
    let first = dimensions[0].id.clone();
    let parameter = dimensions
        .iter()
        .find(|dimension| dimension.kind() == RunSetDimensionKind::Parameter)
        .map(|dimension| dimension.id.clone())
        .expect("the test instance declares a parameter row");
    replay.app.state.simulate.selected_run_set_dimension = Some(first);
    replay.click("Row", Role::Button);
    replay.click("Move up", Role::Button);
    assert_eq!(said(&replay), "The selected row is already the first.");
    replay.key(egui::Key::Escape, egui::Modifiers::NONE);
    replay.click("Row", Role::Button);
    replay.click("Move down", Role::Button);
    let moved = row_names(&replay);
    assert_eq!([&moved[0], &moved[1]], [&before[1], &before[0]]);

    replay.app.state.simulate.selected_run_set_dimension = Some(parameter);
    replay.click("Row", Role::Button);
    replay.click("Duplicate", Role::Button);
    assert_eq!(
        row_names(&replay).len(),
        before.len() + 1,
        "the status line says {:?}",
        said(&replay)
    );
}

/// The bar's Corner menu copies and deletes the corner whose column holds
/// the selected cell; with no such cell it is greyed, and pressed it says
/// why.
#[test]
fn the_corner_menu_duplicates_and_deletes_the_selected_corner() {
    let mut replay = run_set_page(|app| {
        dispatch(
            &mut app.state.model.sim_setup.run_set,
            RunSetAction::AddCorner {
                name: "slow".to_owned(),
            },
        );
    });
    let corners = |replay: &Replay| -> Vec<String> {
        replay
            .app
            .state
            .model
            .sim_setup
            .run_set
            .corners
            .iter()
            .map(|corner| corner.name.clone())
            .collect()
    };

    replay.click("Corner", Role::Button);
    assert_eq!(said(&replay), "Select a cell in a corner's column first.");

    // A press on the corner's value on the first row selects that cell.
    let controls = replay.frames(Vec::new());
    let head = only(&controls, "slow, column menu", Role::Button).center;
    let row = controls
        .iter()
        .filter(|control| control.role == Role::Row)
        .nth(1)
        .expect("the corners' row and a row under it")
        .center;
    let at = egui::pos2(head.x, row.y);
    let press = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    replay.frames(vec![egui::Event::PointerMoved(at), press(true)]);
    replay.frames(vec![press(false)]);
    replay.key(egui::Key::Escape, egui::Modifiers::NONE);

    replay.click("Corner", Role::Button);
    replay.click("Duplicate", Role::Button);
    assert_eq!(corners(&replay).len(), 2, "{:?}", corners(&replay));
    replay.click("Corner", Role::Button);
    replay.click("Delete", Role::Button);
    let left = corners(&replay);
    assert_eq!(left.len(), 1);
    assert_ne!(left[0], "slow", "the selected corner is the one deleted");
}

/// A right-click on the corners' row under a corner opens that corner's
/// menu, as its head does. The row's own cells hold nothing a command acts
/// on, so a right-click there selects nothing and opens no menu.
#[test]
fn the_corners_row_opens_its_corners_menu_and_selects_nothing_of_its_own() {
    let mut replay = run_set_page(|app| {
        dispatch(
            &mut app.state.model.sim_setup.run_set,
            RunSetAction::AddCorner {
                name: "slow".to_owned(),
            },
        );
    });
    let corners = |replay: &Replay| replay.app.state.model.sim_setup.run_set.corners.len();
    let controls = replay.frames(Vec::new());
    let head = only(&controls, "slow, column menu", Role::Button).center;
    // The corners' row leads the table; its middle is in the Values column.
    let row = controls
        .iter()
        .find(|control| control.role == Role::Row)
        .expect("the corners' row")
        .center;
    let right_click = |replay: &mut Replay, at: egui::Pos2| {
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        replay.frames(vec![egui::Event::PointerMoved(at), button(true)]);
        replay.frames(vec![button(false)])
    };
    let row_selected = |replay: &mut Replay| {
        let _ = rspice_ui_kit::probe::take(replay.ctx());
        replay.frame(Vec::new());
        rspice_ui_kit::probe::take(replay.ctx())
            .into_iter()
            .any(|(key, rect)| key == "table.selected" && rect.y_range().contains(row.y))
    };
    let menu = |shown: &[crate::feature_tests::replay::Control]| {
        shown
            .iter()
            .any(|control| control.label == "Rename" || control.label == "Duplicate")
    };

    let shown = right_click(&mut replay, row);
    assert!(!menu(&shown), "the row's own cells open no menu");
    assert!(
        !row_selected(&mut replay),
        "the row's own cells select nothing"
    );

    let shown = right_click(&mut replay, egui::pos2(head.x, row.y));
    assert!(menu(&shown), "the cell under the corner opens its menu");
    replay.click("Duplicate", Role::Button);
    assert_eq!(corners(&replay), 2, "the menu copied the corner");
}
