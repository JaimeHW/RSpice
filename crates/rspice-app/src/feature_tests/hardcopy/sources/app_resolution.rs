//! Application-level hardcopy source resolution, in the cases that read
//! which result document the Results workspace has open.

use super::*;
use crate::feature_tests::hardcopy::{resolve_retained_hardcopy_source, source_reads};
use rspice_app_state::state::DrawingSheetTitleFieldId;
use rspice_app_state::state::SheetId;
use rspice_hardcopy_contract::HardcopyDocumentKind;
use rspice_hardcopy_contract::sources::HardcopySourceSet;

#[test]
fn a_results_document_that_is_no_longer_retained_is_not_printed() {
    let mut state = AppState::default();
    let mut run = SimulationRun::new(1);
    run.lifecycle = SimulationRunLifecycle::Completed;
    run.analyses.push(
        AnalysisResult::new(1, AnalysisType::Transient, "Transient").with_waveforms(vec![
            RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![0.0, 1.0], "#00ffff"),
        ]),
    );
    state.model.simulation.retained.runs.push(run);
    state.model.simulation.view.active_run_idx = Some(0);
    state.model.simulation.view.active_analysis_idx = Some(0);
    state.workbench.activate(Workspace::Results);
    state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::ResultDataset(DatasetId::new()));
    let active_run_key = format!(
        "project:{}:result-dataset:{}",
        state.model.workspace.content.project.id().as_uuid(),
        state.model.simulation.active_run().unwrap().dataset_id
    );

    assert!(!active_app_hardcopy_source_available(
        &state.model,
        &state.workbench,
        &*state.results,
    ));
    let error = resolve_retained_hardcopy_source(
        &state,
        &active_run_key,
        HardcopyScope::ActivePlotDocument,
    )
    .unwrap_err();
    assert!(matches!(error, HardcopySourceError::SourceNotRetained(_)));
}

#[test]
fn print_does_not_guess_a_background_design_document() {
    let mut state = AppState::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(Wire::segment(1, Point::new(0, 0), Point::new(10, 0)));
    assert!(
        state
            .workbench
            .documents
            .active(Workspace::Design)
            .is_none()
    );
    assert!(!active_app_hardcopy_source_available(
        &state.model,
        &state.workbench,
        &*state.results,
    ));
}

#[test]
fn global_app_resolver_uses_exact_active_design_registry_identity() {
    let mut state = AppState::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(Wire::segment(71, Point::new(0, 0), Point::new(20, 0)));
    let reference = state.model.workspace.content.active_view.clone();
    state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::CellView(reference.clone()));

    let source_key = format!(
        "project:{}:cell-view:{}",
        state.model.workspace.content.project.id().as_uuid(),
        state.model.workspace.content.active_key()
    );
    let first =
        resolve_retained_hardcopy_source(&state, &source_key, HardcopyScope::ActiveDocument)
            .unwrap();
    let second =
        resolve_retained_hardcopy_source(&state, &source_key, HardcopyScope::ActiveDocument)
            .unwrap();
    assert_eq!(
        first.authority().document_id(),
        second.authority().document_id()
    );
    assert_eq!(
        first.authority().revision(),
        state.model.workspace.content.project.revision()
    );
    assert!(first.source_key().contains(&reference.key()));
    let HardcopySemanticDocument::Schematic(schematic) = first.semantic_document() else {
        panic!("expected schematic")
    };
    assert_eq!(
        schematic.drawing_sheet.as_ref(),
        Some(
            &state
                .model
                .workspace
                .content
                .design_management
                .drawing_sheet_settings()
                .default_format
        )
    );
}

