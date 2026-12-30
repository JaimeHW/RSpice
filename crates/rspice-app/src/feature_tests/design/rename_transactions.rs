//! Rename transactions committed through a whole application: one undo entry per
//! rename, refusals that leave the design and its history alone.

#![cfg(not(target_arch = "wasm32"))]

use crate::workbench::app::RSpiceApp;
use rspice_app_state::product::{ObjectRevision, SavedOutputId, SimulationPlanId};
use rspice_app_state::state::{
    CellViewRef, ComponentType, ConfigurationSetId, Point, SchematicSnapshot, SchematicState,
};
use rspice_app_state::state::{
    Component, ConfigurationBlackBoxPolicy, ConfigurationModelProfile, ConfigurationSetDefinition,
    SavedOutput, SavedOutputCompatibility, SchematicProbe, UnresolvedBindingPolicy,
};
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_simulation_contract::cost_probe::{Derivation, count, reset};

fn assert_reference(
    app: &RSpiceApp,
    configuration: ConfigurationSetId,
    plan: SimulationPlanId,
    name: &str,
) {
    assert_eq!(
        app.state.model.schematic.document().components[0].name,
        name
    );
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .configuration_sets
            .find(configuration)
            .unwrap()
            .dut_path(),
        format!("/{name}")
    );
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .plan_data(plan)
            .unwrap()
            .saved_outputs[0]
            .source_expression,
        format!("I({name})")
    );
    assert_eq!(
        app.state.model.schematic.document().probes[0]
            .source_expression
            .as_deref(),
        Some(format!("I({name})").as_str())
    );
}

#[test]
fn rename_undo_redo_carries_live_bindings_and_advances_revisions() {
    let (mut app, expected, configuration, plan) = fixture();
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(expected.id);
    let output_id = app
        .state
        .model
        .workspace
        .content
        .plan_data(plan)
        .unwrap()
        .saved_outputs[0]
        .id;
    assert!(
        app.state
            .model
            .rename_component_transaction(&expected, "V9".to_owned())
            .unwrap()
    );
    assert_reference(&app, configuration, plan, "V9");
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .components
            .contains(&expected.id)
    );
    app.execute_command_key(ids::UNDO);
    assert_reference(&app, configuration, plan, "V1");
    assert!(!app.state.model.schematic.can_undo());
    assert!(app.state.model.project_undo_sequence().is_none());
    app.execute_command_key(ids::REDO);
    assert_reference(&app, configuration, plan, "V9");
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .configuration_sets
            .find(configuration)
            .unwrap()
            .revision(),
        4
    );
    let output = &app
        .state
        .model
        .workspace
        .content
        .plan_data(plan)
        .unwrap()
        .saved_outputs[0];
    assert_eq!(output.id, output_id);
    assert_eq!(output.revision, ObjectRevision::new(4).unwrap());
    assert_eq!(
        app.state.model.schematic.document().probes[0].saved_output_id,
        Some(output_id)
    );
}

#[test]
fn undo_preserves_unrelated_outputs_and_current_output_metadata() {
    let (mut app, expected, configuration, plan) = fixture();
    app.state
        .model
        .rename_component_transaction(&expected, "V9".to_owned())
        .unwrap();
    let payload = app
        .state
        .model
        .workspace
        .content
        .plan_data_mut(plan)
        .unwrap();
    payload.saved_outputs[0].name = "reviewed current".to_owned();
    payload.saved_outputs[0].revision = payload.saved_outputs[0].revision.next().unwrap();
    let mut unrelated = payload.saved_outputs[0].clone();
    unrelated.id = SavedOutputId::new();
    unrelated.name = "unrelated".to_owned();
    unrelated.source_expression = "V(out)".to_owned();
    payload.saved_outputs.push(unrelated.clone());
    app.execute_command_key(ids::UNDO);
    assert_reference(&app, configuration, plan, "V1");
    let payload = app.state.model.workspace.content.plan_data(plan).unwrap();
    assert_eq!(payload.saved_outputs[0].name, "reviewed current");
    assert_eq!(
        payload.saved_outputs[0].revision,
        ObjectRevision::new(4).unwrap()
    );
    assert_eq!(payload.saved_outputs[1], unrelated);
}

