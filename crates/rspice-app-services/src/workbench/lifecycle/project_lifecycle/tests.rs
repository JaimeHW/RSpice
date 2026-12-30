//! Tests for saving and copying a project, on the platform services' host.
//!
//! A save writes every unsaved document of the project, the results' own
//! write only the results, and a copy never rebinds the project it came
//! from.

use super::test_host::ServicesHost;
use super::*;
use crate::state::{ComponentType, Point, ViewType};
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_state::simulation::plan::AnalysisKind;
#[cfg(not(target_arch = "wasm32"))]
use rspice_project::persistence::native::NativeProjectStorage;

mod fingerprint_cache;
#[cfg(not(target_arch = "wasm32"))]
mod save_acceptance;

#[cfg(not(target_arch = "wasm32"))]
fn insert_ac_analysis(state: &mut ServicesHost) -> crate::product::AnalysisInstanceId {
    state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .expect("current project owns a stable plan")
        .insert(AnalysisKind::Ac)
        .expect("AC analysis inserts")
        .0
}

#[cfg(not(target_arch = "wasm32"))]
fn has_ac_analysis(setup: &rspice_simulation_contract::setup_state::SimulationSetup) -> bool {
    setup
        .stable_analysis_plan()
        .expect("current project owns a stable plan")
        .instances()
        .iter()
        .any(|instance| instance.kind() == AnalysisKind::Ac)
}

/// Write `content` as the project-wide Verilog-A source, the
/// source a project-wide edit reaches, creating it the first time.
fn edit_project_wide_source(state: &mut ServicesHost, content: &str) {
    let project = &mut state.model.workspace.content;
    if project.project_sources.get().is_some() {
        project.replace_project_source(content.to_owned()).unwrap();
    } else {
        project
            .insert_project_source_bundle(
                crate::state::ProjectSourceBundle::try_new(
                    crate::state::ProjectSourceOwner::ProjectWide,
                    "shared.va",
                    content,
                    [],
                    [],
                )
                .unwrap(),
            )
            .unwrap();
    }
}

#[test]
fn code_sources_change_generated_netlist_and_execution_identity() {
    let mut state = ServicesHost::default();
    let before = generated_netlist_input_digest(&state).unwrap();

    edit_project_wide_source(&mut state, "module edited; endmodule\n");

    assert_ne!(generated_netlist_input_digest(&state).unwrap(), before);
}

#[cfg(not(target_arch = "wasm32"))]
fn unique_path(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "rspice-lifecycle-{label}-{}-{}.rspiceproj",
        std::process::id(),
        uuid::Uuid::new_v4()
    ))
}

