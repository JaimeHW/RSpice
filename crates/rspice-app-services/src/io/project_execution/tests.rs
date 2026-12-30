//! Tests for execution-binding migration and source availability.
//!
//! Migrating an older schema must not invent resolution edges, and a source
//! that is unavailable or has changed is retained and warned about with the
//! run blocked - never dropped or silently re-resolved.

use super::*;
use crate::product::ContentDigest;
use crate::state::model_library::{CornerSectionBinding, CornerSectionDomain};
use crate::state::model_library::{
    ModelLibrary, ModelSourceContent, ModelSourceEdge, ModelSourcePin, ProjectModelDefinition,
    ProjectModelRevisionDefinition, is_portable_absolute_path,
};
use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind, AnalysisLifecycleState};
use rspice_project::PROJECT_EXECUTION_CONTEXT_SCHEMA_VERSION;
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

fn context_from_state(
    plan: &SimSetupState,
    manager: &ModelLibraryManager,
) -> Result<ProjectExecutionContext, String> {
    crate::io::capture_execution_context(plan, manager)
}

#[cfg(not(target_arch = "wasm32"))]
fn model_fixture() -> (std::path::PathBuf, std::path::PathBuf) {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "rspice-project-execution-models-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).expect("create model fixture directory");
    let path = directory.join("foundry.lib");
    std::fs::write(
        directory.join("shared.inc"),
        ".model helper NMOS (LEVEL=1 KP=5e-4)\n",
    )
    .expect("write transitive model fixture");
    std::fs::write(
            &path,
            ".include \"shared.inc\"\n.lib TT\n.model nch NMOS (LEVEL=1 KP=1e-3)\n.endl TT\n.lib FF\n.model nch NMOS (LEVEL=1 KP=2e-3)\n.endl FF\n",
        )
        .expect("write model fixture");
    (directory, path)
}

#[test]
fn transient_runtime_state_is_not_serialized() {
    let mut plan = SimSetupState::new();
    plan.session.options_draft.reltol = "not project data".to_owned();
    plan.session.palette_open = true;
    plan.session.palette_query = "noise".to_owned();
    let context = context_from_state(&plan, &ModelLibraryManager::new()).expect("valid context");

    let value = serde_json::to_value(context).expect("serialize context");
    let plan = &value["simulation_plan"];
    assert!(plan.get("options_draft").is_none());
    assert!(plan.get("palette_open").is_none());
    assert!(plan.get("palette_query").is_none());
    assert!(plan.get("session").is_none());
    for retired in [
        "enabled",
        "analysis_order",
        "listed",
        "tran",
        "ac",
        "dc",
        "noise",
        "op",
        "pss",
        "disto_f2_over_f1",
    ] {
        assert!(
            plan.get(retired).is_none(),
            "current schema must omit retired singleton field {retired}"
        );
    }
    assert!(plan.get("analysis_plan").is_some());
}

#[test]
fn retained_subcircuit_interfaces_round_trip_and_are_read_again_from_the_bytes() {
    let mut manager = ModelLibraryManager::new();
    manager
        .load_library_bytes(
            "browser-subcircuits.lib",
            b".subckt AMP inp inn out params: GAIN=100 MODE=\"low noise\"\n\
              e1 out 0 inp inn {GAIN}\n\
              .ends AMP\n"
                .to_vec(),
            None,
        )
        .expect("subcircuit source imports");
    let context =
        context_from_state(&SimSetupState::new(), &manager).expect("interface context saves");
    let value = serde_json::to_value(&context).expect("context serializes");
    assert_eq!(
        value["model_libraries"][0]["subcircuits"]["AMP"]["ports"],
        serde_json::json!(["inp", "inn", "out"])
    );
    assert_eq!(
        value["model_libraries"][0]["subcircuits"]["AMP"]["parameter_defaults"]["MODE"],
        "\"low noise\""
    );

    let restored: ProjectExecutionContext =
        serde_json::from_value(value.clone()).expect("context deserializes");
    let (_, restored_manager, _) =
        crate::io::restore_execution_context(restored).expect("exact interface restores");
    assert_eq!(
        restored_manager
            .get_library("browser-subcircuits")
            .and_then(|library| library.subcircuits.get("AMP"))
            .map(|interface| interface.ports.clone()),
        Some(vec!["inp".to_owned(), "inn".to_owned(), "out".to_owned()])
    );

    let mut tampered = value.clone();
    tampered["model_libraries"][0]["subcircuits"]["AMP"]["ports"][0] =
        serde_json::json!("forged_terminal");
    let tampered: ProjectExecutionContext =
        serde_json::from_value(tampered).expect("tampered shape deserializes");
    let (_, reread, _) = crate::io::restore_execution_context(tampered)
        .expect("a kept file's interfaces are read again when it opens");
    assert_eq!(
        reread
            .get_library("browser-subcircuits")
            .and_then(|library| library.subcircuits.get("AMP"))
            .map(|interface| interface.ports.clone()),
        Some(vec!["inp".to_owned(), "inn".to_owned(), "out".to_owned()]),
        "the ports come from the kept bytes, not from what was saved beside them"
    );
}

