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
