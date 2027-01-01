//! A test's stimulus choices through the real store: each one a step Undo
//! takes back, each one a change that makes the test's runs stale.

use super::*;
use rspice_design::schematic::component::Component;
use rspice_design::schematic::component_type::ComponentType;
use rspice_design::stimulus_library::definition::StimulusDefinition;
use rspice_simulation_contract::run_setup::TestSetup;
use rspice_simulation_contract::setup_compare;

/// A session whose testbench draws `VIN`, a pulse source, beside a library
/// holding a step and a chirp; with VIN's component id and the two stimuli.
fn bench() -> (Model, u64, StimulusId, StimulusId) {
    let mut model = Model::session_start();
    let mut vin = Component::new(
        41,
        ComponentType::VoltageSourcePulse,
        rspice_design_model::Point::new(0, 0),
    );
    vin.name = "VIN".to_owned();
    model.schematic.document_mut_for_test().components.push(vin);
    let library = &mut model.workspace.content.stimulus_library;
    let step =
        StimulusDefinition::new("vin_step", ComponentType::VoltageSourcePulse).expect("a stimulus");
    let chirp =
        StimulusDefinition::new("vin_chirp", ComponentType::VoltageSourceSin).expect("a stimulus");
    let ids = (step.id(), chirp.id());
    library.insert(step).expect("a fresh name");
    library.insert(chirp).expect("a fresh name");
    (model, 41, ids.0, ids.1)
}

/// The stimulus the open test drives VIN with, if it chooses one.
fn chosen(model: &Model) -> Option<StimulusId> {
    model
        .test_stimuli()
        .choices()
        .first()
        .map(|choice| choice.stimulus)
}

fn setup(model: &Model) -> TestSetup {
    let test = model.sim_setup.stable_analysis_plan().expect("a test").id();
    TestSetup::of(
        &model.sim_setup,
        &model.workspace.content.simulation_plan_payloads,
        test,
    )
    .expect("the test's setup")
}

/// Choosing, changing and dropping a choice are steps of the test's own
/// history: Undo gives back the choice before, Redo the one after.
#[test]
fn undo_gives_back_the_choice_before() {
    let (mut model, vin, step, chirp) = bench();
    assert_eq!(
        model.choose_test_stimulus(vin, step),
        Ok("This test drives VIN with vin_step.".to_owned())
    );
    model
        .choose_test_stimulus(vin, chirp)
        .expect("another stimulus");
    assert_eq!(chosen(&model), Some(chirp));
    model.clear_test_stimulus(vin).expect("as drawn");
    assert_eq!(chosen(&model), None);

    let undo = |model: &mut Model| {
        model
            .undo_simulation_setup()
            .expect("a step to undo")
            .expect("the step is undone");
    };
    undo(&mut model);
    assert_eq!(chosen(&model), Some(chirp), "as drawn undone");
    undo(&mut model);
    assert_eq!(chosen(&model), Some(step), "the change undone");
    undo(&mut model);
    assert_eq!(chosen(&model), None, "the first choice undone");
    model
        .redo_simulation_setup()
        .expect("a step to redo")
        .expect("the step is redone");
    assert_eq!(chosen(&model), Some(step));
}

/// A run made before a choice no longer computes what the test would: it
/// reads Stale, and the two setups differ on the Stimuli page.
#[test]
fn a_choice_makes_the_last_run_stale() {
    let (mut model, vin, step, _) = bench();
    let ran = setup(&model);
    model.choose_test_stimulus(vin, step).expect("a choice");
    let now = setup(&model);
    assert!(!setup_compare::compute_alike(&ran, &now));
    let silent = |_: &str| None;
    let line = |_: &rspice_simulation_contract::plan_model::AnalysisInstance,
                _: &rspice_simulation_contract::run_setup::TestSetup| String::new();
    let rows = setup_compare::setting_rows(
        &setup_compare::SetupSide {
            setup: &ran,
            value: &silent,
            stimulus: &|choice| model.choice_names(choice),
            outside: &|identity| model.name_outside_a_setup(identity),
        },
        &setup_compare::SetupSide {
            setup: &now,
            value: &silent,
            stimulus: &|choice| model.choice_names(choice),
            outside: &|identity| model.name_outside_a_setup(identity),
        },
        &line,
        false,
    );
    assert!(
        rows.iter()
            .any(|row| setup_compare::GROUPS[row.group] == "Stimuli"
                && row.setting == "VIN"
                && row.first.is_none()
                && row.second.as_deref() == Some("vin_step")),
        "{rows:?}"
    );
}

