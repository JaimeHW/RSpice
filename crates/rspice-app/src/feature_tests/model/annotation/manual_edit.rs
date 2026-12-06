//! Manual renames after a renumbering, across projection, history and native persistence.

use super::*;
use rspice_app_state::state::SchematicSnapshot;

fn executable_fixture() -> Fixture {
    let mut fixture = fixture(&["V42"]);
    let catalog = &mut fixture.state.model.workspace.content.configuration_sets;
    let configuration = catalog.find(fixture.configuration).unwrap();
    let mut definition = configuration.definition().clone();
    // The voltage source is a primitive; the executable DUT is the root.
    definition.dut_path = "/".to_owned();
    let revision = configuration.revision();
    catalog
        .update(fixture.configuration, revision, definition)
        .unwrap();
    publish(&mut fixture);
    fixture
}

fn rename(fixture: &mut Fixture, name: &str) -> Result<bool, String> {
    let expected = fixture
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == fixture.sources[0])
        .unwrap()
        .clone();
    fixture
        .state
        .model
        .rename_component_transaction(&expected, name.to_owned())
}

fn assert_projection(fixture: &Fixture, name: &str) {
    assert_component_references(fixture, &[name]);
    let state = &fixture.state;
    let projection = state
        .model
        .workspace
        .design_projection(
            &state.model.library_manager,
            &state.model.workspace.content.active_schematic_reference(),
            &state.model.schematic,
        )
        .unwrap();
    let projected = projection.root_schematic().unwrap();
    assert_eq!(
        projected
            .document()
            .components
            .iter()
            .find(|c| c.id == fixture.sources[0])
            .unwrap()
            .name,
        name
    );
    assert_eq!(
        projected
            .document()
            .components
            .iter()
            .find(|c| c.id == fixture.dependents[0])
            .unwrap()
            .params,
        format!("vref={name}")
    );
}

#[test]
fn annotation_and_repeated_manual_edits_share_a_reversible_history_chain() {
    let mut fixture = executable_fixture();
    rename(&mut fixture, "V42").unwrap();
    rename(&mut fixture, "V8").unwrap();
    for name in ["V42", "V1", "V42"] {
        assert!(
            fixture.state.undo_project_design().unwrap().is_some(),
            "undo {name}"
        );
        assert_projection(&fixture, name);
    }
    for name in ["V1", "V42", "V8"] {
        assert!(
            fixture.state.redo_project_design().unwrap().is_some(),
            "redo {name}"
        );
        assert_projection(&fixture, name);
    }
}

#[test]
fn manual_annotation_refusal_is_atomic_at_commit_and_history_boundaries() {
    for history in [false, true] {
        // A saved output that can take no further revision refuses the
        // rename, and the Undo of one, before anything changes.
        {
            let failure = "output revision";
            let mut fixture = executable_fixture();
            if history {
                rename(&mut fixture, "V42").unwrap();
            }
            let state = &mut fixture.state;
            state
                .model
                .workspace
                .content
                .plan_data_mut(fixture.plan)
                .unwrap()
                .saved_outputs[0]
                .revision = ObjectRevision::new(u64::MAX).unwrap();
            let before = SchematicSnapshot::capture(state.model.schematic.document());
            let catalog = state.model.workspace.content.design_management.clone();
            let configurations = state.model.workspace.content.configuration_sets.clone();
            let outputs = state
                .model
                .workspace
                .content
                .plan_data(fixture.plan)
                .unwrap()
                .saved_outputs
                .clone();
            let revision = state.model.workspace.content.project.revision();
            let undo_len = state.model.project_design_history.undo.len();
            if history {
                assert!(!state.model.can_undo_project_design(), "{failure}");
                assert!(
                    !matches!(state.undo_project_design(), Ok(Some(_))),
                    "{failure}"
                );
            } else {
                assert!(rename(&mut fixture, "V42").is_err(), "{failure}");
            }
            let state = &fixture.state;
            assert!(
                before.is_equal_document(state.model.schematic.document()),
                "{failure}"
            );
            assert_eq!(state.model.workspace.content.design_management, catalog);
            assert_eq!(
                state.model.workspace.content.configuration_sets,
                configurations
            );
            assert_eq!(
                state
                    .model
                    .workspace
                    .content
                    .plan_data(fixture.plan)
                    .unwrap()
                    .saved_outputs,
                outputs
            );
            assert_eq!(state.model.workspace.content.project.revision(), revision);
            assert_eq!(state.model.project_design_history.undo.len(), undo_len);
        }
    }
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn manual_annotation_names_and_references_survive_native_save_and_reopen() {
    use rspice_app_services::workbench::lifecycle::project_lifecycle::{
        self, DestinationAuthority, SaveScope,
    };
    let mut fixture = executable_fixture();
    rename(&mut fixture, "V42").unwrap();
    let path = std::env::temp_dir().join(format!(
        "rspice-manual-annotation-{}.rspiceproj",
        uuid::Uuid::new_v4()
    ));
    for (step, name) in ["V42", "V1", "V42"].into_iter().enumerate() {
        project_lifecycle::save_native(
            &mut fixture.state,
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
        let reference = loaded.file.workspace.active_schematic_reference();
        let source = loaded.schematic_editor(&reference.key()).unwrap();
        let workspace = rspice_app_state::state::ProjectWorkspace::from_parts(
            loaded.file.workspace.clone(),
            loaded.workspace_session.clone(),
        );
        let projection = workspace
            .design_projection(&loaded.file.libraries, &reference, &source)
            .unwrap();
        for schematic in [
            source.document(),
            projection.root_schematic().unwrap().document(),
        ] {
            assert_eq!(
                schematic
                    .components
                    .iter()
                    .find(|c| c.id == fixture.sources[0])
                    .unwrap()
                    .name,
                name
            );
            assert_eq!(
                schematic
                    .components
                    .iter()
                    .find(|c| c.id == fixture.dependents[0])
                    .unwrap()
                    .params,
                format!("vref={name}")
            );
            assert_eq!(
                schematic.probes[0].source_expression.as_deref(),
                Some(format!("I({name})").as_str())
            );
        }
        let outputs = &loaded
            .file
            .workspace
            .plan_data(fixture.plan)
            .unwrap()
            .saved_outputs;
        assert_eq!(outputs[0].source_expression, format!("I({name})"));
        assert_eq!(
            source.document().probes[0].saved_output_id,
            Some(outputs[0].id)
        );
        if step == 0 {
            assert!(fixture.state.undo_project_design().unwrap().is_some());
        }
        if step == 1 {
            assert!(fixture.state.redo_project_design().unwrap().is_some());
        }
    }
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("rspiceproj.bak"));
    let mut lock = path.into_os_string();
    lock.push(".rspice.lock");
    let _ = std::fs::remove_file(std::path::PathBuf::from(lock));
}
