//! Import of another program's schematic through the whole application: what
//! the drawing leaves open is asked in one form, and the project holds
//! nothing of the drawing until the form is answered.

use egui::accesskit::Role;

use crate::feature_tests::replay::Replay;
use crate::workbench::workflows::foreign_schematic_workflow::import_or_ask;
use rspice_app_runs::simulation::controller::SimulationController;
use rspice_design::foreign_schematic::ForeignTool;

/// Two drawings whose model files, `parts.lib` beside each, define one diode
/// by two saturation currents. Importing the second asks which of the two its
/// parts use and which test the project runs. Cancel leaves the project as it
/// was, and the answers given are what is imported.
#[test]
fn an_import_asks_whose_definitions_and_whose_test_before_it_changes_the_project() {
    let folder = std::env::temp_dir().join(format!("rspice-import-asks-{}", uuid::Uuid::new_v4()));
    for (name, saturation) in [("one", "1n"), ("two", "2n")] {
        let beside = folder.join(name);
        std::fs::create_dir_all(&beside).expect("a folder of its own");
        std::fs::write(
            beside.join("parts.lib"),
            format!(".model MYD D(Is={saturation})\n"),
        )
        .expect("model file");
        std::fs::write(
            beside.join(format!("{name}.asc")),
            "Version 4\nSHEET 1 880 680\nWIRE 96 96 32 96\n\
             FLAG 32 176 0\nFLAG 96 160 0\n\
             SYMBOL voltage 32 80 R0\nSYMATTR InstName V1\nSYMATTR Value 0.3\n\
             SYMBOL diode 80 96 R0\nSYMATTR InstName D1\nSYMATTR Value MYD\n\
             TEXT 32 240 Left 2 !.op\\n.lib parts.lib\n",
        )
        .expect("schematic");
    }
    let mut replay = Replay::new();
    let import = |replay: &mut Replay, name: &str| {
        let file = folder.join(name).join(format!("{name}.asc"));
        import_or_ask(&mut replay.app, file, ForeignTool::Ltspice).expect("the drawing reads");
        replay.app.state.shell.import_form.is_some()
    };
    // The top drawing, the active test and the model files of the project.
    let project = |replay: &Replay| {
        let model = &replay.app.state.model;
        (
            model.workspace.content.simulation_root_reference().cell,
            model.sim_setup.active_plan_name().to_owned(),
            model
                .model_library_manager
                .libraries_sorted()
                .iter()
                .map(|library| library.name.clone())
                .collect::<Vec<_>>(),
        )
    };

    assert!(
        !import(&mut replay, "one"),
        "an empty project has nothing to ask about"
    );
    let before = project(&replay);
    assert_eq!((before.0.as_str(), before.1.as_str()), ("one", "one"));

    assert!(import(&mut replay, "two"), "the second drawing asks");
    replay.click("Cancel", Role::Button);
    assert!(replay.app.state.shell.import_form.is_none());
    assert_eq!(project(&replay), before, "Cancel imports nothing");

    assert!(import(&mut replay, "two"));
    replay.click("The project's definitions", Role::RadioButton);
    replay.click("\u{201c}one\u{201d}, as it does now", Role::RadioButton);
    replay.click("Import", Role::Button);
    assert!(replay.app.state.shell.import_form.is_none());
    let after = project(&replay);
    assert_eq!((after.0.as_str(), after.1.as_str()), ("one", "one"));
    assert_eq!(after.2.len(), before.2.len() + 1, "{:?}", after.2);

    let model = &mut replay.app.state.model;
    let library = model.workspace.content.active_view.library.clone();
    model
        .set_project_top(&library, "two")
        .expect("the second drawing is in the project");
    let deck = SimulationController::prepare_design_netlist_for_export(model)
        .expect("the second drawing netlists")
        .netlist
        .to_ascii_uppercase();
    std::fs::remove_dir_all(&folder).ok();
    assert!(
        deck.contains("IS=1N") && !deck.contains("IS=2N"),
        "the diode is the project's\n{deck}"
    );
}