/// A vendor's file with definitions RSpice cannot read is kept as it was
/// added: it is saved and opened with the rest of its definitions and the
/// list of those left out. A definition that was read when the file was
/// saved and cannot be read now is found: opening names it, and a save that
/// would lose it is refused.
#[test]
fn a_file_with_definitions_left_out_is_saved_and_opened_and_a_lost_one_is_named() {
    let mut manager = ModelLibraryManager::new();
    manager
        .load_library_bytes(
            "vendor.lib",
            b".model GOOD D (IS=2e-14)\n\
              .model BROKEN D (IS=1e-14 N=1\n\
              .subckt BUF IN OUT\nR1 IN OUT 1k\n.ends BUF\n\
              .subckt BUF IN OUT\nR1 IN OUT 2k\n.ends BUF\n\
              .subckt CUT IN OUT\nR1 IN OUT 1k\n"
                .to_vec(),
            None,
        )
        .expect("the rest of the file is added");
    let added = manager.get_library("vendor").expect("the file").clone();
    let left_out = |library: &ModelLibrary| {
        library
            .skipped_definitions
            .iter()
            .map(|skipped| skipped.name.clone())
            .collect::<Vec<_>>()
    };
    assert!(left_out(&added).iter().any(|name| name == "BROKEN"));
    assert!(left_out(&added).iter().any(|name| name == "CUT"));

    let context = context_from_state(&SimSetupState::new(), &manager).expect("the file is saved");
    let written = serde_json::to_value(&context).expect("the context is written");
    let read: ProjectExecutionContext =
        serde_json::from_value(written.clone()).expect("the context is read");
    let (_, opened, warnings) =
        crate::io::restore_execution_context(read).expect("the file is opened");
    assert_eq!(warnings, Vec::<String>::new());
    let opened_file = opened.get_library("vendor").expect("the file");
    assert_eq!(left_out(opened_file), left_out(&added));
    assert!(opened_file.models.contains_key("GOOD"));
    assert_eq!(
        opened_file.subcircuits["BUF"].source_line,
        added.subcircuits["BUF"].source_line
    );
    context_from_state(&SimSetupState::new(), &opened).expect("the opened file is saved again");

    let mut lost = written;
    lost["model_libraries"][0]["skipped_definitions"]
        .as_array_mut()
        .expect("the list is written")
        .retain(|skipped| skipped["name"] != "CUT");
    let mut lost: ProjectExecutionContext =
        serde_json::from_value(lost).expect("the context is read");
    let error = ProjectExecutionContext::from_setup(
        lost.simulation_plan.clone(),
        lost.model_libraries.clone(),
    )
    .expect_err("a save does not lose a definition without a word");
    assert!(
        error.contains("CUT was read from the model file"),
        "{error}"
    );
    let named = lost.prepare_after_restore().expect("the file is opened");
    assert_eq!(named.len(), 1, "{named:?}");
    assert!(named[0].contains("vendor no longer gives CUT"), "{named:?}");
}

#[test]
fn active_model_section_provenance_round_trips_and_is_read_again_from_the_bytes() {
    let mut manager = ModelLibraryManager::new();
    manager
        .load_library_bytes(
            "sectioned-cards.lib",
            b".model helper NMOS (LEVEL=1 KP=5e-4)\n\
              .lib TT\n\
              .model nch NMOS (LEVEL=1 KP=1e-3)\n\
              .endl TT\n\
              .lib FF\n\
              .model nch NMOS (LEVEL=1 KP=2e-3)\n\
              .endl FF\n"
                .to_vec(),
            Some("TT"),
        )
        .expect("sectioned cards import");
    let context =
        context_from_state(&SimSetupState::new(), &manager).expect("sectioned context saves");
    let value = serde_json::to_value(&context).expect("context serializes");
    assert_eq!(
        value["model_libraries"][0]["models"]["nch"]["section"],
        "TT"
    );
    assert!(
        value["model_libraries"][0]["models"]["helper"]
            .get("section")
            .is_none(),
        "top-level cards omit section provenance"
    );
    assert_eq!(
        value["model_libraries"][0]["section_models"]["FF"]["nch"]["parameters"]["kp"],
        2.0e-3
    );

    let restored: ProjectExecutionContext =
        serde_json::from_value(value.clone()).expect("current context deserializes");
    restored.validate().expect("exact section validates");
    let (_, restored_manager, warnings) = crate::io::restore_execution_context(restored.clone())
        .expect("complete section catalog restores");
    assert!(warnings.is_empty());
    let restored_library = restored_manager
        .get_library("sectioned-cards")
        .expect("restored sectioned library");
    assert_eq!(
        restored_library
            .model_reading("nch", &["FF".to_owned()])
            .and_then(|model| model.parameters.get("kp")),
        Some(&2.0e-3)
    );

    let mut tampered = value.clone();
    tampered["model_libraries"][0]["models"]["nch"]
        .as_object_mut()
        .expect("model is an object")
        .remove("section");
    let tampered: ProjectExecutionContext =
        serde_json::from_value(tampered).expect("tampered shape deserializes");
    let (_, reread, _) = crate::io::restore_execution_context(tampered)
        .expect("a kept file's models are read again when it opens");
    assert!(
        reread
            .get_library("sectioned-cards")
            .expect("the library")
            .models["nch"]
            .section
            .is_some(),
        "the section comes from the kept bytes"
    );

    let mut tampered_section = value;
    tampered_section["model_libraries"][0]["section_models"]["FF"]["nch"]["parameters"]["kp"] =
        serde_json::json!(9.0e-3);
    let tampered_section: ProjectExecutionContext = serde_json::from_value(tampered_section)
        .expect("tampered complete section catalog deserializes");
    let (_, reread, _) = crate::io::restore_execution_context(tampered_section)
        .expect("a kept file's sections are read again when it opens");
    assert_ne!(
        reread
            .get_library("sectioned-cards")
            .expect("the library")
            .section_models["FF"]["nch"]
            .parameters
            .get("kp"),
        Some(&9.0e-3),
        "the section's cards come from the kept bytes"
    );
}