/// A printed schematic letters a source that follows a stimulus with the
/// stimulus's values, as the canvas does. The source's own fields hold no
/// drive, and printed from them it read as a source with no waveform.
#[test]
fn a_printed_schematic_letters_a_follower_with_its_stimulus_values() {
    use rspice_app_state::state::ComponentType;
    use rspice_app_state::state::stimulus_library::definition::StimulusDefinition;
    use rspice_design::schematic::value_label::component_value_label;

    let mut state = AppState::default();
    let mut stimulus = StimulusDefinition::new(
        "sensor_drive",
        ComponentType::VoltageSourceSin,
        rspice_app_state::state::stimulus_library::now_unix_ms,
    )
    .expect("stimulus");
    stimulus.value = "0".to_owned();
    stimulus.params = "va=3m freq=1k".to_owned();
    let id = state
        .model
        .schematic
        .add_component(ComponentType::VoltageSourceSin, Point::new(40, 40));
    let placed = state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("placed");
    stimulus
        .use_on(placed)
        .expect("the source follows the stimulus");
    let follower = placed.clone();
    state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(stimulus)
        .expect("insert");
    let driven = state
        .model
        .workspace
        .content
        .stimulus_library
        .driven(&follower)
        .into_owned();
    let expected = component_value_label(&driven).into_owned();
    assert!(expected.contains("3m"), "{expected}");
    assert_ne!(
        component_value_label(&follower),
        expected,
        "the follower's own fields letter something else"
    );

    let reference = state.model.workspace.content.active_view.clone();
    state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::CellView(reference));
    let source_key = format!(
        "project:{}:cell-view:{}",
        state.model.workspace.content.project.id().as_uuid(),
        state.model.workspace.content.active_key()
    );
    let printed =
        resolve_retained_hardcopy_source(&state, &source_key, HardcopyScope::ActiveDocument)
            .expect("the drawing prints");
    let HardcopySemanticDocument::Schematic(schematic) = printed.semantic_document() else {
        panic!("expected schematic")
    };
    let lettered = schematic
        .components
        .iter()
        .find(|printed| printed.component.id == id)
        .map(|printed| component_value_label(&printed.component).into_owned());
    assert_eq!(lettered.as_deref(), Some(expected.as_str()));
    let mark = |schematic: &rspice_hardcopy::sources::SemanticSchematic| {
        schematic
            .components
            .iter()
            .find(|printed| printed.component.id == id)
            .and_then(|printed| printed.stimulus.clone())
    };
    assert_eq!(
        mark(schematic).as_deref(),
        Some("sensor_drive"),
        "the page letters what the follower follows under its values"
    );

    // With its stimulus deleted, the page marks the follower as the canvas
    // does rather than printing a bare source.
    let held = follower.follows.expect("a follower");
    state
        .model
        .workspace
        .content
        .stimulus_library
        .delete(held)
        .expect("deleted");
    let printed =
        resolve_retained_hardcopy_source(&state, &source_key, HardcopyScope::ActiveDocument)
            .expect("the drawing prints");
    let HardcopySemanticDocument::Schematic(schematic) = printed.semantic_document() else {
        panic!("expected schematic")
    };
    assert_eq!(mark(schematic).as_deref(), Some("deleted stimulus"));
}

#[test]
fn ungoverned_current_sheet_and_worker_use_the_canvas_project_default() {
    let mut state = AppState::default();
    let reference = state.model.workspace.content.active_view.clone();
    state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::CellView(reference));
    let mut settings = state
        .model
        .workspace
        .content
        .design_management
        .drawing_sheet_settings()
        .clone();
    settings.default_format = settings
        .default_format
        .try_update(|draft| {
            draft.authored_size = rspice_app_state::state::AuthoredDrawingSheetSize::Standard {
                standard: rspice_app_state::state::DrawingSheetStandard::IsoA3,
            };
            draft.orientation = rspice_app_state::state::SchematicPageOrientation::Landscape;
        })
        .unwrap();
    settings.title_block_field_values.insert(
        DrawingSheetTitleFieldId::Organization,
        "RSpice Engineering".to_owned(),
    );
    let revision = state.model.workspace.content.design_management.revision();
    state
        .model
        .workspace
        .content
        .design_management
        .update_drawing_sheet_settings(revision, settings)
        .unwrap();
    assert!(
        state
            .model
            .workspace
            .content
            .design_management
            .sheet_catalog(&state.model.workspace.content.active_key())
            .is_none()
    );
    let expected_format = state
        .model
        .workspace
        .content
        .design_management
        .drawing_sheet_settings()
        .default_format
        .clone();
    let source_key = format!(
        "project:{}:cell-view:{}",
        state.model.workspace.content.project.id().as_uuid(),
        state.model.workspace.content.active_key()
    );

    let synchronous =
        resolve_retained_hardcopy_source(&state, &source_key, HardcopyScope::CurrentSheet).unwrap();
    let HardcopySemanticDocument::Schematic(schematic) = synchronous.semantic_document() else {
        panic!("expected schematic")
    };
    assert_eq!(schematic.drawing_sheet.as_ref(), Some(&expected_format));
    assert_eq!(
        schematic
            .drawing_sheet_title_values
            .get(&DrawingSheetTitleFieldId::Organization)
            .map(String::as_str),
        Some("RSpice Engineering")
    );

    let prepared = prepare_retained_hardcopy_resolution(
        source_reads(&state),
        &source_key,
        HardcopyScope::CurrentSheet,
    )
    .unwrap();
    let bytes = prepared.into_worker_snapshot_json().unwrap();
    let restored = PreparedRetainedHardcopyResolution::from_worker_snapshot_json(&bytes).unwrap();
    assert_eq!(restored.resolve_owned().unwrap(), synchronous);
}

