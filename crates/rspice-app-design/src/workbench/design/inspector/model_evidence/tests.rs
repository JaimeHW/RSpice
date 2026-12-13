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

/// A foundry kit's transistor, a subcircuit in a section of the kit, and a
/// subcircuit with three pins.
const KIT: &str = "\
.lib tt
.subckt nfet_01v8 d g s b w=1u l=0.15u
m0 d g s b nfet_core w={w} l={l}
.model nfet_core nmos level=1
.ends
.endl tt
.subckt power_fet d g s
m0 d g s s nmos
.ends
";

/// A built-in NMOS that names `model`.
fn built_in(model: &str) -> Component {
    Component::new(11, ComponentType::Nmos, crate::state::Point::origin())
        .with_name_value("M1", model)
}

/// A part placed from the kit's file.
fn placed(subcircuit: &str) -> Component {
    let mut binding = LibraryCellInstance::new("kit", subcircuit, "spice");
    binding.module_name = Some(subcircuit.to_owned());
    binding.source_path = Some("kit.lib".into());
    binding.reference_prefix = Some("X".to_owned());
    Component::new(
        13,
        ComponentType::CellInstance,
        crate::state::Point::origin(),
    )
    .with_library_cell(binding)
    .with_name_value("X2", subcircuit)
}

/// A part made by Symbol for subcircuit, in a design library of its own.
fn made_for(subcircuit: &str) -> Component {
    let mut binding = LibraryCellInstance::new("my_parts", "nfet_cell", "spice");
    binding.module_name = Some(subcircuit.to_owned());
    binding.source_path = Some("kit.lib".into());
    binding.netlist_template = Some("X{name} {nodes} {model} {params}".to_owned());
    binding.reference_prefix = Some("X".to_owned());
    Component::new(
        12,
        ComponentType::CellInstance,
        crate::state::Point::origin(),
    )
    .with_library_cell(binding)
    .with_name_value("X1", "nfet_cell")
}

/// A kit's subcircuit is looked up in the project's model files, for a
/// built-in NMOS that names it, a part placed from its file and a part made
/// for it alike: found, it is the part's model with nothing wrong, and when
/// a run cannot find it the row says why.
#[test]
fn a_kits_subcircuit_is_found_in_the_projects_model_files() {
    let read = files(&[("kit.lib", KIT)], &[("kit", &["tt"])]);
    let unread = files(&[("kit.lib", KIT)], &[("kit", &[])]);
    let none = files(&[], &[]);
    for part in [
        built_in("NFET_01V8"),
        placed("nfet_01v8"),
        made_for("nfet_01v8"),
    ] {
        assert_eq!(
            component_model_evidence(&read.model, &part),
            ComponentModelEvidence::resolved("nfet_01v8"),
            "{}",
            part.name
        );
        assert_eq!(
            crate::workbench::design::inspector::component::catalog_model_location(
                &read.model,
                &part
            ),
            Some(("kit".to_owned(), "nfet_01v8".to_owned())),
            "Show in Models goes to it"
        );
        assert_eq!(
            component_model_evidence(&unread.model, &part).problem,
            Some((
                Problem::Failure,
                "The test does not read section tt, which holds nfet_01v8, so a run will not \
                 find it until that section is chosen on Simulate."
                    .to_owned()
            ))
        );
    }
    for part in [built_in("NFET_01V8"), placed("nfet_01v8")] {
        let (problem, text) = component_model_evidence(&none.model, &part)
            .problem
            .expect("no model file defines it");
        assert_eq!(problem, Problem::Failure);
        assert!(
            text.to_ascii_lowercase().starts_with(
                "no model file of the project defines nfet_01v8, so a run cannot find it."
            ),
            "{text}"
        );
    }
}

/// A built-in NMOS cannot be an instance of a subcircuit with other than
/// four pins, which the run refuses and its row says.
#[test]
fn a_subcircuit_without_a_transistors_four_pins_is_no_mosfets_model() {
    let state = files(&[("kit.lib", KIT)], &[("kit", &["tt"])]);
    assert_eq!(
        component_model_evidence(&state.model, &built_in("power_fet")).problem,
        Some((
            Problem::Failure,
            "power_fet is a subcircuit with 3 pins (d, g, s), so the drain, gate, source and \
             bulk of M1 cannot be connected to it. Choose a transistor whose subcircuit has \
             those four pins."
                .to_owned()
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
fn bound_model_evidence_uses_the_instance_model() {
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
    state.model.model_library_manager.add_library(library);

    let mut binding = crate::state::LibraryCellInstance::new("vendor_analog", "OPA189", "spice");
    binding.module_name = Some("OPA189_B".to_owned());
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
            duration_ms: None,
            findings: Vec::new(),
            stages: None,
            trigger: Default::default(),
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