#[test]
fn history_refusal_keeps_the_transaction_available_for_retry() {
    let (mut app, expected, configuration, plan) = fixture();
    app.state
        .model
        .rename_component_transaction(&expected, "V9".to_owned())
        .unwrap();
    let sequence = app.state.model.project_undo_sequence();
    let revision = app
        .state
        .model
        .workspace
        .content
        .plan_data(plan)
        .unwrap()
        .saved_outputs[0]
        .revision;
    app.state
        .model
        .workspace
        .content
        .plan_data_mut(plan)
        .unwrap()
        .saved_outputs[0]
        .revision = ObjectRevision::new(u64::MAX).unwrap();
    assert!(app.state.undo_project_design().is_err());
    assert_reference(&app, configuration, plan, "V9");
    assert_eq!(sequence, app.state.model.project_undo_sequence());
    app.state
        .model
        .workspace
        .content
        .plan_data_mut(plan)
        .unwrap()
        .saved_outputs[0]
        .revision = revision;
    app.execute_command_key(ids::UNDO);
    assert_reference(&app, configuration, plan, "V1");
}

#[test]
fn undo_does_not_cross_a_blocked_rename_into_older_local_history() {
    let (mut app, expected, _, plan) = fixture();
    app.state
        .model
        .schematic
        .with_undo("change value", |schematic| {
            schematic.document_mut_for_test().components[0].value = "2".to_owned();
        });
    let mut expected = expected;
    expected.value = "2".to_owned();
    app.state
        .model
        .rename_component_transaction(&expected, "V9".to_owned())
        .unwrap();
    app.state
        .model
        .workspace
        .content
        .plan_data_mut(plan)
        .unwrap()
        .saved_outputs[0]
        .source_expression = "I(V_other)".to_owned();
    let snapshot = SchematicSnapshot::capture(app.state.model.schematic.document());
    let sequence = app.state.model.project_undo_sequence();
    app.execute_command_key(ids::UNDO);
    assert!(snapshot.is_equal_document(app.state.model.schematic.document()));
    assert_eq!(sequence, app.state.model.project_undo_sequence());
    assert!(
        app.state.model.schematic.can_undo(),
        "the older value edit was not consumed"
    );
}

#[test]
fn local_edit_and_project_rename_follow_one_global_history_order() {
    let (mut app, expected, configuration, plan) = fixture();
    app.state
        .model
        .rename_component_transaction(&expected, "V9".to_owned())
        .unwrap();
    app.state
        .model
        .schematic
        .with_undo("change value", |schematic| {
            schematic.document_mut_for_test().components[0].value = "2".to_owned();
        });
    app.execute_command_key(ids::UNDO);
    assert_reference(&app, configuration, plan, "V9");
    assert_eq!(
        app.state.model.schematic.document().components[0].value,
        expected.value
    );
    app.execute_command_key(ids::UNDO);
    assert_reference(&app, configuration, plan, "V1");
    app.execute_command_key(ids::REDO);
    assert_reference(&app, configuration, plan, "V9");
    app.execute_command_key(ids::REDO);
    assert_eq!(
        app.state.model.schematic.document().components[0].value,
        "2"
    );
    assert_reference(&app, configuration, plan, "V9");
}