/// A vendor's file is taken as it is: whatever its cards say, a project that
/// added it is saved, and opens with the same models.
#[test]
fn a_file_with_odd_cards_is_saved_and_opened_as_it_was_added() {
    let mut manager = ModelLibraryManager::new();
    manager
        .load_library_bytes(
            "odd.lib",
            b".model D1X D(IS=1n MFG=\"\" NOTE=\"a\tb\")\n\
              .model d1x D(IS=2n)\n\
              .model NB NMOS(LEVEL=1 LMIN=2u LMAX=1u WMIN=9u WMAX=3u)\n\
              .model HUGE D(IS=1e-14 BV=1e999)\n\
              .subckt TWICE A A\nR1 A 0 1k\n.ends TWICE\n\
              .subckt BARE A B PARAMS: R=\nR1 A B 1k\n.ends BARE\n\
              .lib 'slow hot'\n.model nch NMOS(LEVEL=1)\n.endl\n"
                .to_vec(),
            None,
        )
        .expect("the file is added");
    let added = manager.get_library("odd").expect("the file");
    let context = context_from_state(&SimSetupState::new(), &manager).expect("it is saved");
    let written = serde_json::to_string(&context).expect("the context is written");
    let read: ProjectExecutionContext =
        serde_json::from_str(&written).expect("the context is read");
    let (_, opened, warnings) =
        crate::io::restore_execution_context(read).expect("the project opens");
    assert_eq!(warnings, Vec::<String>::new());
    let opened_file = opened.get_library("odd").expect("the file");
    assert_eq!(opened_file.models, added.models);
    assert_eq!(opened_file.subcircuits, added.subcircuits);
    context_from_state(&SimSetupState::new(), &opened).expect("it is saved again");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn project_owned_model_round_trip_preserves_authority_bytes_and_revision() {
    let definition = crate::state::model_library::ProjectModelDefinition {
        name: "owned_nch".to_owned(),
        spice_type: "NMOS".to_owned(),
        description: "Persisted project model".to_owned(),
        numeric_parameters: std::collections::BTreeMap::from([
            ("level".to_owned(), 1.0),
            ("kp".to_owned(), 0.001),
        ]),
        string_parameters: std::collections::BTreeMap::from([(
            "revision_tag".to_owned(),
            "r1".to_owned(),
        )]),
        source_text: None,
    };
    let mut manager = ModelLibraryManager::new();
    let committed = manager
        .create_project_model("owned-models", &definition)
        .expect("create project model");
    let expected_bytes = committed.after.source_contents[0].bytes.clone();
    let expected_authority = committed.after.source_authority;
    assert!(
        matches!(
            expected_authority,
            ModelSourceAuthority::ProjectOwned { .. }
        ),
        "project model must be source-bound"
    );
    let context = context_from_state(&SimSetupState::new(), &manager).expect("context validates");
    let json = serde_json::to_string(&context).expect("context serializes");
    let restored: ProjectExecutionContext =
        serde_json::from_str(&json).expect("context deserializes");
    let (_, restored_manager, warnings) =
        crate::io::restore_execution_context(restored).expect("project-owned model restores");

    assert!(warnings.is_empty(), "{warnings:?}");
    let library = restored_manager
        .get_library("owned-models")
        .expect("library restored");
    assert_eq!(library.source_authority, expected_authority);
    assert_eq!(library.source_contents[0].bytes, expected_bytes);
    let metadata = library
        .model_definition_metadata
        .get("owned_nch")
        .expect("typed model metadata restored");
    assert_eq!(metadata.parameters.len(), 3);
    metadata.validate().expect("restored metadata validates");
    restored_manager
        .seal_execution_sources()
        .expect("desktop execution consumes retained project bytes");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn retained_import_round_trip_executes_from_authenticated_bytes_after_source_disappears() {
    let (directory, path) = model_fixture();
    let mut manager = ModelLibraryManager::new();
    let library_name = manager
        .load_library_file(&path, Some("TT"))
        .expect("load imported source");
    let library = manager
        .get_library_mut(&library_name)
        .expect("loaded library");
    let root = library.root_path.clone().expect("root identity");
    let digest = library
        .source_closure
        .iter()
        .find(|source| source.path == root)
        .expect("root pin")
        .digest;
    library.source_authority = ModelSourceAuthority::RetainedImport {
        source_id: crate::product::ModelSourceId::new(),
        digest,
    };

    let context = context_from_state(&SimSetupState::new(), &manager).expect("context validates");
    std::fs::remove_dir_all(directory).expect("remove live imported source");
    let (_, restored, warnings) =
        crate::io::restore_execution_context(context).expect("retained import restores");
    assert!(warnings.is_empty());
    let restored_library = restored
        .get_library(&library_name)
        .expect("library restores");
    assert!(matches!(
        restored_library.source_authority,
        ModelSourceAuthority::RetainedImport { .. }
    ));
    assert!(!restored_library.source_contents.is_empty());
    let cards = restored
        .seal_execution_sources()
        .and_then(|sealed| sealed.reference_model_cards())
        .expect("retained bytes execute without live file");
    assert!(cards.join("\n").to_ascii_lowercase().contains(".model nch"));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn project_owned_multifile_closure_restores_distinct_member_identities() {
    let (directory, path) = model_fixture();
    let mut manager = ModelLibraryManager::new();
    manager
        .load_library_file(&path, Some("TT"))
        .expect("load authenticated multi-file fixture");
    let source_id = crate::product::ModelSourceId::new();
    let library = manager
        .get_library_mut("foundry")
        .expect("fixture library exists");
    let root = library.root_path.clone().expect("fixture has a root");
    let root_digest = library
        .source_closure
        .iter()
        .find(|source| source.path == root)
        .expect("root is pinned")
        .digest;
    library.source_authority = ModelSourceAuthority::ProjectOwned {
        source_id,
        revision: crate::product::ObjectRevision::INITIAL,
        digest: root_digest,
    };
    let context = context_from_state(&SimSetupState::new(), &manager)
        .expect("multi-file project-owned closure validates");
    std::fs::remove_dir_all(directory).expect("retained restore must not need fixture files");

    let (_, restored, warnings) = crate::io::restore_execution_context(context)
        .expect("multi-file project-owned closure restores from retained bytes");
    assert!(warnings.is_empty(), "{warnings:?}");
    let library = restored.get_library("foundry").expect("library restores");
    assert_eq!(library.source_closure.len(), 2);
    assert_eq!(library.source_contents.len(), 2);
    assert_eq!(library.source_edges.len(), 1);
    let restored_root = library.root_path.as_ref().expect("root restores");
    assert_eq!(&library.source_edges[0].owner, restored_root);
    assert_ne!(library.source_edges[0].target, *restored_root);
    assert_eq!(
        library.models["helper"].file_path.as_ref(),
        Some(&library.source_edges[0].target)
    );
    assert_eq!(library.models["helper"].source_line, Some(1));
    restored
        .seal_execution_sources()
        .expect("execution seals the complete retained project closure");
}

#[test]
fn project_model_identity_is_bound_to_its_member_digest_and_independent_revision() {
    let definition = ProjectModelDefinition {
        name: "member_nch".to_owned(),
        spice_type: "NMOS".to_owned(),
        description: "Included canonical model".to_owned(),
        numeric_parameters: std::collections::BTreeMap::from([
            ("level".to_owned(), 1.0),
            ("kp".to_owned(), 0.001),
        ]),
        string_parameters: std::collections::BTreeMap::new(),
        source_text: None,
    };
    let mut manager = ModelLibraryManager::new();
    let base = manager
        .create_project_model("base-model", &definition)
        .expect("base metadata is synthesized");
    let mut metadata = base.after.model_definition_metadata["member_nch"].clone();
    metadata
        .sections
        .push(crate::state::model_library::ModelSectionDefinition {
            name: "TT".to_owned(),
            parent: None,
            overrides: std::collections::BTreeMap::new(),
            model_files: Vec::new(),
        });
    let revision = ProjectModelRevisionDefinition::new(definition, metadata);
    manager
        .create_project_model_revision("sectioned-model", &revision)
        .expect("sectioned source is published");
    let library = manager
        .get_library_mut("sectioned-model")
        .expect("sectioned library exists");
    let root = library
        .root_path
        .clone()
        .expect("project source has a root");
    let member = root.with_file_name("model-member.lib");
    let member_bytes = library.source_contents[0].bytes.clone();
    let member_digest = ContentDigest::from_bytes(Sha256::digest(&member_bytes).into());
    let root_bytes = b".include \"model-member.lib\"\n".to_vec();
    let root_digest = ContentDigest::from_bytes(Sha256::digest(&root_bytes).into());
    let ModelSourceAuthority::ProjectOwned {
        source_id,
        revision: library_revision,
        ..
    } = library.source_authority
    else {
        panic!("fixture is project-owned");
    };
    library.source_authority = ModelSourceAuthority::ProjectOwned {
        source_id,
        revision: library_revision,
        digest: root_digest,
    };
    library.source_closure = vec![
        ModelSourcePin {
            path: root.clone(),
            digest: root_digest,
        },
        ModelSourcePin {
            path: member.clone(),
            digest: member_digest,
        },
    ];
    library
        .source_closure
        .sort_by(|left, right| left.path.cmp(&right.path));
    library.source_contents = vec![
        ModelSourceContent {
            path: root.clone(),
            bytes: root_bytes,
        },
        ModelSourceContent {
            path: member.clone(),
            bytes: member_bytes,
        },
    ];
    library
        .source_contents
        .sort_by(|left, right| left.path.cmp(&right.path));
    library.source_edges = vec![ModelSourceEdge {
        owner: root,
        requested_path: "model-member.lib".to_owned(),
        target: member.clone(),
    }];
    library
        .models
        .get_mut("member_nch")
        .expect("model projection exists")
        .file_path = Some(member.clone());
    for corner in library.corners.values_mut() {
        corner.file_path = Some(member.clone());
    }
    let _ = library;
    let library = manager
        .get_library_mut("sectioned-model")
        .expect("sectioned library still exists");
    let model_revision = crate::product::ObjectRevision::new(7).expect("fixture revision");
    let metadata = library
        .model_definition_metadata
        .get_mut("member_nch")
        .expect("typed metadata exists");
    metadata
        .source_identity
        .as_mut()
        .expect("base model identity is retained")
        .revision = model_revision.get();
    for section in &mut metadata.sections {
        section.model_files[0].revision = model_revision.get();
    }

    let context = context_from_state(&SimSetupState::new(), &manager).expect(
            "model identity may use its canonical member digest and revision independently of the library root",
        );
    let persisted = context
        .model_libraries
        .iter()
        .find(|library| library.name == "sectioned-model")
        .expect("sectioned model persists");
    let ModelSourceAuthority::ProjectOwned {
        revision: persisted_library_revision,
        digest: persisted_root_digest,
        ..
    } = persisted.source_authority
    else {
        panic!("persisted fixture is project-owned");
    };
    let identity = persisted.model_definition_metadata["member_nch"]
        .source_identity
        .as_ref()
        .expect("model identity persists");
    assert_eq!(identity.revision, model_revision.get());
    assert_ne!(identity.revision, persisted_library_revision.get());
    assert_eq!(identity.content_digest, member_digest.to_string());
    assert_ne!(member_digest, persisted_root_digest);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn project_owned_load_rejects_a_tampered_serialized_model_projection() {
    let (directory, path) = model_fixture();
    let mut manager = ModelLibraryManager::new();
    manager
        .load_library_file(&path, Some("TT"))
        .expect("load authenticated multi-file fixture");
    let source_id = crate::product::ModelSourceId::new();
    let library = manager
        .get_library_mut("foundry")
        .expect("fixture library exists");
    let root = library.root_path.clone().expect("fixture has a root");
    let root_digest = library
        .source_closure
        .iter()
        .find(|source| source.path == root)
        .expect("root is pinned")
        .digest;
    library.source_authority = ModelSourceAuthority::ProjectOwned {
        source_id,
        revision: crate::product::ObjectRevision::INITIAL,
        digest: root_digest,
    };
    let mut context = context_from_state(&SimSetupState::new(), &manager)
        .expect("untampered projection validates");
    std::fs::remove_dir_all(directory).expect("remove model fixture");
    context.model_libraries[0]
        .models
        .get_mut("helper")
        .expect("helper projection exists")
        .parameters
        .insert("kp".to_owned(), 0.75);

    let (_, reread, _) = crate::io::restore_execution_context(context)
        .expect("a kept file's models are read again when it opens");
    let library = reread.libraries_sorted()[0];
    assert_ne!(
        library.models["helper"].parameters.get("kp"),
        Some(&0.75),
        "the model comes from the kept bytes, not from what was saved beside them"
    );
}

#[test]
fn current_state_save_fails_closed_without_a_stable_plan() {
    let mut plan = SimSetupState::new();
    plan.analysis_plan = None;

    let error = context_from_state(&plan, &ModelLibraryManager::new())
        .expect_err("a setup without a plan does not save");

    assert!(error.contains("the simulation state holds no analysis plan"));
    assert!(plan.analysis_plan.is_none());
}

#[test]
fn restored_execution_lifecycle_never_retains_runner_authority() {
    let context = context_from_state(&SimSetupState::new(), &ModelLibraryManager::new())
        .expect("baseline context validates");
    let baseline = serde_json::to_value(context).expect("context serializes");

    for lifecycle in ["queued", "running", "paused"] {
        let mut value = baseline.clone();
        value["simulation_plan"]["analysis_plan"]["instances"][0]["lifecycle"] =
            serde_json::json!(lifecycle);
        let mut restored: ProjectExecutionContext =
            serde_json::from_value(value).expect("persisted lifecycle deserializes");
        restored
            .prepare_after_restore()
            .expect("current context restores");
        let instance = &restored
            .simulation_plan
            .stable_analysis_plan()
            .expect("stable plan restored")
            .instances()[0];
        let id = instance.id();
        assert_eq!(instance.lifecycle(), AnalysisLifecycleState::Draft);
        restored.validate().expect("normalized context validates");

        let (mut setup, _, _) = crate::io::restore_execution_context(restored)
            .expect("normalized context enters application state");
        setup
            .stable_analysis_plan_mut()
            .expect("stable plan remains present")
            .edit(id, |_| ())
            .expect("stale runner lifecycle cannot lock the restored draft");
    }
}

#[test]
fn incomplete_disabled_and_enabled_analysis_drafts_round_trip_losslessly() {
    let mut plan = SimSetupState::new();
    let stable = plan
        .analysis_plan
        .as_mut()
        .expect("current setup owns a stable plan");
    let transient_id = stable.instances()[0].id();
    stable
        .edit(transient_id, |draft| {
            let AnalysisDraft::Transient(transient) = draft else {
                panic!("default instance must be transient");
            };
            transient.stop = "also unfinished".to_owned();
        })
        .expect("transient draft edit commits");
    let (pss_id, _) = stable.insert(AnalysisKind::Pss).expect("PSS inserts");
    stable
        .edit(pss_id, |draft| {
            let AnalysisDraft::Pss(pss) = draft else {
                panic!("inserted instance must be PSS");
            };
            pss.fund_freq = "unfinished-expression(".to_owned();
        })
        .expect("PSS draft edit commits");
    // PSS proves a disabled draft is retained; Transient proves an enabled
    // invalid draft is persistable but remains blocked by run validation.
    stable
        .set_enabled(pss_id, false)
        .expect("PSS disables without losing its position");

    let context = context_from_state(&plan, &ModelLibraryManager::new())
        .expect("draft validity is a run concern, not a persistence concern");
    let serialized = serde_json::to_string(&context).expect("context serializes");
    let restored: ProjectExecutionContext =
        serde_json::from_str(&serialized).expect("context deserializes");
    let (restored, _, _) =
        crate::io::restore_execution_context(restored).expect("context restores");
    let restored = restored
        .stable_analysis_plan()
        .expect("v4 restores a stable plan");
    assert_eq!(
        restored
            .instances()
            .iter()
            .map(|instance| instance.id())
            .collect::<Vec<_>>(),
        vec![transient_id, pss_id]
    );
    let transient = restored.instance(transient_id).expect("transient retained");
    let AnalysisDraft::Transient(transient_draft) = transient.draft() else {
        panic!("transient identity must retain its kind");
    };
    assert_eq!(transient_draft.stop, "also unfinished");
    assert!(transient.enabled());
    let pss = restored.instance(pss_id).expect("PSS retained");
    let AnalysisDraft::Pss(pss_draft) = pss.draft() else {
        panic!("PSS identity must retain its kind");
    };
    assert_eq!(pss_draft.fund_freq, "unfinished-expression(");
    assert!(!pss.enabled());
    assert!(pss.dependencies().is_empty());
}

#[test]
fn duplicate_and_unknown_stable_analysis_data_fail_precisely() {
    let context = context_from_state(&SimSetupState::new(), &ModelLibraryManager::new())
        .expect("baseline context validates");
    let mut duplicate_value = serde_json::to_value(&context).expect("context serializes");
    let instances = duplicate_value["simulation_plan"]["analysis_plan"]["instances"]
        .as_array_mut()
        .expect("v4 instances are an array");
    let duplicate_instance = instances[0].clone();
    instances.push(duplicate_instance);
    let duplicate: ProjectExecutionContext =
        serde_json::from_value(duplicate_value).expect("shape deserializes before validation");
    let error = duplicate
        .validate()
        .expect_err("duplicate identity must fail");
    assert!(error.contains("appears more than once"));

    let mut unknown_value = serde_json::to_value(context).expect("context serializes");
    unknown_value["simulation_plan"]["analysis_plan"]["instances"][0]["kind"] =
        serde_json::Value::String("future-analysis".to_owned());
    let error = serde_json::from_value::<ProjectExecutionContext>(unknown_value)
        .expect_err("unknown stable analysis kind must fail closed")
        .to_string();
    assert!(
        error.contains("unknown variant `future-analysis`"),
        "unexpected unknown-analysis diagnostic: {error}"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn model_source_and_section_bindings_round_trip_without_substitution() {
    let (directory, path) = model_fixture();
    let mut manager = ModelLibraryManager::new();
    manager
        .load_library_file(&path, Some("FF"))
        .expect("load FF section");
    {
        let corner = manager
            .get_library_mut("foundry")
            .and_then(|library| library.corners.get_mut("FF"))
            .expect("FF corner exists");
        corner
            .section_bindings
            .push(CornerSectionBinding::new(CornerSectionDomain::Aging, "FF"));
        corner.required_domains.push(CornerSectionDomain::Aging);
    }
    let expected = manager
        .seal_execution_sources()
        .and_then(|sealed| sealed.reference_model_cards())
        .expect("source FF binding");
    let context = context_from_state(&SimSetupState::new(), &manager).expect("context validates");
    let canonical_root = context.model_libraries[0]
        .root_path
        .clone()
        .expect("external library keeps canonical root");
    let json = serde_json::to_string(&context).expect("context serializes");
    let restored_context: ProjectExecutionContext =
        serde_json::from_str(&json).expect("context deserializes");

    let (_, restored_manager, warnings) =
        crate::io::restore_execution_context(restored_context).expect("available source restores");

    assert!(warnings.is_empty());
    assert_eq!(
        restored_manager
            .seal_execution_sources()
            .and_then(|sealed| sealed.reference_model_cards())
            .expect("restored FF binding"),
        expected
    );
    let restored_corner = restored_manager
        .get_library("foundry")
        .and_then(|library| library.corners.get("FF"))
        .expect("typed FF corner restores");
    assert_eq!(
        restored_corner
            .section_bindings
            .iter()
            .find(|binding| binding.domain == CornerSectionDomain::Aging)
            .map(|binding| binding.section.as_str()),
        Some("FF")
    );
    assert!(
        restored_corner
            .required_domains
            .contains(&CornerSectionDomain::Aging)
    );
    assert_eq!(
        restored_manager
            .get_library("foundry")
            .expect("library restored")
            .source_closure
            .iter()
            .find(|source| source.path == canonical_root)
            .expect("root pin restored")
            .digest,
        ModelLibraryManager::calculate_source_digest(&path).expect("fixture digest computes")
    );
    assert_eq!(
        restored_manager
            .get_library("foundry")
            .expect("library restored")
            .source_closure
            .len(),
        2
    );
    let restored_library = restored_manager
        .get_library("foundry")
        .expect("library restored");
    assert_eq!(restored_library.source_edges.len(), 1);
    assert_eq!(restored_library.source_edges[0].owner, canonical_root);
    assert_eq!(
        restored_library.source_edges[0].requested_path,
        "shared.inc"
    );

    std::fs::remove_dir_all(directory).expect("remove model fixture");
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg(not(target_arch = "wasm32"))]
#[cfg(not(target_arch = "wasm32"))]
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn unavailable_or_changed_model_source_is_retained_warned_and_run_blocked() {
    let (directory, path) = model_fixture();
    let mut manager = ModelLibraryManager::new();
    manager
        .load_library_file(&path, Some("TT"))
        .expect("load model source");
    let context = context_from_state(&SimSetupState::new(), &manager).expect("context validates");
    let canonical_root = context.model_libraries[0]
        .root_path
        .clone()
        .expect("external library keeps canonical root");

    std::fs::remove_file(&path).expect("remove source");
    let (_, retained, warnings) = crate::io::restore_execution_context(context.clone())
        .expect("missing source is retained for repair");
    // A file not found is said once for the whole project, with Locate…, by
    // the notice the project raises on open; restoring warns of nothing.
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(
        retained
            .get_library("foundry")
            .expect("binding retained")
            .root_path
            .as_deref(),
        Some(canonical_root.as_path())
    );
    let unavailable = retained
        .seal_execution_sources()
        .and_then(|sealed| sealed.reference_model_cards())
        .expect_err("missing source must block binding");
    assert!(unavailable.contains("cannot be read"));

    std::fs::write(
            &path,
            ".include \"shared.inc\"\n.lib TT\n.model nch NMOS (LEVEL=1 KP=9e-3)\n.endl TT\n.lib FF\n.model nch NMOS (LEVEL=1 KP=8e-3)\n.endl FF\n",
        )
        .expect("write changed source");
    let (_, retained, warnings) = crate::io::restore_execution_context(context)
        .expect("changed source must not discard persisted catalog");
    assert_eq!(warnings.len(), 1);
    assert!(
        warnings[0].contains("changed since it was added"),
        "{warnings:?}"
    );
    let sealed = retained
        .seal_execution_sources()
        .expect("a changed linked file is read as it is now");
    assert_eq!(sealed.changed_model_files().len(), 1);
    let cards = sealed
        .reference_model_cards()
        .expect("the changed file's cards bind");
    assert!(cards.join("\n").contains("KP=9e-3"), "{cards:?}");

    std::fs::remove_dir_all(directory).expect("remove model fixture");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn foreign_platform_source_binding_is_retained_without_filesystem_probe() {
    #[cfg(windows)]
    let root = PathBuf::from("/opt/foundry/models/device.lib");
    #[cfg(not(windows))]
    let root = PathBuf::from(r"C:\Foundry\Models\device.lib");

    assert!(is_portable_absolute_path(&root));
    assert!(is_foreign_platform_absolute_path(&root));

    let context = ProjectExecutionContext {
        schema_version: PROJECT_EXECUTION_CONTEXT_SCHEMA_VERSION,
        simulation_plan: SimSetupState::new().setup,
        model_libraries: vec![ProjectModelLibrary {
            name: "foreign-foundry".to_owned(),
            pdk_name: String::new(),
            technology_node: String::new(),
            root_path: Some(root.clone()),
            source_authority: ModelSourceAuthority::External,
            source_closure: vec![ModelSourcePin {
                path: root.clone(),
                digest: crate::product::ContentDigest::from_bytes([0x5a; 32]),
            }],
            source_contents: Vec::new(),
            source_edges: Vec::new(),
            models: HashMap::new(),
            top_level_models: HashMap::new(),
            section_models: HashMap::new(),
            subcircuits: HashMap::new(),
            model_definition_metadata: HashMap::new(),
            datasheets: BTreeMap::new(),
            corners: HashMap::new(),
            declared_sections: Vec::new(),
            skipped_definitions: Vec::new(),
            version: String::new(),
        }],
        library_devices: Vec::new(),
    };

    context
        .validate()
        .expect("foreign desktop syntax remains valid project metadata");
    let (_, manager, warnings) = crate::io::restore_execution_context(context)
        .expect("foreign binding remains retained for repair");
    assert_eq!(warnings.len(), 1);
    assert!(
        warnings[0].contains("another operating system"),
        "{:?}",
        warnings
    );

    let blocked = manager
        .seal_execution_sources()
        .expect_err("execution must fail before probing a foreign path");
    assert!(
        blocked.contains("another operating system") || blocked.contains("not a full path"),
        "{blocked}"
    );
}

/// Closure and edge ordering is enforced for either desktop path syntax.
///
/// A project file is portable metadata: a closure authored on Windows is
/// validated on Linux and the reverse. Judging the stored paths by whether the
/// running host calls them absolute makes the ordering rule evaporate for the
/// foreign spelling — the persisted order would go unchecked in exactly the
/// case where nothing on this host can re-derive it. Driving both spellings
/// means one direction is always the foreign one, whichever runner executes
/// this, so a regression to a host-relative judgment fails on every platform
/// rather than on a single CI leg.
#[test]
fn source_ordering_is_enforced_for_either_desktop_path_syntax() {
    let digest = ContentDigest::from_bytes([0x7c; 32]);
    for (directory, separator) in [(r"C:\Foundry\Models", '\\'), ("/opt/foundry/models", '/')] {
        let first = PathBuf::from(format!("{directory}{separator}a.lib"));
        let second = PathBuf::from(format!("{directory}{separator}b.lib"));
        assert!(
            is_portable_absolute_path(&first) && is_portable_absolute_path(&second),
            "{directory} must spell absolute desktop identities"
        );
        assert!(first < second, "{directory} fixture must ascend by path");

        let pin = |path: PathBuf| ModelSourcePin { path, digest };
        let edge = |owner: PathBuf, requested: &str, target: PathBuf| ModelSourceEdge {
            owner,
            requested_path: requested.to_owned(),
            target,
        };
        let context = |root: PathBuf, closure: Vec<ModelSourcePin>, edges: Vec<ModelSourceEdge>| {
            ProjectExecutionContext {
                schema_version: PROJECT_EXECUTION_CONTEXT_SCHEMA_VERSION,
                simulation_plan: SimSetupState::new().setup,
                model_libraries: vec![ProjectModelLibrary {
                    name: "ordering-fixture".to_owned(),
                    pdk_name: String::new(),
                    technology_node: String::new(),
                    root_path: Some(root),
                    source_authority: ModelSourceAuthority::External,
                    source_closure: closure,
                    source_contents: Vec::new(),
                    source_edges: edges,
                    models: HashMap::new(),
                    top_level_models: HashMap::new(),
                    section_models: HashMap::new(),
                    subcircuits: HashMap::new(),
                    model_definition_metadata: HashMap::new(),
                    datasheets: BTreeMap::new(),
                    corners: HashMap::new(),
                    declared_sections: Vec::new(),
                    skipped_definitions: Vec::new(),
                    version: String::new(),
                }],
                library_devices: Vec::new(),
            }
        };

        let descending_closure = context(
            second.clone(),
            vec![pin(second.clone()), pin(first.clone())],
            Vec::new(),
        )
        .validate()
        .expect_err("a descending closure must be rejected on any host");
        assert!(
            descending_closure.contains("must be strictly sorted by canonical path"),
            "{descending_closure}"
        );

        let descending_edges = context(
            first.clone(),
            vec![pin(first.clone()), pin(second.clone())],
            vec![
                edge(second.clone(), "a.lib", first.clone()),
                edge(first.clone(), "b.lib", second.clone()),
            ],
        )
        .validate()
        .expect_err("descending resolution edges must be rejected on any host");
        assert!(
            descending_edges
                .contains("must be strictly sorted by owner, requested path, and target"),
            "{descending_edges}"
        );

        context(
            first.clone(),
            vec![pin(first.clone()), pin(second.clone())],
            vec![
                edge(first.clone(), "b.lib", second.clone()),
                edge(second.clone(), "a.lib", first.clone()),
            ],
        )
        .validate()
        .expect("an ascending closure and edge list remain valid project metadata");
    }
}

#[test]
fn disconnected_source_subgraph_is_rejected_even_when_every_member_has_an_edge() {
    let directory = std::env::temp_dir().join("rspice-disconnected-persisted-graph");
    let root = directory.join("root.lib");
    let reachable = directory.join("reachable.inc");
    let orphan = directory.join("orphan.inc");
    let digest = crate::product::ContentDigest::from_bytes([0x33; 32]);
    let mut source_closure = vec![
        ModelSourcePin {
            path: root.clone(),
            digest,
        },
        ModelSourcePin {
            path: reachable.clone(),
            digest,
        },
        ModelSourcePin {
            path: orphan.clone(),
            digest,
        },
    ];
    source_closure.sort_by(|left, right| left.path.cmp(&right.path));
    let mut source_edges = vec![
        ModelSourceEdge {
            owner: root.clone(),
            requested_path: "reachable.inc".to_owned(),
            target: reachable,
        },
        ModelSourceEdge {
            owner: orphan.clone(),
            requested_path: "orphan.inc".to_owned(),
            target: orphan.clone(),
        },
    ];
    source_edges.sort();
    let context = ProjectExecutionContext {
        schema_version: PROJECT_EXECUTION_CONTEXT_SCHEMA_VERSION,
        simulation_plan: SimSetupState::new().setup,
        model_libraries: vec![ProjectModelLibrary {
            name: "disconnected".to_owned(),
            pdk_name: String::new(),
            technology_node: String::new(),
            root_path: Some(root),
            source_authority: ModelSourceAuthority::External,
            source_closure,
            source_contents: Vec::new(),
            source_edges,
            models: HashMap::new(),
            top_level_models: HashMap::new(),
            section_models: HashMap::new(),
            subcircuits: HashMap::new(),
            model_definition_metadata: HashMap::new(),
            datasheets: BTreeMap::new(),
            corners: HashMap::new(),
            declared_sections: Vec::new(),
            skipped_definitions: Vec::new(),
            version: String::new(),
        }],
        library_devices: Vec::new(),
    };

    let error = context
        .validate()
        .expect_err("all closure members must be root-reachable");
    assert!(error.contains("not reachable from root_path"), "{error}");
}