/// Two imported drawings, each with a test of its own, run as the project's
/// enabled tests: each run solves its own test's drawing, whichever drawing
/// is open and whichever is the project's top cell. A signal of the first
/// one's run, shown on the schematic from the second's drawing, opens the
/// drawing the run solved.
#[test]
fn the_enabled_tests_run_each_on_its_own_drawing() {
    use crate::workbench::workflows::foreign_schematic_workflow::{
        ImportAnswer, import_foreign_schematic_file,
    };
    use rspice_app_results::workbench::commands::schematic_cross_probe::ShowSignalOnSchematic;

    let folder = std::env::temp_dir().join(format!("rspice-two-tests-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&folder).expect("drawing folder");
    let drawings = [("one", 1e3), ("two", 4e3)];
    let mut app = crate::workbench::RSpiceApp::test_instance();
    app.state.open_project_session();
    for (name, resistance) in drawings {
        let file = folder.join(format!("{name}.asc"));
        std::fs::write(
            &file,
            format!(
                "Version 4\nSHEET 1 880 680\nWIRE 192 96 32 96\n\
                 FLAG 32 176 0\nFLAG 192 176 0\nFLAG 192 96 out\n\
                 SYMBOL voltage 32 80 R0\nSYMATTR InstName V1\nSYMATTR Value 2\n\
                 SYMBOL res 176 80 R0\nSYMATTR InstName R1\nSYMATTR Value {resistance}\n\
                 TEXT 32 240 Left 2 !.op\n"
            ),
        )
        .expect("schematic");
        import_foreign_schematic_file(&mut app, &file, ForeignTool::Ltspice, &mut |_| {
            ImportAnswer::Project
        })
        .expect("the schematic imports");
    }
    std::fs::remove_dir_all(&folder).ok();
    let model = &app.state.model;
    assert_eq!(model.workspace.content.project.top_cell, "one");
    assert_eq!(model.workspace.content.active_view.cell, "two");
    let tests = drawings.map(|(name, _)| {
        let setup = &model.sim_setup;
        if setup.active_plan_name().as_str() == name {
            return setup.stable_analysis_plan().expect("a test is open").id();
        }
        setup
            .inactive_plans()
            .iter()
            .find(|plan| plan.name().as_str() == name)
            .unwrap_or_else(|| panic!("the drawing {name} brought a test"))
            .id()
    });

    app.simulation_controller
        .update(&mut app.state, &*app.export_workflow_io);
    app.simulation_controller
        .prepare_and_start_tests(&mut app.state, &tests)
        .expect("each test prepares on its own drawing");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let finished = |app: &crate::workbench::RSpiceApp| {
        app.simulation_controller.active_campaign.is_none()
            && app
                .state
                .model
                .simulation
                .retained
                .runs
                .iter()
                .all(|run| run.lifecycle.is_terminal())
    };
    while !finished(&app) {
        assert!(
            std::time::Instant::now() < deadline,
            "the tests never ended"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
        app.simulation_controller
            .update(&mut app.state, &*app.export_workflow_io);
    }

    for (test, (name, resistance)) in tests.into_iter().zip(drawings) {
        let runs = &app.state.model.simulation.retained.runs;
        let index = runs
            .iter()
            .position(|run| {
                run.prepared_receipt()
                    .is_some_and(|receipt| receipt.simulation_plan_id() == Some(test))
            })
            .unwrap_or_else(|| panic!("the test {name} ran"));
        assert!(app.state.model.simulation.select_run(index));
        let run = app.state.model.simulation.active_run().expect("a run");
        assert!(run.success, "{name}: {:?}", run.analyses);
        let current = run
            .analyses
            .iter()
            .find_map(|analysis| analysis.dc_op.as_ref())
            .expect("the run retained its operating point")
            .branch_currents
            .iter()
            .find(|value| value.name.to_ascii_lowercase().contains("v1"))
            .expect("the current of V1")
            .value
            .abs();
        let expected = 2.0 / resistance;
        assert!(
            (current / expected - 1.0).abs() < 1e-6,
            "{name}: {current} against {expected}"
        );
    }

    let shown = app
        .state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .position(|run| {
            run.prepared_receipt()
                .is_some_and(|receipt| receipt.simulation_plan_id() == Some(tests[0]))
        })
        .expect("the first test ran");
    assert!(app.state.model.simulation.select_run(shown));
    app.state.workbench.outbox.push(ShowSignalOnSchematic {
        signal: "V(out)".to_owned(),
        scope: rspice_app_state::state::InstancePath::root(),
        from: "V(out)".to_owned(),
    });
    app.after_contribution();
    assert_eq!(app.state.model.workspace.content.active_view.cell, "one");
}
