use super::*;
use crate::plan_model::AnalysisLifecycleState;
use crate::run_set::RunSetDimensionKind;
use rspice_vocabulary::product::AnalysisInstanceId;

fn new_setup() -> SimulationSetupDocument {
    SimulationSetupDocument {
        analysis_plan: Some(SimulationPlan::new()),
        run_set: crate::run_set::RunSetState::pvt_fixture_off(),
        ..SimulationSetupDocument::default()
    }
}

fn clone_instance_id(setup: &SimulationSetupDocument) -> AnalysisInstanceId {
    setup.analysis_plan.as_ref().unwrap().instances()[0].id()
}

#[test]
fn plan_names_are_trimmed_validated_and_case_insensitively_unique() {
    let name = SimulationPlanName::new("  Post-layout sweep  ").expect("name is valid");
    assert_eq!(name.as_str(), "Post-layout sweep");
    assert!(SimulationPlanName::new("\n").is_err());
    assert!(SimulationPlanName::new("a".repeat(97)).is_err());

    let mut setup = new_setup();
    let id = setup.analysis_plan.as_ref().unwrap().id();
    let error = setup
        .duplicate_plan(id, "DEFAULT TEST")
        .expect_err("names are unique without ASCII-case ambiguity");
    assert!(matches!(
        error,
        SimulationPlanCatalogError::DuplicateName(_)
    ));
}

#[test]
fn duplicating_opens_a_fresh_test_and_keeps_an_independent_source() {
    let mut setup = new_setup();
    let source_id = setup.analysis_plan.as_ref().unwrap().id();
    let source_instance_id = setup.analysis_plan.as_ref().unwrap().instances()[0].id();
    setup.options.reltol = 2.5e-5;
    setup.save_policy.levels = Some(7);
    setup
        .run_set
        .dimensions
        .iter_mut()
        .find(|dimension| dimension.kind() == RunSetDimensionKind::Supply)
        .unwrap()
        .target = crate::run_set::AxisTarget::Supply {
        sources: vec!["VDD".to_owned()],
    };
    setup
        .model_file_choices
        .push(rspice_model_library::ModelFileChoice {
            file: "foundry-models".to_owned(),
            enabled: true,
            sections: vec!["TT".to_owned()],
        });
    setup
        .analysis_plan
        .as_mut()
        .unwrap()
        .edit(source_instance_id, |draft| {
            let crate::analysis_draft::AnalysisDraft::Transient(draft) = draft else {
                panic!("expected transient");
            };
            draft.stop = "42u".to_owned();
        })
        .unwrap();

    let clone = setup
        .duplicate_plan(source_id, "Lab characterization · variant")
        .expect("the copy commits");
    let clone_id = clone.cloned_plan_id;

    assert_eq!(setup.plan_count(), 2);
    assert_eq!(
        setup.active_plan_name().as_str(),
        "Lab characterization · variant"
    );
    assert_eq!(setup.analysis_plan.as_ref().unwrap().id(), clone_id);
    assert_ne!(clone_id, source_id);
    assert_eq!(setup.options.reltol, 2.5e-5);
    assert_eq!(setup.save_policy.levels, Some(7));
    assert_eq!(clone.source_plan_id, source_id);
    assert_eq!(
        clone.analysis_identity_map,
        vec![(source_instance_id, clone_instance_id(&setup))]
    );
    let clone_instance = &setup.analysis_plan.as_ref().unwrap().instances()[0];
    assert_ne!(clone_instance.id(), source_instance_id);
    assert_eq!(clone_instance.lifecycle(), AnalysisLifecycleState::Draft);
    assert!(
        setup
            .analysis_plan
            .as_ref()
            .unwrap()
            .tombstones()
            .is_empty()
    );
    assert_eq!(setup.inactive_plans()[0].id(), source_id);
    assert_eq!(
        setup.inactive_plans()[0]
            .run_set()
            .dimensions
            .iter()
            .find(|dimension| dimension.kind() == RunSetDimensionKind::Supply)
            .unwrap()
            .target
            .supply_sources(),
        ["VDD".to_owned()]
    );
    assert_eq!(
        setup.inactive_plans()[0].model_file_choices()[0]
            .sections
            .first()
            .map(String::as_str),
        Some("TT")
    );
    setup
        .run_set
        .dimensions
        .iter_mut()
        .find(|dimension| dimension.kind() == RunSetDimensionKind::Supply)
        .unwrap()
        .target = crate::run_set::AxisTarget::Supply {
        sources: vec!["VCORE".to_owned()],
    };
    setup.model_file_choices[0].sections = vec!["FF".to_owned()];
    setup.save_policy.levels = Some(3);

    setup
        .activate_plan(source_id)
        .expect("source can be reactivated");
    assert_eq!(
        setup.active_plan_name().as_str(),
        SimulationPlanName::default().as_str()
    );
    assert_eq!(setup.analysis_plan.as_ref().unwrap().id(), source_id);
    assert_eq!(
        setup.analysis_plan.as_ref().unwrap().instances()[0].id(),
        source_instance_id
    );
    assert_eq!(setup.inactive_plans()[0].id(), clone_id);
    assert_eq!(
        setup
            .run_set
            .dimensions
            .iter()
            .find(|dimension| dimension.kind() == RunSetDimensionKind::Supply)
            .unwrap()
            .target
            .supply_sources(),
        ["VDD".to_owned()],
        "switching restores the source plan's independent run-set document"
    );
    assert_eq!(
        setup.model_file_choices[0]
            .sections
            .first()
            .map(String::as_str),
        Some("TT"),
        "switching restores the source plan's model section"
    );
    assert_eq!(setup.save_policy.levels, Some(7));
    assert_eq!(
        setup.inactive_plans()[0]
            .run_set()
            .dimensions
            .iter()
            .find(|dimension| dimension.kind() == RunSetDimensionKind::Supply)
            .unwrap()
            .target
            .supply_sources(),
        ["VCORE".to_owned()],
        "the clone retains its independently edited run set"
    );
    assert_eq!(
        setup.inactive_plans()[0].model_file_choices()[0]
            .sections
            .first()
            .map(String::as_str),
        Some("FF"),
        "the clone retains its independently edited model section"
    );
    assert_eq!(setup.inactive_plans()[0].save_policy().levels, Some(3));
}