#[cfg(not(target_arch = "wasm32"))]
fn remove_project_artifacts(path: &Path) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(path.with_extension("rspiceproj.bak"));
    let mut lock = path.as_os_str().to_os_string();
    lock.push(".rspice.lock");
    let _ = std::fs::remove_file(PathBuf::from(lock));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn safe_mode_read_only_policy_blocks_native_project_writes_before_publication() {
    let path = unique_path("safe-mode-read-only");
    let mut state = ServicesHost::default();
    state.model.safe_mode.activate(
        crate::state::write_policy::LocalSafeModeOptions {
            isolate_prior_documents: false,
            reset_layout: false,
            open_project_read_only: true,
        },
        "protected session".to_owned(),
    );

    let error = save_native(
        &mut state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::UserSelected,
    )
    .expect_err("read-only safe mode must reject project writes");

    assert!(
        matches!(&error, ProjectLifecycleError::ReadOnly(reason) if reason == "Safe mode opened this project read-only.")
    );
    assert!(!path.exists());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn user_selected_native_publication_rejects_late_create_and_edit() {
    let path = unique_path("picker-cas");
    let missing = persistence::NativeStorage
        .observe_destination(&path)
        .expect("observe picker destination as missing");
    std::fs::write(&path, b"created after picker").expect("simulate late create");

    let create_conflict = persistence::NativeStorage
        .publish(&path, missing, b"local project bytes")
        .expect_err("late create must block publication");
    assert!(matches!(
        create_conflict,
        rspice_project::persistence::PersistenceError::ExternalChange
    ));
    assert_eq!(
        std::fs::read(&path).expect("read late create"),
        b"created after picker"
    );

    let accepted = persistence::NativeStorage
        .observe_destination(&path)
        .expect("capture exact picker-time bytes");
    std::fs::write(&path, b"edited after picker").expect("simulate late edit");
    let edit_conflict = persistence::NativeStorage
        .publish(&path, accepted, b"local project bytes")
        .expect_err("late edit must block publication");
    assert!(matches!(
        edit_conflict,
        rspice_project::persistence::PersistenceError::ExternalChange
    ));
    assert_eq!(
        std::fs::read(&path).expect("read late edit"),
        b"edited after picker"
    );
    remove_project_artifacts(&path);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn one_save_writes_every_unsaved_document_of_the_project() {
    let path = unique_path("active-overlay");
    let mut state = ServicesHost::default();
    state.model.schematic.session.editor.zoom = 1.25;
    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::UserSelected,
    )
    .expect("first full save");

    state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(4, 8));
    let ac_id = insert_ac_analysis(&mut state);
    state.model.schematic.session.editor.zoom = 1.75;
    assert!(
        save_native(
            &mut state,
            SaveScope::AllDocuments,
            &path,
            DestinationAuthority::Canonical,
        )
        .is_ok()
    );

    assert_eq!(
        state
            .platform
            .project_lifecycle
            .accepted_snapshot()
            .expect("accepted project")
            .clone_schematic_editor(&state.model.workspace.content.active_view.key())
            .expect("accepted active design")
            .session
            .editor
            .zoom,
        1.75,
        "a save keeps the editor session paired with the design"
    );
    let persisted = crate::io::load_project_file(&path).expect("reload saved project");
    let persisted_context = persisted.file.execution_context.expect("execution context");
    assert_eq!(
        persisted
            .file
            .workspace
            .schematic_buffers
            .get(&state.model.workspace.content.active_key())
            .expect("active buffer")
            .document()
            .components
            .len(),
        1
    );
    assert!(
        has_ac_analysis(&persisted_context.simulation_plan),
        "the plan is saved with the drawing in front"
    );
    assert_eq!(
        state
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("live project owns a stable plan")
            .instance(ac_id)
            .expect("a save keeps the exact live AC identity")
            .kind(),
        AnalysisKind::Ac
    );
    assert!(!has_unsaved_changes(&state));
    assert!(nothing_to_save(&state));
    remove_project_artifacts(&path);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn newer_edits_after_saved_snapshot_revoke_destructive_continuation() {
    let path = unique_path("continuation-guard");
    let mut state = ServicesHost::default();
    state
        .workbench
        .activate(rspice_app_state::workbench::workspace::Workspace::Design);
    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::UserSelected,
    )
    .expect("establish accepted snapshot");

    assert!(!has_unsaved_changes_fresh(&state));
    state
        .model
        .schematic
        .add_component(ComponentType::Capacitor, Point::new(6, 2));
    assert!(
        has_unsaved_changes_fresh(&state),
        "an edit made after the save needs another save before the project may be replaced"
    );

    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::Canonical,
    )
    .expect("save again");
    assert!(!has_unsaved_changes_fresh(&state));
    remove_project_artifacts(&path);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn save_all_commits_complete_working_set() {
    let path = unique_path("save-all");
    let mut state = ServicesHost::default();
    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::UserSelected,
    )
    .expect("first save");
    let ac_id = insert_ac_analysis(&mut state);

    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::Canonical,
    )
    .expect("save all");

    let persisted = crate::io::load_project_file(&path).expect("reload");
    let persisted_context = persisted.file.execution_context.expect("context");
    assert_eq!(
        persisted_context
            .simulation_plan
            .stable_analysis_plan()
            .expect("saved project owns a stable plan")
            .instance(ac_id)
            .expect("saved plan retains the exact AC identity")
            .kind(),
        AnalysisKind::Ac
    );
    assert!(!has_unsaved_changes(&state));
    remove_project_artifacts(&path);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn project_copy_does_not_rebind_or_clean_source_project() {
    let source = unique_path("copy-source");
    let copy = unique_path("copy-target");
    let mut state = ServicesHost::default();
    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &source,
        DestinationAuthority::UserSelected,
    )
    .expect("save source");
    let source_id = state.model.workspace.content.project.id();
    let source_receipt = state.platform.native_project_binding_receipt.clone();
    state
        .model
        .schematic
        .add_component(ComponentType::Capacitor, Point::new(1, 2));

    save_project_copy_native(&mut state, &copy).expect("save independent copy");

    assert_eq!(state.model.workspace.content.project.id(), source_id);
    assert_eq!(
        state.platform.native_project_binding_receipt,
        source_receipt
    );
    assert_eq!(
        canonical_native_path(&state.platform),
        Some(normalize_native_path(&source).expect("normalize source"))
    );
    assert!(has_unsaved_changes(&state));
    let copied = crate::io::load_project_file(&copy).expect("load copy");
    assert_ne!(copied.file.workspace.project.id(), source_id);
    remove_project_artifacts(&source);
    remove_project_artifacts(&copy);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn project_copy_rejects_direct_normalized_symlink_and_hardlink_aliases() {
    let source = unique_path("copy-alias-source");
    let hardlink = unique_path("copy-alias-hardlink");
    let symlink = unique_path("copy-alias-symlink");
    let mut state = ServicesHost::default();
    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &source,
        DestinationAuthority::UserSelected,
    )
    .expect("save canonical source");
    state
        .model
        .schematic
        .add_component(ComponentType::Diode, Point::new(7, 9));

    let direct = save_project_copy_native(&mut state, &source)
        .expect_err("direct canonical destination must be rejected");
    assert!(matches!(
        direct,
        ProjectLifecycleError::CopyDestinationIsCanonical
    ));

    let normalized_alias = source
        .parent()
        .expect("temporary parent")
        .join(".")
        .join(source.file_name().expect("source filename"));
    let normalized = save_project_copy_native(&mut state, &normalized_alias)
        .expect_err("normalized canonical alias must be rejected");
    assert!(matches!(
        normalized,
        ProjectLifecycleError::CopyDestinationIsCanonical
    ));

    std::fs::hard_link(&source, &hardlink).expect("create hardlink alias");
    let hardlinked = save_project_copy_native(&mut state, &hardlink)
        .expect_err("hardlink alias must be rejected");
    assert!(matches!(
        hardlinked,
        ProjectLifecycleError::CopyDestinationIsCanonical
    ));

    #[cfg(unix)]
    std::os::unix::fs::symlink(&source, &symlink).expect("create symlink alias");
    #[cfg(windows)]
    let symlink_created = std::os::windows::fs::symlink_file(&source, &symlink).is_ok();
    #[cfg(unix)]
    let symlink_created = true;
    if symlink_created {
        let symlinked = save_project_copy_native(&mut state, &symlink)
            .expect_err("symlink alias must be rejected");
        assert!(matches!(
            symlinked,
            ProjectLifecycleError::CopyDestinationIsCanonical
        ));
    }

    assert!(has_unsaved_changes(&state));
    remove_project_artifacts(&hardlink);
    remove_project_artifacts(&symlink);
    remove_project_artifacts(&source);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn deleted_source_allows_recovery_copy_but_unreadable_canonical_path_is_rejected() {
    let source = unique_path("deleted-copy-source");
    let recovery = unique_path("deleted-copy-recovery");
    let mut state = ServicesHost::default();
    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &source,
        DestinationAuthority::UserSelected,
    )
    .expect("establish canonical source");
    std::fs::remove_file(&source).expect("simulate external source deletion");
    std::fs::write(&recovery, b"picker-observed prior recovery bytes")
        .expect("create existing recovery destination");
    state
        .model
        .schematic
        .add_component(ComponentType::Diode, Point::new(12, 7));

    save_project_copy_native(&mut state, &recovery)
        .expect("missing source cannot alias an independent recovery destination");
    let recovered = crate::io::load_project_file(&recovery).expect("load recovery copy");
    assert_ne!(
        recovered.file.workspace.project.id(),
        state.model.workspace.content.project.id()
    );

    let unreadable = unique_path("remembered-unreadable-canonical");
    std::fs::write(&unreadable, b"not a project").expect("create unreadable canonical");
    let unreadable = normalize_native_path(&unreadable).expect("normalize unreadable path");
    let mut unreadable_state = ServicesHost::default();
    unreadable_state
        .platform
        .project_lifecycle
        .unreadable_native_binding = Some(persistence::UnreadableNativeBinding {
        canonical_path: unreadable.clone(),
        reason: "invalid project bytes".to_owned(),
    });
    let before = std::fs::read(&unreadable).expect("capture unreadable bytes");
    let error = save_project_copy_native(&mut unreadable_state, &unreadable)
        .expect_err("Save Copy cannot overwrite remembered unreadable authority");
    assert!(matches!(
        error,
        ProjectLifecycleError::CopyDestinationIsCanonical
    ));
    assert_eq!(std::fs::read(&unreadable).unwrap(), before);

    remove_project_artifacts(&source);
    remove_project_artifacts(&recovery);
    remove_project_artifacts(&unreadable);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn save_all_preserves_live_document_presentation_while_sanitizing_persisted_copy() {
    let path = unique_path("presentation-preservation");
    let view_path = unique_path("view-presentation");
    let mut state = ServicesHost::default();
    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::UserSelected,
    )
    .expect("save baseline");
    let active = state.model.workspace.content.active_view.clone();
    let open_count = state.model.workspace.content.open_views.len();
    state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(14, 3));
    let view = state
        .model
        .library_manager
        .get_library_mut(&active.library)
        .and_then(|library| library.get_cell_mut(&active.cell))
        .and_then(|cell| cell.get_view_mut(&active.view))
        .expect("active library view");
    view.modified = true;
    view.file_path = Some(view_path.clone());
    let governed_revision = state.model.library_manager.revision();

    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::Canonical,
    )
    .expect("save all");

    assert_eq!(state.model.workspace.content.active_view, active);
    assert_eq!(state.model.workspace.content.open_views.len(), open_count);
    assert_eq!(
        state.model.library_manager.revision(),
        governed_revision,
        "save acceptance must not manufacture a catalog revision"
    );
    let live = state
        .model
        .library_manager
        .get_library(&active.library)
        .and_then(|library| library.get_cell(&active.cell))
        .and_then(|cell| cell.get_view(&active.view))
        .expect("live active view");
    assert!(!live.modified);
    assert_eq!(live.file_path.as_deref(), Some(view_path.as_path()));

    let persisted = crate::io::load_project_file(&path).expect("reload persisted project");
    assert_eq!(
        persisted.file.libraries.revision(),
        governed_revision,
        "persistence sanitization must preserve the exact governed revision"
    );
    let persisted_view = persisted
        .file
        .libraries
        .get_library(&active.library)
        .and_then(|library| library.get_cell(&active.cell))
        .and_then(|cell| cell.get_view(&active.view))
        .expect("persisted active view");
    assert!(!persisted_view.modified);
    assert!(persisted_view.file_path.is_none());
    remove_project_artifacts(&path);
}

