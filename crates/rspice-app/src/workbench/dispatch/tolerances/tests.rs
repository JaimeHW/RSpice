//! Exercise the same request drain as the table, including undo from Simulate.
use super::*;
use crate::workbench::examples::hierarchy_reference::{self, HierarchyReference};
use rspice_app_state::state::{ComponentType, Point};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_design::schematic::tolerance::{ToleranceDistribution, part_tolerance};

fn target(
    app: &RSpiceApp,
    view: &CellViewRef,
    path: Option<&str>,
    kind: ComponentType,
    placements: usize,
) -> ToleranceTarget {
    let drawing = app.state.model.drawing(view).unwrap();
    let part = drawing
        .document
        .components
        .iter()
        .find(|p| p.kind == kind)
        .unwrap();
    ToleranceTarget {
        cell_view: view.clone(),
        occurrence: path.map(HierarchyReference::instance_path),
        component_id: part.id,
        name: part.name.clone(),
        params: part.params.clone(),
        placements,
    }
}

fn flat() -> (RSpiceApp, ToleranceTarget, ToleranceTarget) {
    let mut app = RSpiceApp::test_instance();
    let model = &mut app.state.model;
    let top = model.workspace.content.active_schematic_reference();
    let resistor = model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(40, 40));
    model
        .schematic
        .add_component(ComponentType::Capacitor, Point::new(100, 100));
    model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|part| part.id == resistor)
        .unwrap()
        .params = "m=3 temp=20".into();
    model.schematic.init_undo_history();
    app.state.sync_active_schematic_to_workspace();
    app.state.workbench.activate(Workspace::Simulate);
    let r = target(&app, &top, None, ComponentType::Resistor, 1);
    let c = target(&app, &top, None, ComponentType::Capacitor, 1);
    (app, r, c)
}

fn send(app: &mut RSpiceApp, request: ToleranceRequest) {
    app.state.workbench.outbox.push(request);
    app.after_contribution();
}

fn set(target: &ToleranceTarget, percent: f64) -> ToleranceEdit {
    ToleranceEdit {
        target: target.clone(),
        tolerance: Some(PartTolerance {
            percent,
            distribution: ToleranceDistribution::Uniform,
        }),
    }
}

fn params(app: &RSpiceApp, target: &ToleranceTarget) -> String {
    app.state
        .model
        .component_drawn_in(&target.cell_view, target.component_id)
        .unwrap()
        .params
        .clone()
}

fn reading(app: &RSpiceApp, target: &ToleranceTarget) -> Option<PartTolerance> {
    part_tolerance(&rspice_design::parameters::parse_params_string(&params(
        app, target,
    )))
    .unwrap()
}

#[test]
fn percent_and_distribution_are_one_undoable_step_from_the_table() {
    let (mut app, r, c) = flat();
    send(
        &mut app,
        ToleranceRequest::Apply(vec![set(&r, 2.5), set(&c, 1.0)]),
    );
    assert_eq!(
        reading(&app, &r),
        set(&r, 2.5).tolerance,
        "{:?}",
        app.state.raised_notices()
    );
    assert_eq!(reading(&app, &c), set(&c, 1.0).tolerance);
    assert!(app.state.model.schematic.session.is_dirty);
    assert!(params(&app, &r).contains("temp=20"));
    assert!(app.command_key_enabled(ids::UNDO));
    app.execute_command_key(ids::UNDO);
    assert_eq!(params(&app, &r), r.params);
    assert_eq!(params(&app, &c), c.params);
    assert!(app.command_key_enabled(ids::REDO));
    app.execute_command_key(ids::REDO);
    assert_eq!(reading(&app, &r), set(&r, 2.5).tolerance);
    assert_eq!(reading(&app, &c), set(&c, 1.0).tolerance);

    let mut fresh = r.clone();
    fresh.params = params(&app, &r);
    send(
        &mut app,
        ToleranceRequest::Apply(vec![ToleranceEdit {
            target: fresh,
            tolerance: None,
        }]),
    );
    assert_eq!(params(&app, &r), "m=3 temp=20");
    assert_eq!(reading(&app, &c), set(&c, 1.0).tolerance);
}

#[test]
fn simulate_orders_tolerance_and_setup_edits_while_verify_keeps_setup_only() {
    use rspice_app_state::workbench::app_state::design_history::SetupParts;

    let (mut app, r, _) = flat();
    send(&mut app, ToleranceRequest::Apply(vec![set(&r, 1.0)]));
    let model = &mut app.state.model;
    let before = model.setup_snapshot(SetupParts::OPTIONS);
    let mut options = model.sim_setup.options.clone();
    let previous = options.reltol;
    options.reltol = previous * 2.0;
    model.sim_setup.commit_options(&options);
    // The solver form updates its draft on commit. An old draft would be
    // read by the command as a further, pending edit before Undo runs.
    model.sim_setup.session.options_draft =
        rspice_app_state::simulation::plan::OptionsDialogState::from_options(&options);
    model
        .sim_setup
        .commit_active_plan_configuration_change("relative tolerance")
        .unwrap();
    model.record_setup_change("Solver", before);
    assert!(model.can_undo_simulation_setup());
    assert!(model.simulation_setup_undo_sequence() > model.project_undo_sequence());
    assert_eq!(app.state.workbench.workspace, Workspace::Simulate);
    assert!(app.command_key_enabled(ids::UNDO));

    app.execute_command_key(ids::UNDO);
    assert_eq!(
        reading(&app, &r),
        set(&r, 1.0).tolerance,
        "the newer solver edit should go first"
    );
    let notices = app.state.raised_notices();
    assert_eq!(
        app.state.model.sim_setup.options.reltol,
        previous,
        "setup {:?}, drawing {:?}, notices {:?}",
        app.state.model.simulation_setup_undo_sequence(),
        app.state.model.project_undo_sequence(),
        notices
    );
    app.state.workbench.activate(Workspace::Verify);
    assert!(!app.command_key_enabled(ids::UNDO));
    app.state.workbench.activate(Workspace::Simulate);
    app.execute_command_key(ids::UNDO);
    assert_eq!(params(&app, &r), r.params);
    app.execute_command_key(ids::REDO);
    assert_eq!(reading(&app, &r), set(&r, 1.0).tolerance);
    assert_eq!(app.state.model.sim_setup.options.reltol, previous);
    app.execute_command_key(ids::REDO);
    assert_eq!(app.state.model.sim_setup.options.reltol, options.reltol);
}