#[test]
fn create_rename_and_activate_preserve_identity() {
    let mut setup = new_setup();
    let original_id = setup.analysis_plan.as_ref().unwrap().id();
    let created_id = setup
        .create_plan("Fresh characterization")
        .expect("fresh plan commits");
    assert_ne!(created_id, original_id);
    assert_eq!(setup.active_plan_name().as_str(), "Fresh characterization");
    assert!(setup.model_file_choices.is_empty());

    setup
        .rename_plan(original_id, "Renamed source")
        .expect("inactive rename preserves identity");
    assert_eq!(setup.inactive_plans()[0].name().as_str(), "Renamed source");
    assert_eq!(setup.inactive_plans()[0].id(), original_id);
    setup
        .activate_plan(original_id)
        .expect("the renamed test opens");
    assert_eq!(setup.analysis_plan.as_ref().unwrap().id(), original_id);
    assert_eq!(setup.active_plan_name().as_str(), "Renamed source");
}

/// Each plan keeps the cell it simulates and the configuration its design
/// runs under: switching plans swaps them with the rest of the plan, a copy
/// keeps them, a fresh plan simulates the project's top cell under the mark
/// for runs, and an export and a saved project carry them.
#[test]
fn a_plans_design_travels_with_the_plan() {
    use crate::design_configuration::{DesignConfiguration, PlanDesign};
    use rspice_design_model::cell_view::CellViewRef;
    use rspice_design_model::primitives::ConfigurationSetId;

    let stage = CellViewRef::new("user", "output_stage", "schematic");
    let extracted = PlanDesign {
        cell: Some(&stage),
        configuration: DesignConfiguration::Named(ConfigurationSetId::new()),
    };
    let mut setup = new_setup();
    let schematic_plan = setup.analysis_plan.as_ref().unwrap().id();
    let extracted_plan = setup.create_plan("Extracted").expect("fresh plan commits");
    assert_eq!(setup.design(), PlanDesign::default());
    setup.simulated_cell = extracted.cell.cloned();
    setup.design_configuration = extracted.configuration;

    setup
        .activate_plan(schematic_plan)
        .expect("the first plan activates");
    assert_eq!(setup.design(), PlanDesign::default());
    assert_eq!(setup.design_of_plan(extracted_plan), Some(extracted));
    let exported = setup
        .export_plan(extracted_plan)
        .expect("the stored plan exports");
    assert_eq!(exported.simulated_cell.as_ref(), extracted.cell);
    assert_eq!(exported.design_configuration, extracted.configuration);
    let saved = serde_json::to_string(&setup).expect("the setup is written");
    let mut setup: SimulationSetupDocument =
        serde_json::from_str(&saved).expect("the setup is read back");

    setup
        .activate_plan(extracted_plan)
        .expect("the second plan activates");
    assert_eq!(setup.design(), extracted);
    setup
        .duplicate_plan(extracted_plan, "Extracted copy")
        .expect("the copy commits");
    assert_eq!(setup.design(), extracted);
    setup
        .create_plan("Another")
        .expect("another fresh plan commits");
    assert_eq!(setup.design(), PlanDesign::default());
}