/// Publish one more sheet into a governed cell view, the way a sheet workflow
/// does: a reviewed catalog candidate through the project revision boundary.
#[cfg(not(target_arch = "wasm32"))]
fn add_sheet(state: &mut ServicesHost, reference: &CellViewRef, name: &str) {
    let key = reference.key();
    let mut candidate = (*state.model.workspace.content.design_management).clone();
    let catalog = candidate
        .sheet_catalog_mut(&key)
        .expect("the cell view is governed");
    let last = catalog.sheets().last().map(crate::state::DesignSheet::id);
    catalog
        .create_sheet(
            crate::state::SheetDefinition {
                name: name.to_owned(),
            },
            last,
        )
        .expect("the new sheet is valid");
    state
        .model
        .workspace
        .content
        .replace_design_management(candidate)
        .expect("publish the reviewed catalog");
}

#[cfg(not(target_arch = "wasm32"))]
fn sheet_names(project: &ProjectSnapshot, key: &str) -> Vec<String> {
    project
        .file
        .workspace
        .design_management
        .sheet_catalog(key)
        .expect("the cell view is governed")
        .sheets()
        .iter()
        .map(|sheet| sheet.name().to_owned())
        .collect()
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn one_save_writes_the_sheets_of_every_drawing() {
    let path = unique_path("cell-view-sheets");
    let mut state = ServicesHost::default();
    let active = state.model.workspace.content.active_schematic_reference();
    let other = CellViewRef::new(&active.library, "aux", "schematic");
    if let Some(library) = state.model.library_manager.get_library_mut(&other.library) {
        let mut cell = crate::state::Cell::new(&other.cell);
        cell.add_view(crate::state::View::new(&other.view, ViewType::Schematic));
        library.add_cell(cell);
    }
    state
        .model
        .workspace
        .insert_schematic_editor(other.key(), crate::state::SchematicState::default());
    for reference in [&active, &other] {
        state
            .model
            .workspace
            .content
            .design_management
            .bootstrap_for_cell_view(&reference.key(), "Main", [])
            .expect("governed sheet catalog");
    }
    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::UserSelected,
    )
    .expect("establish baseline");

    add_sheet(&mut state, &active, "Power");
    add_sheet(&mut state, &other, "Analog");
    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::Canonical,
    )
    .expect("save the project");

    let persisted = crate::io::load_project_file(&path).expect("reload the save");
    assert_eq!(
        sheet_names(&persisted, &active.key()),
        ["Main".to_owned(), "Power".to_owned()]
    );
    assert_eq!(
        sheet_names(&persisted, &other.key()),
        ["Main".to_owned(), "Analog".to_owned()],
        "the sheets of a drawing that is not in front are saved too"
    );
    assert_eq!(
        persisted.file.workspace.design_management.revision(),
        state.model.workspace.content.design_management.revision(),
        "the file records the revision the session is at"
    );
    remove_project_artifacts(&path);
}

