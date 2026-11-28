//! What the PVT, sweeps & variation route promises.
//!
//! The page owns three facts — the axes it declares, the forecast they resolve
//! to, and the rule that combines them — and it owes the reader the refusals
//! and advisories that come out of validating them. These cases read the text
//! the route paints.

use rspice_simulation_contract::run_set::{RunSetAction, RunSetDimensionKind, dispatch};

use super::page_contracts::render_with;
use rspice_app_state::state::SimulationPage;

/// The run-space page states its declaration, its cost and its composition.
///
/// Each of these is a fact the page is the owner of: the axes it declares, the
/// forecast they resolve to, and the rule that combines them. The forecast is
/// the toolbar's own line — points and tasks, beside the working revision
/// they belong to — and a page that drew the strip without it
/// would be showing a space with no stated cost.
#[test]
fn the_run_space_page_states_every_axis_and_what_they_resolve_to() {
    let rendered = render_with(SimulationPage::RunSet, 1200.0, |app| {
        for dimension in &mut app.state.model.sim_setup.run_set.dimensions {
            dimension.enabled = matches!(
                dimension.kind(),
                RunSetDimensionKind::ProcessSection
                    | RunSetDimensionKind::Supply
                    | RunSetDimensionKind::Temperature
            );
        }
    });

    for fragment in [
        "Run space",
        "Process section",
        "Supply voltage",
        "Temperature",
        "cartesian composition",
        "Resolved point table",
        "Composition",
    ] {
        assert!(
            rendered.contains(fragment),
            "the run-space page omitted {fragment:?}:\n{rendered}"
        );
    }
    // Once, on the toolbar, against the revision it is a forecast of. The
    // strip used to close on a tile that stated the same five numbers, three
    // of which the two tables below already carried in their heads.
    assert!(
        rendered.contains("27 points"),
        "the toolbar must state the resolved point count:\n{rendered}"
    );
    assert_eq!(
        rendered.matches("27 points").count(),
        1,
        "the forecast has one owner:\n{rendered}"
    );
    let line = rendered
        .lines()
        .find(|line| line.starts_with("working revision"))
        .expect("the toolbar states the working revision");
    assert!(
        line.contains("27 points") && line.contains("task"),
        "the toolbar's forecast line is the revision, the points and the queue \
         in one statement: {line:?}"
    );
}

/// A value a project holds that does not read is refused against the axis
/// that holds it, and the value stays on screen. Dropping it would leave the
/// user with an error about a value they could no longer see. (Typing such a
/// value is refused before it is held.)
#[test]
fn an_unresolvable_run_space_shows_its_refusal_and_keeps_the_invalid_value() {
    let rendered = render_with(SimulationPage::RunSet, 1200.0, |app| {
        let held = &mut app.state.model.sim_setup.run_set.dimensions[2];
        let mut stored = rspice_simulation_contract::run_set::RunSetDimension::new(
            held.id.clone(),
            held.kind(),
            &["-40", "warm", "125"],
        );
        stored.name.clone_from(&held.name);
        stored.target = held.target.clone();
        *held = stored;
    });

    assert!(
        rendered.contains("Temperature \u{b7} warm is not a temperature"),
        "the refusal must lead with the axis it is about:\n{rendered}"
    );
    assert!(
        !rendered.contains("RUNSET-"),
        "a stable code belongs to the receipt and the log, not to the page:\n{rendered}"
    );
    assert!(
        rendered.contains("warm"),
        "the invalid value must stay visible:\n{rendered}"
    );
    assert!(
        rendered.contains("Run set blocked"),
        "the page must say that nothing was dispatched:\n{rendered}"
    );
}

/// A run space that does exclude points still says so, in the card that owns
/// the exclusion rule.
///
/// The row above is deleted in its normal state and not deleted outright, so
/// this is the half that has to keep working: the pair of them is the content
/// rule rather than one assertion that the string is gone.
#[test]
fn the_composition_card_reports_exclusions_when_the_run_space_has_them() {
    let rendered = render_with(SimulationPage::RunSet, 1200.0, |app| {
        for dimension in &mut app.state.model.sim_setup.run_set.dimensions {
            dimension.enabled = matches!(dimension.kind(), RunSetDimensionKind::ProcessSection);
        }
        app.state
            .model
            .sim_setup
            .run_set
            .composition
            .excluded_points
            .insert("process-section=SS".to_owned());
    });

    assert!(
        rendered.contains("Excluded points"),
        "an exclusion the composition is not applying must be stated:\n{rendered}"
    );
}

/// The strip, the forecast and the point table read one declaration.
///
/// Before the run set they read three: the axis cards read the corner dialog's
/// fixed buffers, the forecast read `num_corners`, and the table read
/// `corner_names`. Disabling an axis is the cheapest way to prove they move
/// together.
#[test]
fn disabling_an_axis_moves_the_forecast_and_the_point_table_together() {
    let rendered = render_with(SimulationPage::RunSet, 1200.0, |app| {
        for dimension in &mut app.state.model.sim_setup.run_set.dimensions {
            dimension.enabled = matches!(
                dimension.kind(),
                RunSetDimensionKind::ProcessSection
                    | RunSetDimensionKind::Supply
                    | RunSetDimensionKind::Temperature
            );
        }
        let id = app.state.model.sim_setup.run_set.dimensions[1].id.clone();
        dispatch(
            &mut app.state.model.sim_setup.run_set,
            RunSetAction::SetEnabled { id, enabled: false },
        );
    });

    assert!(
        rendered.contains('9'),
        "3 process × 3 temperature is nine points:\n{rendered}"
    );
    assert!(
        rendered.contains("9 points"),
        "the point table must report the same nine:\n{rendered}"
    );
}

/// The page states what the axes resolve to and nothing it made up: no
/// execution budgets, no per-task rate card, no "Validate and preview" step,
/// no invalid-value policy, and no modelled duration or storage beside the
/// points and tasks.
#[test]
fn the_run_set_page_states_no_budgets_preview_policy_or_modelled_cost() {
    let rendered = render_with(SimulationPage::RunSet, 1200.0, |app| {
        for dimension in &mut app.state.model.sim_setup.run_set.dimensions {
            dimension.enabled = matches!(
                dimension.kind(),
                RunSetDimensionKind::ProcessSection
                    | RunSetDimensionKind::Supply
                    | RunSetDimensionKind::Temperature
            );
        }
    });
    for gone in [
        "Execution budgets",
        "Task rate",
        "Validate and preview",
        "Invalid-value policy",
        "preview",
        "MiB",
    ] {
        assert!(
            !rendered.contains(gone),
            "the page still states {gone:?}:\n{rendered}"
        );
    }
    let line = rendered
        .lines()
        .find(|line| line.starts_with("working revision"))
        .expect("the toolbar states the working revision");
    assert!(
        !line.ends_with(" s") && !line.contains(" s \u{b7}"),
        "the forecast states no modelled duration: {line:?}"
    );
}