/// A cell given to one plan is that plan's alone, whichever plan is active,
/// and moves its revision, so a check made before it no longer stands.
#[test]
fn a_cell_is_given_to_one_plan() {
    use rspice_design_model::cell_view::CellViewRef;

    let stage = CellViewRef::new("user", "output_stage", "schematic");
    let mut setup = new_setup();
    let first = setup.analysis_plan.as_ref().unwrap().id();
    let second = setup.create_plan("Second").expect("fresh plan commits");
    let revision = setup.inactive_plans()[0].revision();

    setup
        .set_plan_simulated_cell(
            first,
            Some(stage.clone()),
            "The test simulates output_stage.",
        )
        .expect("a stored plan takes a cell");
    assert_eq!(
        setup.design_of_plan(first).and_then(|design| design.cell),
        Some(&stage)
    );
    assert_eq!(setup.design_of_plan(second).unwrap().cell, None);
    assert!(setup.inactive_plans()[0].revision() > revision);

    setup
        .set_plan_simulated_cell(
            second,
            Some(stage.clone()),
            "The test simulates output_stage.",
        )
        .expect("the active plan takes a cell");
    assert_eq!(setup.design().cell, Some(&stage));
}

fn names(setup: &SimulationSetupDocument) -> Vec<String> {
    setup
        .plan_order()
        .into_iter()
        .map(|id| setup.plan_name(id).expect("listed").to_string())
        .collect()
}

/// A new test joins the list at its end, opening another test leaves every
/// test where it stood, and a moved test takes its new place with the
/// others in order around it.
#[test]
fn the_tests_keep_their_places_when_another_is_opened() {
    let mut setup = new_setup();
    let first = setup.analysis_plan.as_ref().unwrap().id();
    setup.rename_plan(first, "ota_ac").unwrap();
    let second = setup.create_plan("ota_tran").unwrap();
    let third = setup.create_plan("ota_pvt").unwrap();
    assert_eq!(names(&setup), ["ota_ac", "ota_tran", "ota_pvt"]);

    setup.activate_plan(first).unwrap();
    assert_eq!(names(&setup), ["ota_ac", "ota_tran", "ota_pvt"]);
    setup.activate_plan(second).unwrap();
    assert_eq!(names(&setup), ["ota_ac", "ota_tran", "ota_pvt"]);

    assert_eq!(setup.move_plan(third, 0).unwrap(), 2);
    assert_eq!(names(&setup), ["ota_pvt", "ota_ac", "ota_tran"]);
    assert_eq!(setup.analysis_plan.as_ref().unwrap().id(), second);
    assert!(matches!(
        setup.move_plan(third, 3),
        Err(SimulationPlanCatalogError::PositionOutOfRange(3))
    ));

    let saved = serde_json::to_string(&setup).unwrap();
    let restored: SimulationSetupDocument = serde_json::from_str(&saved).unwrap();
    assert_eq!(names(&restored), ["ota_pvt", "ota_ac", "ota_tran"]);
}

/// Deleting the open test opens the one after it, a deleted test is held
/// whole and goes back where it stood, open again, and the project's only
/// test is never deleted.
#[test]
fn a_deleted_test_goes_back_where_it_stood() {
    let mut setup = new_setup();
    let first = setup.analysis_plan.as_ref().unwrap().id();
    setup.rename_plan(first, "ota_ac").unwrap();
    let second = setup.create_plan("ota_tran").unwrap();
    setup.options.reltol = 1e-4;
    let third = setup.create_plan("ota_pvt").unwrap();
    setup.activate_plan(second).unwrap();

    let removed = setup.remove_plan(second).expect("the open test deletes");
    assert_eq!(removed.position, 1);
    assert!(removed.was_active);
    assert_eq!(names(&setup), ["ota_ac", "ota_pvt"]);
    assert_eq!(setup.analysis_plan.as_ref().unwrap().id(), third);

    setup.restore_removed_plan(removed).expect("it goes back");
    assert_eq!(names(&setup), ["ota_ac", "ota_tran", "ota_pvt"]);
    assert_eq!(setup.analysis_plan.as_ref().unwrap().id(), second);
    assert_eq!(setup.options.reltol, 1e-4, "its setup came back with it");

    let last = setup.remove_plan(third).expect("the last row deletes");
    assert_eq!(last.position, 2);
    assert!(!last.was_active);
    setup.remove_plan(first).unwrap();
    assert!(matches!(
        setup.remove_plan(second),
        Err(SimulationPlanCatalogError::LastPlan)
    ));
}