/// Each part of the project that is edited apart from the drawing's own
/// objects leaves its document unsaved, still does once the results have
/// been written by themselves, and is in the file after a save.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn every_edited_part_of_the_project_stays_unsaved_until_a_save_writes_it() {
    use rspice_design::drc::{DrcSeverity, DrcViolationType, DrcWaiver};

    type Edit = fn(&mut ServicesHost, &CellViewRef);
    type Read = fn(&rspice_project::ProjectFile, &CellViewRef) -> serde_json::Value;
    fn json(value: &impl serde::Serialize) -> serde_json::Value {
        serde_json::to_value(value).expect("the part is written as JSON")
    }

    let path = unique_path("every-part");
    let mut state = ServicesHost::default();
    let drawing = state.model.workspace.content.active_schematic_reference();
    state
        .model
        .workspace
        .content
        .design_management
        .bootstrap_for_cell_view(&drawing.key(), "Main", [])
        .expect("governed sheet catalog");
    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::UserSelected,
    )
    .expect("establish baseline");

    let configuration = ProjectDocumentId::ProjectConfiguration;
    let parts: [(&str, ProjectDocumentId, Edit, Read); 4] = [
        (
            "the rule deck",
            configuration.clone(),
            |state, _| {
                state
                    .model
                    .workspace
                    .content
                    .design_rules
                    .set_severity(DrcViolationType::FloatingNode, DrcSeverity::Error)
                    .expect("the severity is set");
            },
            |file, _| json(&file.workspace.design_rules),
        ),
        (
            "the preferred values",
            configuration,
            |state, _| {
                state.model.workspace.content.standard_value_series =
                    rspice_vocabulary::quantity::ESeries::E96;
            },
            |file, _| json(&file.workspace.standard_value_series),
        ),
        (
            "a waiver",
            ProjectDocumentId::CellView(drawing.clone()),
            |state, _| {
                state
                    .model
                    .schematic
                    .waive(DrcWaiver {
                        rule: DrcViolationType::FloatingNode.rule_code().to_owned(),
                        object: "net:out".to_owned(),
                        reason: "Probed from outside".to_owned(),
                        author: "A reader".to_owned(),
                        waived_at_ms: 1,
                    })
                    .expect("the finding is waived");
            },
            |file, drawing| {
                json(
                    &file.workspace.schematic_buffers[&drawing.key()]
                        .document()
                        .waivers,
                )
            },
        ),
        (
            "a sheet",
            ProjectDocumentId::CellView(drawing.clone()),
            |state, drawing| add_sheet(state, drawing, "Power"),
            |file, drawing| {
                json(
                    &file
                        .workspace
                        .design_management
                        .sheet_catalog(&drawing.key())
                        .map(crate::state::SheetCatalog::sheets),
                )
            },
        ),
    ];
    for (part, document, edit, read) in parts {
        edit(&mut state, &drawing);
        assert_eq!(
            dirty_documents_fresh(&state),
            [document.clone()],
            "{part} was edited"
        );
        write_results(&mut state, &path, DestinationAuthority::Canonical)
            .expect("the results are written");
        assert_eq!(
            dirty_documents_fresh(&state),
            [document],
            "{part} is not saved by the results' write"
        );
        assert!(!nothing_to_save(&state), "{part}");

        save_native(
            &mut state,
            SaveScope::AllDocuments,
            &path,
            DestinationAuthority::Canonical,
        )
        .expect("save the project");
        assert!(!has_unsaved_changes_fresh(&state), "{part} is saved");
        let saved = crate::io::load_project_file(&path).expect("reload the save");
        let working = snapshot(&state).expect("capture the project");
        assert_eq!(
            read(&saved.file, &drawing),
            read(&working.file, &drawing),
            "{part} is in the file"
        );
    }
    remove_project_artifacts(&path);
}