#[test]
fn prepared_resolution_is_send_owned_and_snapshot_isolated() {
    fn assert_send<T: Send>() {}
    assert_send::<PreparedRetainedHardcopyResolution>();

    let mut state = AppState::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(Wire::segment(71, Point::new(0, 0), Point::new(20, 0)));
    let reference = state.model.workspace.content.active_view.clone();
    state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::CellView(reference));
    let source_key = format!(
        "project:{}:cell-view:{}",
        state.model.workspace.content.project.id().as_uuid(),
        state.model.workspace.content.active_key()
    );
    let synchronous =
        resolve_retained_hardcopy_source(&state, &source_key, HardcopyScope::ActiveDocument)
            .unwrap();
    let prepared = prepare_retained_hardcopy_resolution(
        source_reads(&state),
        &source_key,
        HardcopyScope::ActiveDocument,
    )
    .unwrap();
    state.model.schematic.document_mut_for_test().wires[0].points[1].x = 9_999;
    let worker_resolved = prepared.resolve_owned().unwrap();
    assert_eq!(worker_resolved, synchronous);
}

#[test]
fn enumeration_exposes_all_sheets_exact_members_and_available_named_sets() {
    let mut state = AppState::default();
    state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(Wire::segment(91, Point::new(0, 0), Point::new(20, 0)));
    let reference = state.model.workspace.content.active_view.clone();
    state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::CellView(reference));
    let active_key = state.model.workspace.content.active_key();
    let first_id = state
        .model
        .workspace
        .content
        .design_management
        .bootstrap_for_cell_view(&active_key, "First", [91])
        .unwrap();
    let second_id = state
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog_mut(&active_key)
        .unwrap()
        .create_sheet(sheet_definition("Second"), Some(first_id))
        .unwrap();
    let base_key = format!(
        "project:{}:cell-view:{}",
        state.model.workspace.content.project.id().as_uuid(),
        active_key
    );
    let first_key = format!("{base_key}:sheet:{first_id}");
    let first =
        resolve_retained_hardcopy_source(&state, &first_key, HardcopyScope::CurrentSheet).unwrap();
    let source_set = HardcopySourceSet::try_new(
        HardcopyDocumentId::new(),
        ObjectRevision::INITIAL,
        "First only",
        HardcopyDocumentKind::SchematicOrSymbol,
        HardcopyScope::NamedPrintSet("First only".to_owned()),
        vec![source_set_member_from_resolved(&first).unwrap()],
    )
    .unwrap();
    let set_key = source_set.source_key();
    state
        .model
        .workspace
        .content
        .save_hardcopy_source_set(source_set)
        .unwrap();

    let descriptors = enumerate_retained_hardcopy_sources(source_reads(&state));
    let base = descriptors
        .iter()
        .find(|descriptor| descriptor.source_key == base_key)
        .unwrap();
    assert!(base.supports_scope(&HardcopyScope::AllSheetsOrPanes));
    let sheet_keys = descriptors
        .iter()
        .filter(|descriptor| {
            descriptor
                .source_key
                .starts_with(&format!("{base_key}:sheet:"))
        })
        .map(|descriptor| descriptor.source_key.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        sheet_keys,
        [first_key, format!("{base_key}:sheet:{second_id}"),]
    );
    let named = descriptors
        .iter()
        .find(|descriptor| descriptor.source_key == set_key)
        .unwrap();
    assert!(named.availability.is_available());
    assert_eq!(
        named.allowed_scopes,
        [HardcopyScope::NamedPrintSet("First only".to_owned())]
    );
}