/// A setup step holds the names the test gave when it was made. The steps
/// made before a rename of the part a test sweeps wait while the rename
/// stands, are undone in their order once it is undone, the name as it was
/// typed, and Redo makes every step again on both sides of the rename.
#[test]
fn undo_goes_on_through_a_rename_to_the_setup_steps_before_it() {
    use rspice_app_state::workbench::app_state::design_history::SetupParts;
    use rspice_simulation_contract::analysis_draft::AnalysisDraft;
    use rspice_simulation_contract::analysis_kind::AnalysisKind;

    let (mut app, expected, ..) = fixture();
    let sweep = |app: &mut RSpiceApp, change: &dyn Fn(&mut String, &mut String)| {
        let plan = app.state.model.sim_setup.stable_analysis_plan_mut();
        let plan = plan.expect("a test is open");
        let dc = plan
            .instances()
            .iter()
            .find(|instance| matches!(instance.draft(), AnalysisDraft::DcSweep(_)))
            .expect("the test sweeps V1")
            .id();
        plan.edit(dc, |draft| {
            if let AnalysisDraft::DcSweep(sweep) = draft {
                change(&mut sweep.source, &mut sweep.stop);
            }
        })
        .expect("the sweep takes its fields");
    };
    let shown = |app: &RSpiceApp| {
        let plan = app.state.model.sim_setup.stable_analysis_plan();
        plan.expect("a test is open")
            .instances()
            .iter()
            .find_map(|instance| match instance.draft() {
                AnalysisDraft::DcSweep(sweep) => {
                    Some(format!("{} to {}", sweep.source, sweep.stop))
                }
                _ => None,
            })
            .expect("the test sweeps V1")
    };
    let set_stop = |app: &mut RSpiceApp, to: &str| {
        let step = app.state.model.setup_snapshot(SetupParts::ANALYSES);
        sweep(app, &|_, stop| to.clone_into(stop));
        app.state.model.record_setup_change("Analyses", step);
    };
    app.state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a test is open")
        .insert(AnalysisKind::DcSweep)
        .expect("the test takes a sweep");
    sweep(&mut app, &|source, stop| {
        "v1".clone_into(source);
        "1".clone_into(stop);
    });
    set_stop(&mut app, "2");
    set_stop(&mut app, "3");
    app.state
        .model
        .rename_component_transaction(&expected, "V9".to_owned())
        .unwrap();
    set_stop(&mut app, "4");
    let made = ["v1 to 1", "v1 to 2", "v1 to 3", "V9 to 3", "V9 to 4"];
    assert_eq!(shown(&app), made[4]);
    for held in made[..4].iter().rev() {
        app.execute_command_key(ids::UNDO);
        assert_eq!(shown(&app), *held);
    }
    for held in &made[1..] {
        app.execute_command_key(ids::REDO);
        assert_eq!(shown(&app), *held);
    }
}

/// A long run of renames takes nothing from the drawing work before it: each
/// keeps about what it changed, so forty of them fit in the memory of a few
/// copies of the drawing, and Undo goes back through them all to the edit
/// before the first.
#[test]
fn undo_goes_back_through_forty_renames_to_the_drawing_step_before_them() {
    let (mut app, expected, configuration, plan) = fixture();
    let schematic = &mut app.state.model.schematic;
    schematic.with_undo("place resistors", |schematic| {
        for at in 0..400 {
            let place = Point::new(1000 + 40 * (at % 20), 1000 + 40 * (at / 20));
            schematic.add_component(ComponentType::Resistor, place);
        }
    });
    let placed = schematic.document().components.len();
    for at in 0..40 {
        let part = app.state.model.schematic.document().components[0].clone();
        app.state
            .model
            .rename_component_transaction(&part, format!("V{}", 10 + at))
            .unwrap();
    }
    let drawing = rspice_design::schematic::kept::held_bytes(app.state.model.schematic.document());
    let symbols = &mut app.state.design.symbol.history;
    app.state.model.keep_histories_within(symbols, 8 * drawing);

    for _ in 0..40 {
        app.execute_command_key(ids::UNDO);
    }
    assert_reference(&app, configuration, plan, "V1");
    assert_eq!(
        app.state.model.schematic.document().components.len(),
        placed
    );
    app.execute_command_key(ids::UNDO);
    assert_eq!(app.state.model.schematic.document().components[0], expected);
    assert_eq!(
        app.state.model.schematic.document().components.len(),
        placed - 400
    );
}

/// Every frame asks whether Undo can be taken, which compares every drawing
/// the step holds: it is compared once, and again only once something the step
/// reads has changed.
#[test]
fn whether_a_rename_can_be_undone_is_compared_once_until_something_changes() {
    let (mut app, expected, _, _) = fixture();
    let model = &mut app.state.model;
    model
        .rename_component_transaction(&expected, "V9".to_owned())
        .unwrap();
    let asked = |model: &rspice_app_state::workbench::app_state::model::Model| {
        reset();
        let answers = [(); 4].map(|()| {
            (
                model.can_undo_project_design(),
                model.project_step_document_changed(true),
            )
        });
        assert_eq!(answers, [answers[0]; 4]);
        (answers[0], count(Derivation::ProjectStepStanding))
    };
    assert_eq!(asked(model), ((true, false), 1));
    assert_eq!(asked(model), ((true, false), 0), "nothing changed");

    model.schematic.document_mut_for_test().components[0].value = "7".to_owned();
    assert_eq!(asked(model), ((false, true), 1), "the drawing was edited");
    model.schematic.document_mut_for_test().components[0].value = expected.value.clone();
    assert_eq!(asked(model), ((true, false), 1), "and put back");

    model.schematic.session.read_only = true;
    assert_eq!(
        asked(model),
        ((false, false), 1),
        "the drawing takes no edit"
    );
    model.schematic.session.read_only = false;

    app.execute_command_key(ids::UNDO);
    let model = &app.state.model;
    assert!(model.can_redo_project_design());
    reset();
    assert!(model.can_redo_project_design());
    assert_eq!(count(Derivation::ProjectStepStanding), 0);
}