/// How the results' write under way ends, waited for at most a minute.
#[cfg(not(target_arch = "wasm32"))]
fn write_ends(state: &mut ServicesHost) -> Result<(), ProjectLifecycleError> {
    let started = std::time::Instant::now();
    loop {
        if let Some((_, written)) = take_finished_results_write(state) {
            return written;
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "the results' write did not end"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// A write of the results that cannot start ends as one that failed: a run
/// that does not say where it is from cannot be put in the file, which stays
/// as it was, and the results wait for a save.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_results_write_that_cannot_start_ends_as_a_failure() {
    let path = unique_path("results-not-started");
    let mut state = ServicesHost::default();
    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::UserSelected,
    )
    .expect("save the project");
    let before = std::fs::read(&path).expect("the file reads");
    let own = canonical_native_path(&state.platform).expect("the project has a file");
    let run = state.model.simulation.start_run();
    run.mark_running().expect("the run starts");
    run.finish_lifecycle(crate::state::SimulationRunLifecycle::Completed)
        .expect("the run ends");

    start_results_write(&mut state, &own);
    assert!(write_ends(&mut state).is_err());
    assert!(state.platform.results_save.is_none());
    assert_eq!(std::fs::read(&path).expect("the file reads"), before);
    assert!(!nothing_to_save(&state), "a save has the run to write");
    remove_project_artifacts(&path);
}

/// What changes while the results are written to the file waits for the next
/// write: an edit stays unsaved, and a run deleted meanwhile leaves the file
/// with the next one, which stops the one before it or takes it in.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn what_changes_while_the_results_are_written_waits_for_the_next_write() {
    use crate::state::{SimulationRunLifecycle, SimulationRunProvenance};

    let path = unique_path("results-off-frame");
    let mut state = ServicesHost::default();
    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::UserSelected,
    )
    .expect("save the project");
    let own = canonical_native_path(&state.platform).expect("the project has a file");
    let [first, second] = [(), ()].map(|()| {
        let run = state.model.simulation.start_run();
        run.mark_running().expect("the run starts");
        run.finish_lifecycle(SimulationRunLifecycle::Completed)
            .expect("the run ends");
        run.restore_provenance(SimulationRunProvenance::LegacyUnattributed)
            .expect("the run says where it is from");
        run.run_id
    });
    let in_file = || {
        let saved = crate::io::load_project_file(&path).expect("the file reads");
        let runs = &saved.file.simulation_results.runs;
        runs.iter().filter_map(|run| run.run_id).collect::<Vec<_>>()
    };
    let results_wait = |state: &ServicesHost| {
        dirty_answer::fresh(&state.lifecycle_view(), DirtyComparison::results_unsaved)
    };

    start_results_write(&mut state, &own);
    state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(40, 40));
    state
        .model
        .simulation
        .delete_runs(|run| run.run_id != first);
    write_ends(&mut state).expect("the results are written");
    assert_eq!(in_file(), [second, first], "the newest first");
    assert!(results_wait(&state), "the deletion is not in the file");
    assert!(has_unsaved_changes_fresh(&state), "nor is the part");

    start_results_write(&mut state, &own);
    keep_results_now(&mut state).expect("the results are kept");
    assert!(state.platform.results_save.is_none());
    assert_eq!(in_file(), [second]);
    assert!(!results_wait(&state));
    assert!(has_unsaved_changes_fresh(&state), "the part is not saved");
    remove_project_artifacts(&path);
}