/// One cell view split into two sheets whose only wires lie on exactly the
/// same coordinates. A print path that ignores the sheet partition draws the
/// two sheets on top of each other, and these wire ids show it.
fn two_sheets_drawn_at_the_same_place() -> (AppState, String, [SheetId; 2]) {
    let mut state = AppState::default();
    for wire_id in [11, 22] {
        state
            .model
            .schematic
            .document_mut_for_test()
            .wires
            .push(Wire::segment(wire_id, Point::new(0, 0), Point::new(20, 0)));
    }
    let reference = state.model.workspace.content.active_view.clone();
    state
        .workbench
        .documents
        .activate(WorkspaceDocumentId::CellView(reference));
    let active_key = state.model.workspace.content.active_key();
    let design_management = &mut state.model.workspace.content.design_management;
    let first = design_management
        .bootstrap_for_cell_view(&active_key, "First", [11])
        .unwrap();
    let catalog = design_management.sheet_catalog_mut(&active_key).unwrap();
    let second = catalog
        .create_sheet(sheet_definition("Second"), Some(first))
        .unwrap();
    catalog
        .assign_objects(catalog.revision(), second, [22])
        .unwrap();
    let base_key = format!(
        "project:{}:cell-view:{active_key}",
        state.model.workspace.content.project.id().as_uuid()
    );
    (state, base_key, [first, second])
}

/// The wires on each printed page, in page order.
fn printed_wire_ids(resolved: &ResolvedHardcopyDocument) -> Vec<Vec<u64>> {
    let wires = |document: &HardcopySemanticDocument| match document {
        HardcopySemanticDocument::Schematic(schematic) => {
            schematic.wires.iter().map(|wire| wire.id).collect()
        }
        other => panic!("expected a schematic page, got {other:?}"),
    };
    match resolved.semantic_document() {
        HardcopySemanticDocument::Aggregate(aggregate) => aggregate
            .children
            .iter()
            .map(|child| wires(&child.document))
            .collect(),
        document => vec![wires(document)],
    }
}

#[test]
fn a_multi_sheet_cell_view_prints_every_sheet_on_its_own_page() {
    let (mut state, base_key, [first, second]) = two_sheets_drawn_at_the_same_place();
    let base = enumerate_retained_hardcopy_sources(source_reads(&state))
        .into_iter()
        .find(|descriptor| descriptor.source_key == base_key)
        .unwrap();
    // "Active document" would only repeat "All sheets" under a second name,
    // and it printed every sheet overlaid on one page.
    assert_eq!(
        base.allowed_scopes,
        [
            HardcopyScope::Selection,
            HardcopyScope::CurrentSheet,
            HardcopyScope::AllSheetsOrPanes,
        ]
    );
    assert!(matches!(
        resolve_retained_hardcopy_source(&state, &base_key, HardcopyScope::ActiveDocument),
        Err(HardcopySourceError::UnsupportedScope(
            HardcopyScope::ActiveDocument
        ))
    ));
    assert_eq!(
        printed_wire_ids(
            &resolve_retained_hardcopy_source(&state, &base_key, HardcopyScope::AllSheetsOrPanes)
                .unwrap()
        ),
        [vec![11], vec![22]]
    );
    for (sheet, wire) in [(first, 11), (second, 22)] {
        let sheet_key = format!("{base_key}:sheet:{sheet}");
        assert_eq!(
            printed_wire_ids(
                &resolve_retained_hardcopy_source(&state, &sheet_key, HardcopyScope::CurrentSheet)
                    .unwrap()
            ),
            [[wire]]
        );
    }
    assert_eq!(
        printed_wire_ids(
            &resolve_retained_hardcopy_source(&state, &base_key, HardcopyScope::CurrentSheet)
                .unwrap()
        ),
        [[11]]
    );
    let active_key = state.model.workspace.content.active_key();
    state
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog_mut(&active_key)
        .unwrap()
        .set_active(second)
        .unwrap();
    assert_eq!(
        printed_wire_ids(
            &resolve_retained_hardcopy_source(&state, &base_key, HardcopyScope::CurrentSheet)
                .unwrap()
        ),
        [[22]]
    );
}

#[test]
fn a_selection_prints_only_what_is_selected_on_the_active_sheet() {
    let (mut state, base_key, _) = two_sheets_drawn_at_the_same_place();
    // A selection made while every sheet was listed, as the navigator's
    // "All sheets" scope can, still holds the second sheet's wire.
    let selection = &mut state.model.schematic.session.editor.selection;
    selection.wires.insert(11);
    selection.wires.insert(22);
    assert_eq!(
        printed_wire_ids(
            &resolve_retained_hardcopy_source(&state, &base_key, HardcopyScope::Selection).unwrap()
        ),
        [[11]]
    );
}