/// A duplicate copies every part of the setup, stands right after the test
/// it copies, opens, and owns identities of its own.
#[test]
fn a_duplicate_copies_every_part_of_the_setup() {
    use crate::design_configuration::DesignConfiguration;
    use rspice_design_model::primitives::ConfigurationSetId;

    let mut setup = new_setup();
    let source = setup.analysis_plan.as_ref().unwrap().id();
    let source_instance = clone_instance_id(&setup);
    setup.rename_plan(source, "ota_ac").unwrap();
    setup.options.reltol = 2.5e-5;
    setup.save_policy.levels = Some(7);
    setup.reference_pvt.temperature_celsius = 85.0;
    setup.simulated_cell = Some(rspice_design_model::cell_view::CellViewRef::new(
        "user",
        "ota_bench",
        "schematic",
    ));
    setup.design_configuration = DesignConfiguration::Named(ConfigurationSetId::new());
    setup
        .model_file_choices
        .push(rspice_model_library::ModelFileChoice {
            file: "foundry-models".to_owned(),
            enabled: false,
            sections: vec!["TT".to_owned()],
        });
    setup.run_set.dimensions[0].enabled = !setup.run_set.dimensions[0].enabled;
    setup.set_plan_enabled(source, false).unwrap();
    let expected = serde_json::to_value(setup.export_plan(source).unwrap()).unwrap();
    setup.create_plan("ota_tran").unwrap();

    let outcome = setup
        .duplicate_plan(source, "ota_ac copy")
        .expect("an inactive test duplicates");
    assert_eq!(names(&setup), ["ota_ac", "ota_ac copy", "ota_tran"]);
    let copy = outcome.cloned_plan_id;
    assert_eq!(setup.analysis_plan.as_ref().unwrap().id(), copy);
    assert_ne!(copy, source);
    assert_ne!(clone_instance_id(&setup), source_instance);
    assert_eq!(
        outcome.analysis_identity_map,
        vec![(source_instance, clone_instance_id(&setup))]
    );
    assert_eq!(setup.plan_enabled(copy), Some(false));

    // Every stored part reads the same but the name and the identities.
    let mut copied = serde_json::to_value(setup.export_plan(copy).unwrap()).unwrap();
    let mut expected = expected;
    for document in [&mut copied, &mut expected] {
        let object = document.as_object_mut().unwrap();
        for key in ["source_plan_id", "source_revision", "name", "analysis_plan"] {
            object.remove(key);
        }
    }
    assert_eq!(copied, expected);
    assert!(matches!(
        setup.duplicate_plan(source, "OTA_TRAN"),
        Err(SimulationPlanCatalogError::DuplicateName(_))
    ));
}

/// A test left out of the enabled tests stays out while another is open and
/// once it is opened again, and the project file keeps it out.
/// A name for a new test is the one asked for, else the first numbered one
/// no test holds, whatever its case.
#[test]
fn an_unused_name_is_numbered_past_the_ones_taken() {
    let mut setup = new_setup();
    let first = setup.analysis_plan.as_ref().unwrap().id();
    setup.rename_plan(first, "Test").unwrap();
    assert_eq!(setup.unused_plan_name("ota_ac"), "ota_ac");
    assert_eq!(setup.unused_plan_name("test"), "test 2");
    setup.create_plan("Test 2").unwrap();
    assert_eq!(setup.unused_plan_name("Test"), "Test 3");
    assert_eq!(setup.unused_plan_name("  "), "Test 3");
    let long = "x".repeat(200);
    let name = setup.unused_plan_name(&long);
    assert_eq!(name.chars().count(), 96);
    setup.create_plan(&name).unwrap();
    let next = setup.unused_plan_name(&long);
    assert!(next.ends_with(" 2") && next.chars().count() == 96, "{next}");
}

