//! A probe placed on the sheet before any run saves its signal in the active
//! test's plan when the save choice would not keep it, and that change is a
//! step of the setup's own history: Undo on a Simulate page takes it back,
//! as it takes back an edit made there. On the drawing the output and its
//! flag are one step, which one Undo takes back. Under the default Save all,
//! which keeps every net, the probe keeps its flag alone, which has the next
//! run plot the net, and writes nothing to the plan.

use crate::workbench::RSpiceApp;
use rspice_app_design::schematic::view::gesture_commits::click_probe;
use rspice_app_runs::simulation::controller::test_execution::state_with_current_clean_drc;
use rspice_app_state::state::Point;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;

/// The plan's save choice set to Selected only, under which a probe before
/// any run must save its net.
fn saving_selected_only(app: &mut RSpiceApp) {
    app.state.model.sim_setup.save_policy.output_selection_mode =
        rspice_simulation_contract::output_policy::OutputSelectionMode::ExplicitOnly;
}

/// What the active plan saves for the next run, as the engine spells it.
fn saved_outputs(app: &RSpiceApp) -> Vec<String> {
    let model = &app.state.model;
    let plan = model
        .sim_setup
        .stable_analysis_plan()
        .expect("the plan resolves")
        .id();
    model
        .workspace
        .content
        .plan_data(plan)
        .map(|payload| {
            payload
                .saved_outputs
                .iter()
                .map(|output| output.source_expression.clone())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_probe_placed_before_any_run_is_a_setup_step_undone_from_simulate() {
    let host = state_with_current_clean_drc();
    let mut app = RSpiceApp::test_instance();
    app.state.model = host.model;
    app.state.runs = host.runs;
    // The net PROBED, drawn away from everything else on the sheet.
    let (a, b) = (Point::new(2000, 2000), Point::new(2040, 2000));
    app.state.model.schematic.add_wire(vec![a, b]);
    app.state
        .model
        .schematic
        .add_net_label(a, "PROBED".to_owned());
    app.state.sync_active_schematic_to_workspace();
    app.state.workbench.activate(Workspace::Design);
    saving_selected_only(&mut app);
    assert!(app.state.model.simulation.active_run().is_none());
    let before = saved_outputs(&app);

    click_probe(&mut app.state.canvas_frame(), Point::new(2020, 2000));
    app.after_contribution();
    let probed = saved_outputs(&app);
    assert_eq!(
        probed.len(),
        before.len() + 1,
        "the probe saves its net for the next run: {probed:?}"
    );

    app.state.workbench.activate(Workspace::Simulate);
    assert!(
        app.command_key_enabled(ids::UNDO),
        "Undo is offered on a Simulate page"
    );
    app.execute_command_key(ids::UNDO);
    assert_eq!(
        saved_outputs(&app),
        before,
        "Undo there takes the probe's output back"
    );
    app.execute_command_key(ids::REDO);
    assert_eq!(saved_outputs(&app), probed, "and Redo saves it again");
}

/// The flags on the drawing.
fn flags(app: &RSpiceApp) -> usize {
    app.state.model.schematic.document().probes.len()
}

/// Under Selected only, a probe before any run saves its signal and keeps a
/// flag for it, and a two-net drag saves both nets and flags both ends; on
/// the drawing, each is one gesture, which one Undo takes back whole and one
/// Redo puts back.
#[test]
fn one_undo_in_design_takes_back_a_whole_probe() {
    use rspice_app_design::schematic::view::gesture_commits::drag_probe;
    let host = state_with_current_clean_drc();
    let mut app = RSpiceApp::test_instance();
    app.state.model = host.model;
    app.state.runs = host.runs;
    // Two nets, P and Q, drawn away from everything else on the sheet.
    for (y, name) in [(2000, "P"), (2100, "Q")] {
        let (a, b) = (Point::new(2000, y), Point::new(2040, y));
        app.state.model.schematic.add_wire(vec![a, b]);
        app.state.model.schematic.add_net_label(a, name.to_owned());
    }
    app.state.sync_active_schematic_to_workspace();
    app.state.workbench.activate(Workspace::Design);
    saving_selected_only(&mut app);
    assert!(app.state.model.simulation.active_run().is_none());
    let (before, flagged) = (saved_outputs(&app), flags(&app));
    let undo_and_redo = |app: &mut RSpiceApp, what: &str| {
        let (probed, probed_flags) = (saved_outputs(app), flags(app));
        assert!(
            probed.len() > before.len() && probed_flags > flagged,
            "{what}"
        );
        app.execute_command_key(ids::UNDO);
        assert_eq!(saved_outputs(app), before, "one Undo unsaves the {what}");
        assert_eq!(flags(app), flagged, "and takes its flags off");
        app.execute_command_key(ids::REDO);
        assert_eq!(
            saved_outputs(app),
            probed,
            "one Redo saves the {what} again"
        );
        assert_eq!(flags(app), probed_flags, "with its flags");
        app.execute_command_key(ids::UNDO);
        assert_eq!((saved_outputs(app), flags(app)), (before.clone(), flagged));
    };

    click_probe(&mut app.state.canvas_frame(), Point::new(2020, 2000));
    app.after_contribution();
    undo_and_redo(&mut app, "probe of P");

    drag_probe(
        &mut app.state.canvas_frame(),
        Point::new(2020, 2000),
        Point::new(2020, 2100),
    );
    app.after_contribution();
    assert_eq!(saved_outputs(&app).len(), before.len() + 2);
    undo_and_redo(&mut app, "two-net probe of P and Q");
}