/// A test that names an analysis it no longer has, and a reference run the
/// project no longer holds, keep no save from being made: both are taken out
/// of the test, the reader is told, and the file opens as it was saved.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_save_drops_and_names_what_a_test_names_and_the_project_no_longer_holds() {
    use rspice_simulation_contract::saved_output::{SavedOutput, SavedOutputCompatibility};

    let path = unique_path("dead-references");
    let mut state = ServicesHost::default();
    let test = state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the project has a test")
        .id();
    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::UserSelected,
    )
    .expect("establish baseline");
    let data = state
        .model
        .workspace
        .content
        .plan_data_mut(test)
        .expect("the test's own data");
    data.saved_outputs.push(
        SavedOutput::new(
            "vout",
            "V(out)",
            SavedOutputCompatibility::only(crate::product::AnalysisInstanceId::new()),
        )
        .expect("a valid output"),
    );
    data.regression_baseline_run = Some(crate::product::RunId::new());
    assert_eq!(
        dirty_documents_fresh(&state),
        [ProjectDocumentId::SimulationPlan],
        "a dead reference does not stop the project being compared"
    );

    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::Canonical,
    )
    .expect("the project is saved");

    assert!(!has_unsaved_changes_fresh(&state));
    let said = state
        .model
        .log_buffer
        .entries()
        .map(|entry| entry.message.clone())
        .collect::<Vec<_>>();
    assert!(
        said.iter()
            .any(|said| said.contains("output vout named an analysis the test does not have")),
        "{said:?}"
    );
    assert!(
        said.iter()
            .any(|said| said.contains("no longer has a reference run")),
        "{said:?}"
    );
    let saved = crate::io::load_project_file(&path).expect("reload the save");
    assert!(saved.file.load_repairs.is_empty());
    let data = saved.file.workspace.plan_data(test).expect("its data");
    assert_eq!(data.regression_baseline_run, None);
    let output = &data.saved_outputs[0];
    assert!(
        matches!(&output.compatible_analyses, SavedOutputCompatibility::Chosen { analyses } if analyses.is_empty()),
        "{:?}",
        output.compatible_analyses
    );
    assert!(
        output.save,
        "it keeps its Save for the analysis chosen next"
    );
    remove_project_artifacts(&path);
}

