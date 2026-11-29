//! What the Corners & sweeps page promises, read off the frame it draws: the
//! axes it declares, every point they make, how many of those run, and a
//! value that does not read kept on its row.

use rspice_simulation_contract::run_set::{RunSetAction, RunSetDimensionKind, dispatch};

use super::page_contracts::render_with;
use rspice_app_state::state::SimulationPage;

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
