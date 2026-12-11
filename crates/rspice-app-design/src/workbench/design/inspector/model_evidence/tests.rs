//! Model evidence names the model an instance runs, and states a problem only
//! when its binding has one.

use super::*;
use crate::state::ComponentType;
use crate::workbench::design::test_host::DesignTestHost;

#[test]
fn native_component_never_claims_a_resolved_catalog_model() {
    let state = DesignTestHost::default();
    let component = Component::new(1, ComponentType::Resistor, crate::state::Point::origin());

    let evidence = component_model_evidence(&state.model, &component);

    assert_eq!(evidence.model, None, "a resistor names no model");
    assert_eq!(evidence.problem, None);
}

#[test]
fn missing_explicit_model_is_reported_as_unresolved_review_evidence() {
    let state = DesignTestHost::default();
    let component = Component::new(2, ComponentType::NpnBjt, crate::state::Point::origin())
        .with_name_value("Q1", "vendor_npn");

    let evidence = component_model_evidence(&state.model, &component);

    assert_eq!(evidence.model.as_deref(), Some("vendor_npn"));
    let (problem, text) = evidence.problem.expect("a missing model is a problem");
    assert_eq!(problem, Problem::Failure);
    assert_eq!(
        text,
        "No model file of the project defines vendor_npn, so a run cannot find it."
    );
}

/// The fixture: model files loaded from `files`, each (file, text), and the
/// sections the test reads of each, (library, sections).
fn files(files: &[(&str, &str)], reads: &[(&str, &[&str])]) -> DesignTestHost {
    let mut state = DesignTestHost::default();
    state.model.model_library_manager.clear();
    for (file, text) in files {
        state
            .model
            .model_library_manager
            .load_library_bytes(file, text.as_bytes().to_vec(), None)
            .expect("the fixture source parses");
    }
    for (library, sections) in reads {
        state.model.sim_setup.model_file_choices.push(
            crate::state::model_library::ModelFileChoice {
                file: (*library).to_owned(),
                enabled: true,
                sections: sections.iter().map(|&section| section.to_owned()).collect(),
            },
        );
    }
    state
}

fn diode_problem(state: &DesignTestHost, params: &str, name: &str) -> Option<(Problem, String)> {
    let mut diode = Component::new(8, ComponentType::Diode, crate::state::Point::origin())
        .with_name_value("D1", name);
    diode.params = params.to_owned();
    component_model_evidence(&state.model, &diode).problem
}

/// A model the test reads no copy of says why, in the words Choose model…
/// uses: the section or the file that holds it is not read, or no model
/// file of the project defines it.
#[test]
fn a_model_a_run_cannot_find_says_why() {
    let kit = ".lib dio\n.model np D(Is=1n)\n.endl dio\n.lib tt\n.model tn D(Is=2n)\n.endl tt\n";
    let mut state = files(&[("kit.lib", kit)], &[("kit", &["tt"])]);
    assert_eq!(diode_problem(&state, "", "tn"), None, "section tt is read");
    assert_eq!(
        diode_problem(&state, "", "np"),
        Some((
            Problem::Failure,
            "The test does not read section dio, which holds np, so a run will not find it \
             until that section is chosen on Simulate."
                .to_owned()
        ))
    );
    assert_eq!(
        diode_problem(&state, "", "ghost"),
        Some((
            Problem::Failure,
            "No model file of the project defines ghost, so a run cannot find it.".to_owned()
        ))
    );

    state.model.sim_setup.model_file_choices[0].enabled = false;
    assert_eq!(
        diode_problem(&state, "", "tn"),
        Some((
            Problem::Failure,
            "The test does not read kit.lib, which holds tn, so a run will not find it until \
             that file is chosen on Simulate."
                .to_owned()
        ))
    );
}