#[test]
fn rename_starts_a_new_history_branch_without_stale_local_redo() {
    let (mut app, expected, configuration, plan) = fixture();
    app.state
        .model
        .schematic
        .with_undo("change value", |schematic| {
            schematic.document_mut_for_test().components[0].value = "2".to_owned();
        });
    app.execute_command_key(ids::UNDO);
    assert!(app.state.model.schematic.can_redo());
    app.state
        .model
        .rename_component_transaction(&expected, "V9".to_owned())
        .unwrap();
    assert!(!app.state.model.schematic.can_redo());
    app.execute_command_key(ids::REDO);
    assert_reference(&app, configuration, plan, "V9");
    assert_eq!(
        app.state.model.schematic.document().components[0].value,
        expected.value
    );
}

#[test]
fn switching_documents_does_not_redirect_rename_history() {
    let (mut app, expected, configuration, plan) = fixture();
    let owner = app
        .state
        .model
        .workspace
        .content
        .active_schematic_reference();
    app.state
        .model
        .rename_component_transaction(&expected, "V9".to_owned())
        .unwrap();
    let other = CellViewRef::new("work", "other", "schematic");
    app.state
        .model
        .workspace
        .activate_view(other.clone(), rspice_app_state::state::ViewType::Schematic);
    app.state.model.schematic = SchematicState::default();
    app.state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(50, 50));
    let other_snapshot = SchematicSnapshot::capture(app.state.model.schematic.document());
    app.execute_command_key(ids::UNDO);
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .active_schematic_reference(),
        owner
    );
    assert_reference(&app, configuration, plan, "V1");
    assert!(other_snapshot.is_equal_document(
        app.state.model.workspace.content.schematic_buffers[&other.key()].document()
    ));
    app.execute_command_key(ids::REDO);
    assert_reference(&app, configuration, plan, "V9");
    assert!(other_snapshot.is_equal_document(
        app.state.model.workspace.content.schematic_buffers[&other.key()].document()
    ));
}

#[test]
fn active_and_inactive_plan_references_survive_native_save_and_reopen() {
    use rspice_app_services::workbench::lifecycle::project_lifecycle::{
        self, DestinationAuthority, SaveScope,
    };

    let (mut app, expected, configuration, first_plan) = fixture();
    // This test's voltage source is a primitive, not a hierarchical DUT.
    let mut definition = app
        .state
        .model
        .workspace
        .content
        .configuration_sets
        .find(configuration)
        .unwrap()
        .definition()
        .clone();
    definition.dut_path = "/".to_owned();
    app.state
        .model
        .workspace
        .content
        .configuration_sets
        .update(configuration, 1, definition)
        .unwrap();
    let mut source = app
        .state
        .model
        .workspace
        .content
        .plan_data(first_plan)
        .unwrap()
        .saved_outputs[0]
        .clone();
    source.id = SavedOutputId::new();
    let second_plan = app
        .state
        .model
        .sim_setup
        .create_plan("Second plan")
        .unwrap();
    app.state
        .model
        .workspace
        .content
        .add_saved_output(second_plan, source)
        .unwrap();
    app.state
        .model
        .rename_component_transaction(&expected, "V9".to_owned())
        .unwrap();
    app.state.model.sim_setup.activate_plan(first_plan).unwrap();
    let path = std::env::temp_dir().join(format!(
        "rspice-component-rename-{}.rspiceproj",
        uuid::Uuid::new_v4()
    ));
    for name in ["V9", "V1", "V9"] {
        project_lifecycle::save_native(
            &mut app.state,
            SaveScope::AllDocuments,
            &path,
            if path.exists() {
                DestinationAuthority::Canonical
            } else {
                DestinationAuthority::UserSelected
            },
        )
        .unwrap();
        let loaded = rspice_app_services::io::load_project_file(&path).unwrap();
        let schematic = &loaded.file.workspace.schematic_buffers
            [&loaded.file.workspace.active_schematic_reference().key()];
        assert_eq!(schematic.document().components[0].name, name);
        assert_eq!(
            schematic.document().probes[0].source_expression.as_deref(),
            Some(format!("I({name})").as_str())
        );
        for plan in [first_plan, second_plan] {
            assert_eq!(
                loaded.file.workspace.plan_data(plan).unwrap().saved_outputs[0].source_expression,
                format!("I({name})")
            );
        }
        if name == "V9" {
            app.execute_command_key(ids::UNDO);
        } else {
            app.execute_command_key(ids::REDO);
        }
    }
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("rspiceproj.bak"));
    let mut lock = path.into_os_string();
    lock.push(".rspice.lock");
    let _ = std::fs::remove_file(std::path::PathBuf::from(lock));
}