#[test]
fn a_bad_stale_or_read_only_row_keeps_the_entire_previous_drawing_and_history() {
    let (mut app, r, c) = flat();
    let mut stale = c.clone();
    stale.params = "tol=8".into();
    let before = app.state.model.project_undo_sequence();
    for invalid in [set(&c, f64::NAN), set(&c, -1.0), set(&stale, 4.0)] {
        send(
            &mut app,
            ToleranceRequest::Apply(vec![set(&r, 3.0), invalid]),
        );
        assert_eq!(params(&app, &r), r.params);
        assert_eq!(params(&app, &c), c.params);
        assert_eq!(app.state.model.project_undo_sequence(), before);
        assert!(
            app.state
                .raised_notices()
                .iter()
                .any(|(title, _)| title == "Tolerances not changed")
        );
    }
    app.state.model.schematic.session.read_only = true;
    send(&mut app, ToleranceRequest::Apply(vec![set(&r, 1.0)]));
    assert_eq!(params(&app, &r), r.params);
    assert_eq!(app.state.model.project_undo_sequence(), before);
    send(&mut app, ToleranceRequest::Locate(r.clone()));
    assert_eq!(app.state.workbench.workspace, Workspace::Design);
    assert_eq!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .single_component(),
        Some(r.component_id)
    );
}

#[test]
fn a_shared_part_on_sheet_two_opens_at_the_exact_placement() {
    let fixture = hierarchy_reference::build();
    let mut app = RSpiceApp::test_instance();
    app.state = fixture.state;
    for instance in ["X2", "X1"] {
        let selected = target(
            &app,
            &fixture.amp_schematic,
            Some(instance),
            ComponentType::Capacitor,
            2,
        );
        app.state.workbench.activate(Workspace::Simulate);
        send(&mut app, ToleranceRequest::Locate(selected.clone()));
        assert_eq!(app.state.workbench.workspace, Workspace::Design);
        assert_eq!(
            app.state.model.workspace.content.active_view,
            fixture.amp_schematic
        );
        assert_eq!(
            app.state.model.workspace.content.occurrence_path(),
            selected.occurrence.unwrap()
        );
        assert_eq!(
            app.state.model.active_sheet_id(),
            Some(fixture.amp_sheets[1])
        );
        let editor = &app.state.model.schematic.session.editor;
        let part = app
            .state
            .model
            .component_drawn_in(&fixture.amp_schematic, selected.component_id)
            .unwrap();
        assert_eq!(editor.selection.single_component(), Some(part.id));
        assert_eq!(editor.center_request, Some(part.pos));
    }
}

#[test]
fn shared_definition_consent_and_all_changed_cells_are_checked_before_publication() {
    let fixture = hierarchy_reference::build();
    let mut app = RSpiceApp::test_instance();
    app.state = fixture.state;
    app.state.workbench.activate(Workspace::Simulate);
    let r = target(
        &app,
        &fixture.amp_schematic,
        Some("X2"),
        ComponentType::Resistor,
        2,
    );
    let second = target(
        &app,
        &fixture.amp_schematic,
        Some("X1"),
        ComponentType::Resistor,
        2,
    );
    let other = target(
        &app,
        &fixture.user_filter,
        Some("XF1"),
        ComponentType::Resistor,
        1,
    );
    let mut wrong_count = r.clone();
    wrong_count.placements = 1;
    send(
        &mut app,
        ToleranceRequest::Apply(vec![set(&other, 4.0), set(&wrong_count, 2.0)]),
    );
    assert_eq!(params(&app, &other), other.params);
    send(
        &mut app,
        ToleranceRequest::Apply(vec![set(&r, 2.0), set(&second, 3.0)]),
    );
    assert_eq!(params(&app, &r), r.params);
    send(
        &mut app,
        ToleranceRequest::Apply(vec![set(&r, 2.0), set(&second, 2.0), set(&other, 4.0)]),
    );
    assert_eq!(
        reading(&app, &second),
        set(&r, 2.0).tolerance,
        "{:?}",
        app.state.raised_notices()
    );
    assert_eq!(reading(&app, &other), set(&other, 4.0).tolerance);
    app.execute_command_key(ids::UNDO);
    assert_eq!(params(&app, &r), r.params);
    assert_eq!(params(&app, &other), other.params);
    app.execute_command_key(ids::REDO);
    assert_eq!(reading(&app, &second), set(&r, 2.0).tolerance);
    assert_eq!(reading(&app, &other), set(&other, 4.0).tolerance);
}