/// A part that names a file a run cannot take the model from says which
/// copy a run reads instead: a run reads the named file's copy only when the
/// test reads it.
#[test]
fn a_part_naming_a_file_that_does_not_give_its_model_says_which_copy_runs() {
    let state = files(
        &[
            ("early.lib", ".model fast D(Is=1n)\n"),
            (
                "late.lib",
                ".lib dio\n.model fast D(Is=2n)\n.endl dio\n.lib tt\n.model slow D(Is=3n)\n.endl tt\n",
            ),
            ("other.lib", ".model spare D(Is=4n)\n"),
        ],
        &[("late", &["tt"])],
    );
    assert_eq!(diode_problem(&state, "model_library=early", "fast"), None);
    assert_eq!(
        diode_problem(&state, "model_library=late", "fast"),
        Some((
            Problem::Warning,
            "The test does not read section dio of late.lib, which holds fast, so a run reads \
             the copy in early.lib."
                .to_owned()
        ))
    );
    assert_eq!(
        diode_problem(&state, "model_library=other", "fast"),
        Some((
            Problem::Warning,
            "other.lib does not define fast, so a run reads the copy in early.lib.".to_owned()
        ))
    );
}

/// A bare diode or transistor runs the standard SPICE defaults: there is no
/// model to name and nothing wrong. Naming its generic card outright is as
/// sound, though no library defines it, since the engine runs the defaults
/// under that name.
#[test]
fn a_bare_device_and_its_generic_card_are_sound() {
    let state = DesignTestHost::default();
    let bare = Component::new(4, ComponentType::NpnBjt, crate::state::Point::origin())
        .with_name_value("Q1", "");
    assert_eq!(
        component_model_evidence(&state.model, &bare),
        ComponentModelEvidence {
            model: None,
            problem: None
        }
    );

    let generic = Component::new(5, ComponentType::NpnBjt, crate::state::Point::origin())
        .with_name_value("Q2", "npn");
    let evidence = component_model_evidence(&state.model, &generic);
    assert_eq!(evidence.model.as_deref(), Some("npn"));
    assert_eq!(evidence.problem, None);

    // Another family's generic card is not this device's.
    let wrong = Component::new(6, ComponentType::NpnBjt, crate::state::Point::origin())
        .with_name_value("Q3", "PNP");
    assert!(
        component_model_evidence(&state.model, &wrong)
            .problem
            .is_some()
    );
}

/// A zener with no model cannot run, and the row says why in a sentence.
#[test]
fn a_zener_with_no_model_says_it_needs_one() {
    let state = DesignTestHost::default();
    let mut zener = Component::new(7, ComponentType::Diode, crate::state::Point::origin())
        .with_name_value("D2", "");
    zener.symbol_variant = Some("zener".to_owned());

    let evidence = component_model_evidence(&state.model, &zener);

    assert_eq!(evidence.model, None);
    assert_eq!(
        evidence.problem,
        Some((
            Problem::Failure,
            "A zener diode needs a model, because the standard SPICE diode has no breakdown \
             voltage."
                .to_owned()
        ))
    );
}

#[test]
fn a_model_resolves_only_from_a_file_its_library_records() {
    let mut state = DesignTestHost::default();
    let path = std::path::PathBuf::from("models/vendor.lib");
    let mut library = crate::state::model_library::ModelLibrary::new("vendor");
    library.root_path = Some(path.clone());
    library
        .source_closure
        .push(crate::state::model_library::ModelSourcePin {
            path: path.clone(),
            digest: crate::product::ContentDigest::from_bytes([0x52; 32]),
        });
    let mut model = crate::state::model_library::DeviceModel::new(
        "vendor_npn",
        crate::state::model_library::ModelType::Npn,
    );
    model.file_path = Some(path);
    library.add_model(model);
    state.model.model_library_manager.add_library(library);
    let component = Component::new(3, ComponentType::NpnBjt, crate::state::Point::origin())
        .with_name_value("Q1", "vendor_npn");

    let evidence = component_model_evidence(&state.model, &component);

    assert_eq!(evidence.model.as_deref(), Some("vendor_npn"));
    assert_eq!(evidence.problem, None, "a recorded file says nothing more");

    let library = state
        .model
        .model_library_manager
        .get_library_mut("vendor")
        .expect("the fixture library");
    library.source_closure.clear();
    let evidence = component_model_evidence(&state.model, &component);
    let (problem, text) = evidence
        .problem
        .expect("a file the library does not record is a problem");
    assert_eq!(problem, Problem::Failure);
    assert!(text.contains("vendor.lib"), "{text}");
}