#[test]
fn a_same_spelled_instance_in_another_configuration_root_is_unchanged() {
    let (mut app, expected, configuration, plan) = fixture();
    let mut unrelated = app
        .state
        .model
        .workspace
        .content
        .configuration_sets
        .find(configuration)
        .unwrap()
        .definition()
        .clone();
    unrelated.name = "Another root".to_owned();
    unrelated.root.cell = "other".to_owned();
    let id = app
        .state
        .model
        .workspace
        .content
        .configuration_sets
        .create(unrelated)
        .unwrap();
    let original = app
        .state
        .model
        .workspace
        .content
        .configuration_sets
        .find(id)
        .unwrap()
        .clone();
    app.state
        .model
        .rename_component_transaction(&expected, "V9".to_owned())
        .unwrap();
    assert_reference(&app, configuration, plan, "V9");
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .configuration_sets
            .find(id),
        Some(&original)
    );
    app.execute_command_key(ids::UNDO);
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .configuration_sets
            .find(id),
        Some(&original)
    );
}

#[test]
fn imported_primitive_current_probes_follow_the_emitted_card_identity() {
    let (mut app, mut expected, _, plan) = fixture();
    expected.name = "bias".to_owned();
    app.state.model.schematic.document_mut_for_test().components[0] = expected.clone();
    app.state
        .model
        .workspace
        .content
        .plan_data_mut(plan)
        .unwrap()
        .saved_outputs[0]
        .source_expression = "I(Vbias)".to_owned();
    app.state.model.schematic.document_mut_for_test().probes[0].source_expression =
        Some("I(Vbias)".to_owned());
    app.state.model.schematic.document_mut_for_test().probes[0].reference = "I(Vbias)".to_owned();
    app.state
        .model
        .rename_component_transaction(&expected, "V9".to_owned())
        .unwrap();
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .plan_data(plan)
            .unwrap()
            .saved_outputs[0]
            .source_expression,
        "I(V9)"
    );
    assert_eq!(
        app.state.model.schematic.document().probes[0].reference,
        "I(V9)"
    );
    app.execute_command_key(ids::UNDO);
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .plan_data(plan)
            .unwrap()
            .saved_outputs[0]
            .source_expression,
        "I(Vbias)"
    );
    assert_eq!(
        app.state.model.schematic.document().components[0].name,
        "bias"
    );
}

pub(crate) fn fixture() -> (RSpiceApp, Component, ConfigurationSetId, SimulationPlanId) {
    let mut app = RSpiceApp::test_instance();
    app.state
        .model
        .schematic
        .add_component(ComponentType::VoltageSource, Point::origin());
    let expected = app.state.model.schematic.document().components[0].clone();
    let source = SavedOutput::new(
        "current",
        "I(V1)",
        SavedOutputCompatibility::AllCompatibleAnalyses,
    )
    .unwrap();
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .unwrap()
        .id();
    app.state
        .model
        .workspace
        .content
        .add_saved_output(plan, source.clone())
        .unwrap();
    let mut probe =
        SchematicProbe::new(100, Point::new(80, 20), "I(V1)", Some("I(V1)".to_owned())).unwrap();
    probe.bind_saved_output(plan, source.id);
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .probes
        .push(probe);
    let root = app
        .state
        .model
        .workspace
        .content
        .active_schematic_reference();
    let id = app
        .state
        .model
        .workspace
        .content
        .configuration_sets
        .create(ConfigurationSetDefinition {
            name: "Rename test".to_owned(),
            root,
            dut_path: "/V1".to_owned(),
            executable_view_policy: vec!["schematic".to_owned()],
            stop_views: Vec::new(),
            overrides: Vec::new(),
            owner: "test".to_owned(),
            unresolved_policy: UnresolvedBindingPolicy::BlockNetlist,
            black_box_policy: ConfigurationBlackBoxPolicy::MaterializedSourceBoundariesOnly,
            cell_bindings: Vec::new(),
            model_profile: ConfigurationModelProfile::ProjectRunSetSections,
        })
        .unwrap();
    app.state.model.schematic.session.is_dirty = false;
    app.state.model.workspace.content.project_metadata_dirty = false;
    (app, expected, id, plan)
}