/// Reverting the project's settings takes back each of them and leaves a
/// drawing the sheets it was given; reverting the drawing takes those back.
/// A run made after an edit is current in the session that opens its project
/// again: the drawing it ran is the drawing saved.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_run_made_after_an_edit_is_current_once_its_project_is_opened_again() {
    use rspice_simulation_contract::run_setup::TestSetup;

    let path = unique_path("run-reopened");
    let mut state = ServicesHost::default();
    let schematic = &mut state.model.schematic;
    let resistor = schematic.add_component(ComponentType::Resistor, Point::new(40, 40));
    let end = schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == resistor)
        .expect("the resistor")
        .terminal_positions()[0]
        .1;
    schematic.add_wire(vec![end, Point::new(end.x, end.y - 80)]);
    schematic.rebuild_connections_from_terminals(
        &[(resistor, "+".into(), end)],
        &crate::state::SheetMembership::default(),
    );
    assert_eq!(schematic.document().connections.len(), 1);
    state.sync_active_schematic_to_workspace();
    let model = &mut state.model;
    let projection = model
        .plan_inspect_design_projection()
        .expect("the design projects");
    let (design, stimuli) = model.design_read(&projection, model.open_test_choices());
    assert!(design.is_some(), "the design is digested");
    let test = model.sim_setup.stable_analysis_plan().expect("a test").id();
    let kept = TestSetup::of(
        &model.sim_setup,
        &model.workspace.content.simulation_plan_payloads,
        test,
    )
    .and_then(|setup| setup.kept(design, Vec::new(), stimuli))
    .expect("the test is kept");
    let run = model.simulation.start_run();
    run.setup = Some(kept);
    let (run, ran) = (run.run_id, run.clone());
    model.refresh_kept_setups();
    assert_eq!(
        model.simulation.retained.kept_setups.is_current(run),
        Some(true)
    );
    model.simulation.retained.runs = Default::default();
    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::UserSelected,
    )
    .expect("save the project");

    let saved = crate::io::load_project_file(&path).expect("open the project");
    let (sim_setup, models, _) = crate::io::restore_execution_context(
        saved.file.execution_context.expect("the saved tests"),
    )
    .expect("the tests are restored");
    let mut reopened = ServicesHost::default().model;
    reopened.library_manager = saved.file.libraries;
    reopened.workspace =
        crate::state::ProjectWorkspace::from_parts(saved.file.workspace, saved.workspace_session);
    reopened.sim_setup = sim_setup;
    reopened.model_library_manager = models;
    let front = reopened.workspace.content.active_schematic_reference();
    let mut drawing = reopened
        .workspace
        .clone_schematic_editor(&front.key())
        .expect("the drawing that ran");
    // Opening a drawing finds anew which wire ends follow which terminals.
    drawing.rebuild_connections_from_terminals(&[], &crate::state::SheetMembership::default());
    assert!(drawing.document().connections.is_empty());
    reopened.schematic = drawing;
    reopened.simulation.retained.runs = vec![ran].into();
    reopened.refresh_kept_setups();
    let judged = &reopened.simulation.retained.kept_setups;
    assert_eq!(
        judged
            .changes(run)
            .and_then(|changes| changes.sentence("Run 1")),
        None
    );
    assert_eq!(judged.is_current(run), Some(true));
    remove_project_artifacts(&path);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_revert_takes_back_all_of_one_document_and_none_of_another() {
    use rspice_design::drc::{DrcSeverity, DrcViolationType};

    let path = unique_path("revert-parts");
    let mut state = ServicesHost::default();
    let drawing = state.model.workspace.content.active_schematic_reference();
    state
        .model
        .workspace
        .content
        .design_management
        .bootstrap_for_cell_view(&drawing.key(), "Main", [])
        .expect("governed sheet catalog");
    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::UserSelected,
    )
    .expect("establish baseline");
    let saved = snapshot(&state).expect("capture the project");

    let content = &mut state.model.workspace.content;
    content
        .design_rules
        .set_severity(DrcViolationType::FloatingNode, DrcSeverity::Error)
        .expect("the severity is set");
    content.standard_value_series = rspice_vocabulary::quantity::ESeries::E96;
    add_sheet(&mut state, &drawing, "Power");
    let edited = [
        ProjectDocumentId::CellView(drawing.clone()),
        ProjectDocumentId::ProjectConfiguration,
    ];
    assert_eq!(dirty_documents_fresh(&state), edited);

    revert_document_model(
        &mut state.lifecycle_parts(),
        ProjectDocumentId::ProjectConfiguration,
    )
    .expect("the settings are reverted");
    assert_eq!(dirty_documents_fresh(&state), edited[..1]);
    assert_eq!(
        sheet_names(&snapshot(&state).unwrap(), &drawing.key()),
        ["Main", "Power"]
    );

    revert_cell_view(&mut state.model, &saved, &drawing).expect("the drawing is reverted");
    assert_eq!(
        sheet_names(&snapshot(&state).unwrap(), &drawing.key()),
        ["Main"]
    );
    assert!(!has_unsaved_changes_fresh(&state));
    remove_project_artifacts(&path);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn saving_a_cell_views_sheets_clears_the_unsaved_project_marker() {
    let path = unique_path("sheet-dirty-marker");
    let mut state = ServicesHost::default();
    let active = state.model.workspace.content.active_schematic_reference();
    state
        .model
        .workspace
        .content
        .design_management
        .bootstrap_for_cell_view(&active.key(), "Main", [])
        .expect("governed sheet catalog");
    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::UserSelected,
    )
    .expect("establish baseline");
    assert!(!state.model.workspace.content.project_metadata_dirty);

    add_sheet(&mut state, &active, "Power");
    add_sheet(&mut state, &active, "Digital");
    assert!(
        state.model.workspace.content.project_metadata_dirty,
        "two unsaved sheet edits light the marker"
    );

    save_native(
        &mut state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::Canonical,
    )
    .expect("save the project");

    assert!(
        !state.model.workspace.content.project_metadata_dirty,
        "the save that published the edit clears the marker instead of leaving it lit"
    );
    remove_project_artifacts(&path);
}