#[test]
fn bound_model_evidence_uses_the_instance_model_and_section_overrides() {
    let mut state = DesignTestHost::default();
    let mut library = crate::state::model_library::ModelLibrary::new("vendor_analog");
    library.add_model(crate::state::model_library::DeviceModel::new(
        "OPA189_A",
        crate::state::model_library::ModelType::Other,
    ));
    library.add_model(crate::state::model_library::DeviceModel::new(
        "OPA189_B",
        crate::state::model_library::ModelType::Other,
    ));
    library
        .model_definition_metadata
        .insert("OPA189_B".to_owned(), sectioned(&["high_accuracy"]));
    state.model.model_library_manager.add_library(library);

    let mut binding = crate::state::LibraryCellInstance::new("vendor_analog", "OPA189", "spice");
    binding.module_name = Some("OPA189_B".to_owned());
    binding.model_section = Some("high_accuracy".to_owned());
    let component = Component::new(
        9,
        ComponentType::CellInstance,
        crate::state::Point::origin(),
    )
    .with_library_cell(binding)
    .with_name_value("XU1", "OPA189");

    let evidence = component_model_evidence(&state.model, &component);

    assert_eq!(evidence.model.as_deref(), Some("OPA189_B"));
    assert_eq!(evidence.problem, None);
}

/// Metadata stating `sections` and nothing else.
fn sectioned(sections: &[&str]) -> crate::state::model_library::ModelDefinitionMetadata {
    use crate::state::model_library::{ModelDefinitionMetadata, ModelSectionDefinition};
    ModelDefinitionMetadata {
        schema_version: 1,
        source_identity: None,
        parameters: Vec::new(),
        sections: sections
            .iter()
            .map(|name| ModelSectionDefinition {
                name: (*name).to_owned(),
                parent: None,
                overrides: std::collections::BTreeMap::new(),
                model_files: Vec::new(),
            })
            .collect(),
        statistics: Default::default(),
        temperature_laws: Vec::new(),
        source_text: None,
    }
}

/// A section the bound model does not define is a failure on the Model row,
/// and the Section row marks it as the one the model lacks.
#[test]
fn a_section_the_model_does_not_define_is_a_failure() {
    let mut state = DesignTestHost::default();
    let mut library = crate::state::model_library::ModelLibrary::new("vendor_analog");
    library.add_model(crate::state::model_library::DeviceModel::new(
        "OPA189_B",
        crate::state::model_library::ModelType::Other,
    ));
    library
        .model_definition_metadata
        .insert("OPA189_B".to_owned(), sectioned(&["typical", "worst"]));
    state.model.model_library_manager.add_library(library);
    let mut binding = crate::state::LibraryCellInstance::new("vendor_analog", "OPA189", "spice");
    binding.module_name = Some("OPA189_B".to_owned());
    binding.model_section = Some("fast".to_owned());
    let component = Component::new(
        9,
        ComponentType::CellInstance,
        crate::state::Point::origin(),
    )
    .with_library_cell(binding)
    .with_name_value("XU1", "OPA189");

    let evidence = component_model_evidence(&state.model, &component);
    assert_eq!(evidence.model.as_deref(), Some("OPA189_B"));
    assert_eq!(
        evidence.problem,
        Some((
            Problem::Failure,
            "Section fast is not defined for model OPA189_B".to_owned()
        ))
    );
}

/// A binned family is named by the family the instance binds, even when one
/// bin is at fault; the problem names that bin.
#[test]
fn a_binned_family_with_a_bad_bin_is_named_by_the_family() {
    use crate::state::model_library::{DeviceModel, ModelLibrary, ModelSourcePin, ModelType};
    let mut state = DesignTestHost::default();
    let path = std::path::PathBuf::from("models/nch.lib");
    let mut library = ModelLibrary::new("vendor");
    library.root_path = Some(path.clone());
    library.source_closure.push(ModelSourcePin {
        path: path.clone(),
        digest: crate::product::ContentDigest::from_bytes([0x52; 32]),
    });
    for (bin, file) in [
        ("nch.1", path.clone()),
        ("nch.2", std::path::PathBuf::from("models/elsewhere.lib")),
    ] {
        let mut card = DeviceModel::new(bin, ModelType::Nmos);
        card.file_path = Some(file);
        library.add_model(card);
    }
    state.model.model_library_manager.add_library(library);
    let binding = crate::state::LibraryCellInstance::new("vendor", "nch", "spice");
    let component = Component::new(
        10,
        ComponentType::CellInstance,
        crate::state::Point::origin(),
    )
    .with_library_cell(binding)
    .with_name_value("XM1", "nch");

    let evidence = component_model_evidence(&state.model, &component);
    assert_eq!(evidence.model.as_deref(), Some("nch"));
    let (problem, text) = evidence.problem.expect("the stray bin is a problem");
    assert_eq!(problem, Problem::Failure);
    assert!(
        text.contains("elsewhere.lib") && text.contains("nch.2"),
        "{text}"
    );
}