#[test]
fn a_disabled_test_stays_out_wherever_it_is() {
    let mut setup = new_setup();
    let first = setup.analysis_plan.as_ref().unwrap().id();
    let second = setup.create_plan("ota_tran").unwrap();
    assert_eq!(setup.plan_enabled(second), Some(true));
    assert!(setup.set_plan_enabled(second, false).unwrap());
    setup.activate_plan(first).unwrap();
    assert_eq!(setup.plan_enabled(second), Some(false));
    assert_eq!(setup.plan_enabled(first), Some(true));

    let saved = serde_json::to_string(&setup).unwrap();
    let mut restored: SimulationSetupDocument = serde_json::from_str(&saved).unwrap();
    restored.activate_plan(second).unwrap();
    assert_eq!(restored.plan_enabled(second), Some(false));
    assert_eq!(restored.plan_enabled(first), Some(true));
}

fn shared(name: &str, expression: &str) -> crate::design_variable::DesignVariable {
    crate::design_variable::DesignVariable::new(
        name,
        expression,
        crate::design_variable_quantity::DesignVariableQuantity::Dimensionless,
        "",
        None,
        false,
    )
    .expect("a well-formed variable")
}

/// The shared variables belong to the tests list: opening, adding and
/// duplicating tests leaves them as they are, and each test's revision moves
/// when what it runs with changes outside its own setup.
#[test]
fn the_shared_variables_stay_whichever_test_is_open() {
    let mut setup = new_setup();
    let first = setup.analysis_plan.as_ref().unwrap().id();
    let vdd = shared("VDD", "1.8");
    setup.shared_variables = vec![vdd.clone()];
    let second = setup.create_plan("Second").expect("a fresh test commits");
    setup.activate_plan(first).expect("the first test opens");
    setup
        .duplicate_plan(first, "Copy")
        .expect("the copy commits");
    assert_eq!(setup.shared_variables, [vdd]);

    let stored_revision = |setup: &SimulationSetupDocument| {
        setup
            .inactive_plans()
            .iter()
            .find(|plan| plan.id() == second)
            .unwrap()
            .revision()
    };
    let before = stored_revision(&setup);
    setup
        .commit_plan_configuration_change(second, "Shared variables were edited.")
        .expect("a stored test takes the change");
    assert!(stored_revision(&setup) > before);
}

/// Two shared variables with one name, in any case, are refused in words.
#[test]
fn shared_variables_are_named_once() {
    let mut setup = new_setup();
    setup.shared_variables = vec![shared("VDD", "1.8"), shared("vdd", "3.3")];
    let error = setup
        .validate_plan_catalog()
        .expect_err("one name is refused twice");
    assert_eq!(
        error.to_string(),
        "A shared variable named vdd already exists."
    );
}

/// Each test keeps its own choices on the project's model files: a new test
/// starts from the open test's, and a test's choices travel with it when
/// another opens, when it is copied and when it is exported.
#[test]
fn each_test_keeps_its_model_file_choices() {
    use rspice_model_library::ModelFileChoice;

    let typical = vec![ModelFileChoice {
        file: "kit".to_owned(),
        enabled: true,
        sections: vec!["typical".to_owned()],
    }];
    let mut setup = new_setup();
    let first = setup.analysis_plan.as_ref().unwrap().id();
    setup.model_file_choices = typical.clone();
    let second = setup
        .create_plan("Fast corner")
        .expect("a fresh test commits");
    assert_eq!(setup.model_file_choices, typical);

    let fast = vec![ModelFileChoice {
        file: "kit".to_owned(),
        enabled: true,
        sections: vec!["ff".to_owned()],
    }];
    setup.model_file_choices = fast.clone();
    setup.activate_plan(first).expect("the first test opens");
    assert_eq!(setup.model_file_choices, typical);
    assert_eq!(setup.inactive_plans()[0].model_file_choices(), fast);
    assert_eq!(
        setup
            .export_plan(second)
            .expect("the stored test exports")
            .model_file_choices,
        fast
    );
    setup
        .duplicate_plan(second, "Fast corner copy")
        .expect("the copy commits");
    assert_eq!(setup.model_file_choices, fast);

    setup
        .model_file_choices
        .push(ModelFileChoice::unchosen("KIT"));
    assert!(setup.validate_plan_catalog().is_err());
}