#[test]
fn preparation_failure_never_publishes_any_owner_or_history() {
    for refusal in [
        "configuration revision",
        "output revision",
        "read only",
        "stale target",
        "duplicate",
    ] {
        let (mut app, expected, configuration, plan) = fixture();
        match refusal {
            "configuration revision" => {
                let mut json =
                    serde_json::to_value(&app.state.model.workspace.content.configuration_sets)
                        .unwrap();
                json["configurations"][0]["revision"] = serde_json::json!(u64::MAX);
                app.state.model.workspace.content.configuration_sets =
                    serde_json::from_value(json).unwrap();
            }
            "output revision" => {
                app.state
                    .model
                    .workspace
                    .content
                    .plan_data_mut(plan)
                    .unwrap()
                    .saved_outputs[0]
                    .revision = ObjectRevision::new(u64::MAX).unwrap()
            }
            "read only" => app.state.model.schematic.session.read_only = true,
            "stale target" => {
                app.state.model.schematic.document_mut_for_test().components[0].value =
                    "8".to_owned()
            }
            "duplicate" => {
                let id = app
                    .state
                    .model
                    .schematic
                    .add_component(ComponentType::VoltageSource, Point::new(100, 0));
                app.state
                    .model
                    .schematic
                    .document_mut_for_test()
                    .components
                    .iter_mut()
                    .find(|component| component.id == id)
                    .unwrap()
                    .name = "V9".to_owned();
            }
            _ => unreachable!(),
        }
        let before = SchematicSnapshot::capture(app.state.model.schematic.document());
        let catalog = app.state.model.workspace.content.configuration_sets.clone();
        let payloads = app
            .state
            .model
            .workspace
            .content
            .simulation_plan_payloads
            .clone();
        let dirty = app.state.model.schematic.session.is_dirty;
        let epoch = app.state.model.design_execution_epoch;
        let mut candidate = expected.clone();
        candidate.name = "V9".to_owned();
        candidate.value = "12".to_owned();
        candidate.params = "ac=1".to_owned();
        assert!(
            app.state
                .model
                .edit_component_transaction(&expected, candidate, "edit properties")
                .is_err(),
            "{refusal}"
        );
        assert!(
            before.is_equal_document(app.state.model.schematic.document()),
            "{refusal}"
        );
        assert_eq!(
            catalog,
            app.state.model.workspace.content.configuration_sets
        );
        assert_eq!(
            payloads,
            app.state.model.workspace.content.simulation_plan_payloads
        );
        assert_eq!(dirty, app.state.model.schematic.session.is_dirty);
        assert!(!app.state.model.workspace.content.project_metadata_dirty);
        assert_eq!(epoch, app.state.model.design_execution_epoch);
        assert!(app.state.model.project_undo_sequence().is_none());
        assert_eq!(
            app.state
                .model
                .workspace
                .content
                .configuration_sets
                .find(configuration)
                .unwrap()
                .dut_path(),
            "/V1"
        );
    }
}

#[test]
fn an_unchanged_name_preserves_authored_reference_spelling_and_history() {
    let (mut app, expected, _, _) = fixture();
    let id = app
        .state
        .model
        .schematic
        .add_component(ComponentType::Cccs, Point::new(100, 0));
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .unwrap()
        .params = "vref=v1".to_owned();
    let before = SchematicSnapshot::capture(app.state.model.schematic.document());
    let epoch = app.state.model.design_execution_epoch;
    assert!(
        !app.state
            .model
            .rename_component_transaction(&expected, expected.name.clone())
            .unwrap()
    );
    assert!(before.is_equal_document(app.state.model.schematic.document()));
    assert_eq!(app.state.model.design_execution_epoch, epoch);
    assert!(app.state.model.project_undo_sequence().is_none());
    assert!(!app.state.model.workspace.content.project_metadata_dirty);
}