/// A choice needs a source on the testbench and a stimulus of its quantity;
/// a refused one changes nothing and records no step.
#[test]
fn a_choice_the_test_cannot_make_is_refused_in_words() {
    let (mut model, vin, _, _) = bench();
    let mut current =
        StimulusDefinition::new("bias", ComponentType::CurrentSource).expect("a stimulus");
    current.value = "1m".to_owned();
    let bias = current.id();
    model
        .workspace
        .content
        .stimulus_library
        .insert(current)
        .expect("a fresh name");
    let refused = model
        .choose_test_stimulus(vin, bias)
        .expect_err("a current stimulus for a voltage source");
    assert!(
        refused.contains("voltage") && refused.contains("bias"),
        "{refused}"
    );
    let refused = model
        .choose_test_stimulus(999, bias)
        .expect_err("no such source");
    assert!(refused.contains("not drawn on"), "{refused}");
    assert_eq!(chosen(&model), None);
    assert!(model.undo_simulation_setup().is_none());
}

/// A table file a source reads is part of the design a run keeps: the
/// digest moves when the file is rewritten, so a run of the old table is no
/// longer current. A frame never reads the file: it has no answer until the
/// file has been looked at, and the last one until it is looked at again.
#[test]
fn rewriting_a_table_a_source_reads_changes_the_design_a_run_keeps() {
    let (mut model, _, _, _) = bench();
    let file = std::env::temp_dir().join(format!(
        "rspice-design-table-{}-{}.csv",
        std::process::id(),
        line!()
    ));
    std::fs::write(&file, "0 0\n1m 1\n").expect("the table is written");
    let mut table = Component::new(
        42,
        ComponentType::VoltageSourcePwlFile,
        rspice_design_model::Point::new(0, 80),
    );
    table.name = "VTAB".to_owned();
    table.value = file.to_string_lossy().into_owned();
    model
        .schematic
        .document_mut_for_test()
        .components
        .push(table);
    let ran = |model: &Model| {
        let projection = model.plan_inspect_design_projection().expect("it projects");
        model.design_read(&projection, model.open_test_choices()).0
    };
    assert_eq!(model.test_design_digest(), None, "nothing has looked yet");
    model.look_at_table_files();
    let first = model.test_design_digest().expect("the design projects");
    assert_eq!(ran(&model), Some(first), "a run reads the same table");

    std::fs::write(&file, "0 0\n1m 2.5\n").expect("the table is rewritten");
    assert_eq!(model.test_design_digest(), Some(first));
    let now = ran(&model);
    assert_ne!(now, Some(first), "a run reads the file as it is");
    model.start_looking_at_table_files();
    while model.follow_table_files_look() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let _ = std::fs::remove_file(&file);
    assert_eq!(model.test_design_digest(), now);
}

/// A file only a stimulus names is looked at too. Once it is rewritten, every
/// picture drawn from it is drawn again; while it stands, none is.
#[test]
fn a_rewritten_data_file_of_a_stimulus_is_drawn_again() {
    let (mut model, _, _, _) = bench();
    let file = std::env::temp_dir().join(format!(
        "rspice-stimulus-table-{}-{}.csv",
        std::process::id(),
        line!()
    ));
    std::fs::write(&file, "0 0\n1m 1\n").expect("the table is written");
    let mut measured = StimulusDefinition::new("measured", ComponentType::VoltageSourcePwlFile)
        .expect("a stimulus");
    measured.value = file.to_string_lossy().into_owned();
    model
        .workspace
        .content
        .stimulus_library
        .insert(measured)
        .expect("a fresh name");
    let look = |model: &mut Model| {
        model.start_looking_at_table_files();
        while model.follow_table_files_look() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        model.stimulus_preview_timing().data_files
    };
    let drawn = look(&mut model);
    assert_eq!(look(&mut model), drawn);
    std::fs::write(&file, "0 0\n1m 2.5\n").expect("the table is rewritten");
    let changed = look(&mut model);
    let _ = std::fs::remove_file(&file);
    assert_ne!(changed, drawn);
}