/// A module with no current compile says which of three things is true: it
/// has never compiled, its last compile of this source failed, or it
/// compiled and has changed since.
#[test]
fn a_module_without_a_current_compile_says_why() {
    use crate::state::{
        Cell, Library, LibraryCellInstance, ProjectSourceBundle, ProjectSourceOwner, View, ViewType,
    };
    let mut state = DesignTestHost::default();
    let mut cell = Cell::new("amp");
    cell.add_view(View::new("veriloga", ViewType::VerilogA));
    let mut library = Library::new("behavioral");
    library.add_cell(cell);
    state.model.library_manager.add_library(library);
    let reference = CellViewRef::new("behavioral", "amp", "veriloga");
    let bundle = ProjectSourceBundle::try_new(
        ProjectSourceOwner::cell_view(reference.clone()),
        "amp.va".to_owned(),
        "module amp(p, n);\nendmodule\n".to_owned(),
        [],
        [],
    )
    .expect("a bundle");
    let id = bundle.id();
    state
        .model
        .workspace
        .content
        .project_sources
        .insert_bundle(bundle)
        .expect("the bundle is kept");
    let component = Component::new(
        11,
        ComponentType::CellInstance,
        crate::state::Point::origin(),
    )
    .with_library_cell(LibraryCellInstance::new("behavioral", "amp", "veriloga"))
    .with_name_value("XAMP", "amp");
    let problem = |state: &DesignTestHost| {
        component_model_evidence(&state.model, &component)
            .problem
            .expect("an uncompiled module is a problem")
    };

    assert_eq!(
        problem(&state),
        (
            Problem::Failure,
            "Not compiled: compile the module to run it".to_owned()
        )
    );

    let attempt = |state: &DesignTestHost, passed: bool| {
        let bundle = state
            .model
            .workspace
            .content
            .project_sources
            .get_bundle(id)
            .expect("the bundle");
        crate::state::ProjectSourceQualificationAttempt {
            attempt_id: uuid::Uuid::from_u128(if passed { 2 } else { 1 }),
            recorded_at_unix_ms: 1,
            source_revision: bundle.revision().get(),
            source_closure_digest: bundle.closure_digest(),
            profile_digest: crate::product::ContentDigest::from_bytes([1; 32]),
            package_name: "amp".to_owned(),
            package_version: "0.1.0".to_owned(),
            selected_module: "amp".to_owned(),
            compiler_version: "test".to_owned(),
            disposition: if passed {
                crate::state::ProjectSourceQualificationDisposition::Passed
            } else {
                crate::state::ProjectSourceQualificationDisposition::Failed
            },
            report_digest: crate::product::ContentDigest::from_bytes([2; 32]),
            targets: Vec::new(),
            checks: Vec::new(),
            error_count: if passed { 0 } else { 2 },
            warning_count: 0,
        }
    };
    let failed = attempt(&state, false);
    state
        .model
        .workspace
        .content
        .append_project_source_qualification(id, failed)
        .expect("the attempt is recorded");
    assert_eq!(
        problem(&state),
        (Problem::Failure, "Compile failed: 2 errors".to_owned())
    );

    let passed = attempt(&state, true);
    state
        .model
        .workspace
        .content
        .append_project_source_qualification(id, passed)
        .expect("the attempt is recorded");
    state
        .model
        .workspace
        .content
        .project_sources
        .replace_bundle_file_content(
            id,
            "amp.va",
            "module amp(p, n);\n// edited\nendmodule\n".to_owned(),
        )
        .expect("the edit applies");
    assert_eq!(
        problem(&state),
        (
            Problem::Warning,
            "Recompile needed: the module changed since its compile".to_owned()
        )
    );
}
