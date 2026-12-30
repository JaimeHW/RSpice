//! What design history refuses to undo.
//!
//! Each case is a guard that must fail closed rather than resolve: a modified
//! child, a read-only library, project safe mode or a dangling external
//! master. Undo that "fixes up" any of these silently discards work the
//! operator can still see on screen. A step refuses over nothing else: not
//! the project's revision, which every other edit moves, and not the tabs
//! that are open.

use crate::workbench::app_state::AppState;
use rspice_app_state::state::CellViewRef;
use rspice_app_state::state::DesignManagementCatalog;
use rspice_app_state::state::DrawingSheetDisplayUnit;
use rspice_app_state::state::OpenCellView;
use rspice_app_state::state::SchematicState;
use rspice_app_state::state::model_library::ProjectModelDefinition;
use rspice_app_state::state::write_policy::LocalSafeModeOptions;
use rspice_app_state::state::{Cell, ComponentType, LibraryCellInstance, Point, View, ViewType};
use rspice_app_state::workbench::app_state::design_history::*;
use std::collections::BTreeMap;

fn state_with_descended_hierarchy_record() -> (AppState, CellViewRef, CellViewRef) {
    let mut state = AppState::default();
    let parent_ref = state.model.workspace.content.active_view.clone();
    let before_parent = state.model.schematic.clone();
    let mut after_parent = before_parent.clone();
    after_parent.add_component(ComponentType::Resistor, Point::origin());
    let target = CellViewRef::new(&parent_ref.library, "child", "schematic");
    let mut child = SchematicState::default();
    child.add_component(ComponentType::Capacitor, Point::origin());
    let mut cell = Cell::new("child");
    cell.add_view(View::new("schematic", ViewType::Schematic));

    let open_views_before = state.model.workspace.content.open_views.clone();

    state
        .model
        .library_manager
        .get_library_mut(&target.library)
        .expect("target library")
        .add_cell(cell.clone());
    state
        .model
        .workspace
        .insert_schematic_editor(parent_ref.key(), after_parent.clone());
    state
        .model
        .workspace
        .insert_schematic_editor(target.key(), child.clone());
    state.model.schematic = child.clone();
    state
        .model
        .workspace
        .descend_into("X1".to_owned(), target.clone(), ViewType::Schematic);

    state
        .model
        .record_hierarchy_extraction(HierarchyExtractionHistoryEntry {
            parent_ref: parent_ref.clone(),
            target_schematic_ref: target.clone(),
            target_open_ref: target.clone(),
            before_parent,
            after_parent,
            child,
            target_cell: cell,
            open_views_before,
            open_views_after: state.model.workspace.content.open_views.clone(),
        });
    (state, parent_ref, target)
}

/// Undo has to restore the occurrence each document was being edited at, not
/// only which tab was in front: a breadcrumb left pointing through a cell the
/// undo removed addresses an instance that no longer exists.
#[test]
fn undo_and_redo_restore_the_occurrence_each_document_was_edited_at() {
    let (mut state, parent_ref, target) = state_with_descended_hierarchy_record();
    assert_eq!(
        state.model.workspace.content.occurrence_path().to_string(),
        "/X1"
    );

    assert!(
        state
            .undo_project_design()
            .expect("the recorded extraction undoes")
            .is_some()
    );
    assert_eq!(state.model.workspace.content.active_view, parent_ref);
    assert!(
        state.model.workspace.content.occurrence_path().is_root(),
        "the parent is a design root again once the child it was reached through is gone"
    );

    assert!(
        state
            .redo_project_design()
            .expect("the extraction redoes")
            .is_some()
    );
    assert_eq!(state.model.workspace.content.active_view, target);
    assert_eq!(
        state.model.workspace.content.occurrence_path().to_string(),
        "/X1",
        "redo returns to the occurrence the child was being edited at"
    );
}

fn state_with_hierarchy_record() -> (AppState, CellViewRef, CellViewRef) {
    hierarchy_record_in(AppState::default())
}

/// `state` with a Create hierarchy step on the project's history: a
/// resistor added to the parent, and a child holding a capacitor opened as
/// its own tab in front.
fn hierarchy_record_in(mut state: AppState) -> (AppState, CellViewRef, CellViewRef) {
    let parent_ref = state.model.workspace.content.active_view.clone();
    let before_parent = state.model.schematic.clone();
    let mut after_parent = before_parent.clone();
    after_parent.add_component(ComponentType::Resistor, Point::origin());
    let target = CellViewRef::new(&parent_ref.library, "child", "schematic");
    let mut child = SchematicState::default();
    child.add_component(ComponentType::Capacitor, Point::origin());
    let mut cell = Cell::new("child");
    cell.add_view(View::new("schematic", ViewType::Schematic));

    state
        .model
        .library_manager
        .get_library_mut(&target.library)
        .expect("target library")
        .add_cell(cell.clone());
    state
        .model
        .workspace
        .insert_schematic_editor(parent_ref.key(), after_parent.clone());
    state
        .model
        .workspace
        .insert_schematic_editor(target.key(), child.clone());
    state.model.schematic = child.clone();
    // The child opens as a tab of its own, as Create hierarchy opens it.
    let open_views_before = state.model.workspace.content.open_views.clone();
    state.model.workspace.content.active_view = target.clone();
    state
        .model
        .workspace
        .content
        .open_views
        .push(OpenCellView::new(target.clone(), ViewType::Schematic));
    let open_views_after = state.model.workspace.content.open_views.clone();
    state
        .model
        .record_hierarchy_extraction(HierarchyExtractionHistoryEntry {
            parent_ref: parent_ref.clone(),
            target_schematic_ref: target.clone(),
            target_open_ref: target.clone(),
            before_parent,
            after_parent,
            child,
            target_cell: cell,
            open_views_before,
            open_views_after,
        });
    (state, parent_ref, target)
}

#[test]
fn guarded_history_refuses_to_overwrite_a_modified_child() {
    let (mut state, _, _) = state_with_hierarchy_record();
    state.model.schematic.document_mut_for_test().components[0].value = "changed".to_owned();
    assert!(!state.model.can_undo_project_design());
    assert_eq!(state.undo_project_design().expect("guarded"), None);
}

#[test]
fn hierarchy_history_refuses_read_only_library_without_mutation() {
    let (mut state, _, target) = state_with_hierarchy_record();
    state
        .model
        .library_manager
        .get_library_mut(&target.library)
        .expect("target library")
        .read_only = true;

    assert!(!state.model.can_undo_project_design());
    assert!(state.undo_project_design().is_err());
    assert!(
        state
            .model
            .library_manager
            .get_library(&target.library)
            .and_then(|library| library.get_cell(&target.cell))
            .is_some()
    );
}

#[test]
fn hierarchy_history_refuses_project_read_only_safe_mode() {
    let (mut state, _, target) = state_with_hierarchy_record();
    state.model.safe_mode.activate(
        LocalSafeModeOptions {
            open_project_read_only: true,
            ..LocalSafeModeOptions::default()
        },
        "retained session".to_owned(),
    );

    assert!(!state.model.can_undo_project_design());
    assert!(state.undo_project_design().is_err());
    assert!(
        state
            .model
            .library_manager
            .get_library(&target.library)
            .and_then(|library| library.get_cell(&target.cell))
            .is_some()
    );
}

#[test]
fn hierarchy_history_refuses_dangling_external_master_reference() {
    let (mut state, _, target) = state_with_hierarchy_record();
    let unrelated = CellViewRef::new("work", "other", "schematic");
    let mut schematic = SchematicState::default();
    let id = schematic.add_component(ComponentType::CellInstance, Point::origin());
    let component = schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("instance");
    component.library_cell = Some(LibraryCellInstance::new(
        &target.library,
        &target.cell,
        "symbol",
    ));
    state
        .model
        .workspace
        .insert_schematic_editor(unrelated.key(), schematic);

    assert!(!state.model.can_undo_project_design());
    assert!(state.undo_project_design().is_err());
    assert!(
        state
            .model
            .library_manager
            .get_library(&target.library)
            .and_then(|library| library.get_cell(&target.cell))
            .is_some()
    );
}

#[test]
fn new_hierarchy_target_refuses_to_resolve_an_existing_dangling_instance() {
    let mut state = AppState::default();
    let target = CellViewRef::new("work", "child", "schematic");
    let id = state
        .model
        .schematic
        .add_component(ComponentType::CellInstance, Point::origin());
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("instance")
        .library_cell = Some(LibraryCellInstance::new("work", "child", "symbol"));

    assert!(validate_hierarchy_target_unreferenced(&state.model, &target).is_err());
    assert!(
        state
            .model
            .library_manager
            .get_library("work")
            .and_then(|library| library.get_cell("child"))
            .is_none()
    );
}

#[test]
fn project_undo_and_redo_preserve_parent_view_runtime() {
    let (mut state, parent, _) = state_with_hierarchy_record();
    let mut stored_parent_buffer = state
        .model
        .workspace
        .schematic_editor_mut(&parent.key())
        .expect("parent");
    let parent_buffer = &mut stored_parent_buffer.editor;
    parent_buffer.session.editor.zoom = 2.75;
    parent_buffer.session.editor.pan = (140.0, -35.0);
    drop(stored_parent_buffer);

    assert!(state.undo_project_design().expect("undo").is_some());
    assert_eq!(state.model.schematic.session.editor.zoom, 2.75);
    assert_eq!(state.model.schematic.session.editor.pan, (140.0, -35.0));

    state.model.schematic.session.editor.zoom = 1.5;
    state.model.schematic.session.editor.pan = (-20.0, 85.0);
    state.sync_active_schematic_to_workspace();
    assert!(state.redo_project_design().expect("redo").is_some());
    let parent_buffer = state
        .model
        .workspace
        .session
        .schematic_sessions
        .get(&parent.key())
        .expect("parent");
    assert_eq!(parent_buffer.editor.zoom, 1.5);
    assert_eq!(parent_buffer.editor.pan, (-20.0, 85.0));
}

#[test]
fn project_undo_and_redo_preserve_child_view_runtime() {
    let (mut state, _, _) = state_with_hierarchy_record();
    state.model.schematic.session.editor.zoom = 3.25;
    state.model.schematic.session.editor.pan = (75.0, -120.0);

    assert!(state.undo_project_design().expect("undo").is_some());
    assert!(state.redo_project_design().expect("redo").is_some());
    assert_eq!(state.model.schematic.session.editor.zoom, 3.25);
    assert_eq!(state.model.schematic.session.editor.pan, (75.0, -120.0));
}

/// A tab opened after the step refuses nothing, and Undo leaves it as it is.
#[test]
fn a_tab_opened_after_a_hierarchy_step_stays_open_and_unsaved_through_its_undo() {
    let (mut state, parent, _) = state_with_hierarchy_record();
    let unrelated = CellViewRef::new(&parent.library, "other", "schematic");
    let mut cell = Cell::new("other");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    state
        .model
        .library_manager
        .get_library_mut(&parent.library)
        .expect("the project's library")
        .add_cell(cell);
    let mut tab = OpenCellView::new(unrelated.clone(), ViewType::Schematic);
    tab.dirty = true;
    state.model.workspace.content.open_views.push(tab);

    assert!(state.undo_project_design().expect("undo").is_some());
    assert!(
        state
            .model
            .workspace
            .content
            .open_views
            .iter()
            .find(|view| view.reference == unrelated)
            .expect("the tab opened since stays open")
            .dirty
    );
}

/// A record names the document it restores, so undo brings that tab forward
/// instead of refusing because the operator moved on — and says so, because a
/// step that rewrites a background document without a word is a step the
/// operator cannot review.
#[test]
fn undo_activates_the_document_its_compensation_names_and_says_so() {
    let (mut state, parent, _) = state_with_hierarchy_record();
    assert_ne!(state.model.workspace.content.active_view, parent);

    assert!(state.model.can_undo_project_design());
    assert!(state.undo_project_design().expect("undo").is_some());

    assert_eq!(state.model.workspace.content.active_view, parent);
    let announcement = format!(
        "Undo of \u{201c}create hierarchical cell\u{201d} switched to {} to restore it.",
        parent.display_path()
    );
    assert!(
        state.prompt_text().is_some_and(|text| text == announcement),
        "an undo that moves the operator has to say where it went"
    );
}

/// A record states which documents it restores, so navigation, sheet
/// restoration and review all read the same list instead of re-deriving it
/// from whichever variant the record happens to be.
#[test]
fn an_extraction_names_both_documents_it_restores() {
    let (state, parent, target) = state_with_hierarchy_record();
    let record = state
        .model
        .project_design_history
        .undo
        .last()
        .expect("the recorded extraction");
    let named = record
        .header
        .documents()
        .iter()
        .map(|document| document.reference().clone())
        .collect::<Vec<_>>();
    assert_eq!(named, vec![parent, target]);
}

/// Every project transaction takes a position in the one undo order when it
/// commits, and takes a fresh one each time it crosses between the stacks —
/// Undo asks which step moved last, not which was authored first.
#[test]
fn project_records_are_stamped_and_restamped_as_they_cross_the_stacks() {
    let (mut state, _, _) = state_with_hierarchy_record();
    let committed = state
        .model
        .project_undo_sequence()
        .expect("a committed record");
    assert_ne!(committed, 0, "a committed record is never unstamped");

    assert!(state.undo_project_design().expect("undo").is_some());
    let undone = state
        .model
        .project_redo_sequence()
        .expect("the record moved to the redo stack");
    assert!(undone > committed);

    assert!(state.redo_project_design().expect("redo").is_some());
    assert!(
        state
            .model
            .project_undo_sequence()
            .expect("the record moved back")
            > undone
    );
}

/// Undo puts a restored object back on the sheet it was drawn on. Landing it
/// on whichever sheet happens to be active would redraw the design.
#[test]
fn undo_restores_objects_to_the_sheet_they_were_recorded_on() {
    use rspice_app_state::state::SheetDefinition;

    let mut state = AppState::default();
    state.open_project_session();
    let parent_ref = state.model.workspace.content.active_view.clone();
    let kept = state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::origin());
    let extracted = state
        .model
        .schematic
        .add_component(ComponentType::Capacitor, Point::new(40, 0));
    let key = parent_ref.key();
    let first = state
        .model
        .workspace
        .content
        .design_management
        .bootstrap_for_cell_view(&key, "Sheet 1", [kept, extracted])
        .expect("first sheet");
    let catalog = state
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog_mut(&key)
        .expect("sheet catalog");
    let second = catalog
        .create_sheet(
            SheetDefinition {
                name: "Sheet 2".to_owned(),
            },
            Some(first),
        )
        .expect("second sheet");
    catalog
        .assign_objects(catalog.revision(), second, [extracted])
        .expect("the extracted object is drawn on the second sheet");

    let before_parent = state.model.schematic.clone();
    let mut after_parent = before_parent.clone();
    after_parent
        .document_mut_for_test()
        .components
        .retain(|component| component.id != extracted);
    let target = CellViewRef::new(&parent_ref.library, "child", "schematic");
    let mut child = SchematicState::default();
    child.add_component(ComponentType::Capacitor, Point::origin());
    let mut cell = Cell::new("child");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    state
        .model
        .library_manager
        .get_library_mut(&target.library)
        .expect("target library")
        .add_cell(cell.clone());
    state
        .model
        .workspace
        .insert_schematic_editor(parent_ref.key(), after_parent.clone());
    state
        .model
        .workspace
        .insert_schematic_editor(target.key(), child.clone());
    state.model.schematic = child.clone();
    state.model.workspace.content.active_view = target.clone();
    state
        .model
        .record_hierarchy_extraction(HierarchyExtractionHistoryEntry {
            parent_ref: parent_ref.clone(),
            target_schematic_ref: target.clone(),
            target_open_ref: target.clone(),
            before_parent,
            after_parent,
            child,
            target_cell: cell,
            open_views_before: state.model.workspace.content.open_views.clone(),
            open_views_after: state.model.workspace.content.open_views.clone(),
        });

    // Extraction leaves the catalog holding only what the parent still draws.
    let catalog = state
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog_mut(&key)
        .expect("sheet catalog");
    catalog
        .reconcile_object_assignments(catalog.revision(), [kept], Some(first))
        .expect("the extracted object leaves the catalog with the design");
    assert_eq!(
        state
            .model
            .workspace
            .content
            .design_management
            .sheet_catalog(&key)
            .expect("sheet catalog")
            .sheet_for_object(extracted),
        None
    );

    assert!(state.undo_project_design().expect("undo").is_some());

    assert_eq!(
        state
            .model
            .workspace
            .content
            .design_management
            .sheet_catalog(&key)
            .expect("sheet catalog")
            .sheet_for_object(extracted),
        Some(second),
        "the restored object returns to its own sheet, not the active one"
    );
}

fn state_with_design_management_record()
-> (AppState, DesignManagementCatalog, DesignManagementCatalog) {
    let mut state = AppState::default();
    state.open_project_session();
    let owner = state.model.workspace.content.active_schematic_reference();
    let before = (*state.model.workspace.content.design_management).clone();
    let mut candidate = before.clone();
    candidate
        .bootstrap_for_cell_view(&owner.key(), "Main", [1])
        .expect("bootstrap reviewed sheet catalog");
    state
        .model
        .workspace
        .content
        .replace_design_management(candidate)
        .expect("publish reviewed catalog");
    let after = (*state.model.workspace.content.design_management).clone();
    state
        .model
        .record_design_management_transaction(DesignManagementHistoryEntry {
            description: "apply reviewed design-management changes".to_owned(),
            owner,
            before: before.clone(),
            after: after.clone(),
            before_schematics: BTreeMap::new(),
            after_schematics: BTreeMap::new(),
            references: Default::default(),
        });
    (state, before, after)
}

#[test]
fn design_management_history_round_trips_semantics_with_monotonic_revisions() {
    let (mut state, before, after) = state_with_design_management_record();
    let committed_revision = state.model.workspace.content.project.revision();
    let initial_epoch = state.model.design_execution_epoch;
    assert!(state.model.can_undo_project_design());

    assert_eq!(
        state.undo_project_design().expect("undo"),
        Some("apply reviewed design-management changes".to_owned())
    );
    assert!(design_management_semantics_match(
        &state.model.workspace.content.design_management,
        &before
    ));
    assert!(state.model.workspace.content.project.revision() > committed_revision);
    let undo_revision = state.model.workspace.content.project.revision();
    assert_eq!(
        state.model.design_execution_epoch,
        initial_epoch.wrapping_add(1)
    );
    assert!(state.model.can_redo_project_design());

    assert!(state.redo_project_design().expect("redo").is_some());
    assert!(design_management_semantics_match(
        &state.model.workspace.content.design_management,
        &after
    ));
    assert!(state.model.workspace.content.project.revision() > undo_revision);
    assert_eq!(
        state.model.design_execution_epoch,
        initial_epoch.wrapping_add(2)
    );
}

/// Every edit of the project moves its revision. A sheet edit still undoes
/// after one, as long as the sheets are the ones it left.
#[test]
fn a_sheet_edit_undoes_after_another_edit_moved_the_projects_revision() {
    let (mut state, before, _after) = state_with_design_management_record();
    state
        .model
        .workspace
        .content
        .project
        .advance_revision()
        .expect("another project edit");

    assert!(state.model.can_undo_project_design());
    assert!(state.undo_project_design().expect("undo").is_some());
    assert!(design_management_semantics_match(
        &state.model.workspace.content.design_management,
        &before
    ));
}

/// A sheet edit puts the project's sheet settings back with the sheets, so
/// settings changed since are work it must not write over.
#[test]
fn a_sheet_edit_refuses_to_undo_once_the_project_sheet_settings_changed() {
    let (mut state, _before, _after) = state_with_design_management_record();
    let mut catalog = (*state.model.workspace.content.design_management).clone();
    let mut settings = catalog.drawing_sheet_settings().clone();
    settings.default_format.display_unit = DrawingSheetDisplayUnit::Inches;
    catalog
        .update_drawing_sheet_settings(catalog.revision(), settings.clone())
        .expect("the project's sheet settings change");
    state
        .model
        .workspace
        .content
        .replace_design_management(catalog)
        .expect("the change is published");

    assert!(!state.model.can_undo_project_design());
    assert_eq!(state.undo_project_design().expect("guarded"), None);
    assert_eq!(
        *state
            .model
            .workspace
            .content
            .design_management
            .drawing_sheet_settings(),
        settings,
        "the settings changed since are kept"
    );
}

#[test]
fn design_management_history_refuses_read_only_project_without_mutation() {
    let (mut state, _before, after) = state_with_design_management_record();
    state.model.safe_mode.activate(
        LocalSafeModeOptions {
            open_project_read_only: true,
            ..LocalSafeModeOptions::default()
        },
        "retained session".to_owned(),
    );

    assert!(!state.model.can_undo_project_design());
    assert!(state.undo_project_design().is_err());
    assert!(design_management_semantics_match(
        &state.model.workspace.content.design_management,
        &after
    ));
}

#[test]
fn symbol_definition_candidate_is_atomic_and_globally_undoable() {
    let mut state = AppState::default();
    state.open_project_session();
    let library_name = state.model.workspace.content.active_view.library.clone();
    let mut candidate = state.model.library_manager.clone();
    let mut cell = Cell::new("imported_symbol");
    let mut view = View::new("symbol", ViewType::Symbol);
    view.metadata
        .insert("rspice.symbol.test".to_owned(), "revision-1".to_owned());
    cell.add_view(view);
    candidate
        .get_library_mut(&library_name)
        .expect("writable project library")
        .add_cell(cell);

    let committed = publish_symbol_definition_candidate(
        &mut state.model,
        candidate,
        &library_name,
        "imported_symbol",
        "import symbol definition",
    )
    .expect("publish");

    assert_eq!(state.model.workspace.content.project.revision(), committed);
    assert!(state.model.workspace.content.project_metadata_dirty);
    // A save writes into the view that and when it was saved, which is no edit.
    let libraries = &mut state.model.library_manager;
    libraries.mark_all_views_clean_runtime();
    libraries.record_writable_views_saved_runtime(1);
    assert!(state.model.can_undo_project_design());
    assert!(state.undo_project_design().expect("undo").is_some());
    assert!(
        state
            .model
            .library_manager
            .get_library(&library_name)
            .and_then(|library| library.get_cell("imported_symbol"))
            .is_none()
    );
    assert!(state.redo_project_design().expect("redo").is_some());
    assert!(
        state
            .model
            .library_manager
            .get_library(&library_name)
            .and_then(|library| library.get_cell("imported_symbol"))
            .is_some()
    );
}

/// A symbol taken in with the model file it names is one step: Undo takes
/// both back, Redo brings both, and once the file changed neither is taken
/// back.
#[test]
fn a_symbol_and_the_model_file_it_came_with_are_one_step() {
    let mut state = AppState::default();
    state.open_project_session();
    let library_name = state.model.workspace.content.active_view.library.clone();
    let mut candidate = state.model.library_manager.clone();
    let mut cell = Cell::new("myamp");
    cell.add_view(View::new("symbol", ViewType::Symbol));
    candidate
        .get_library_mut(&library_name)
        .expect("writable project library")
        .add_cell(cell);
    let file = rspice_app_state::state::model_library::ModelLibrary::new("myamp");
    publish_symbol_with_model_file(
        &mut state.model,
        candidate,
        &library_name,
        "myamp",
        Some(file),
        "import symbol",
    )
    .expect("publish");
    let held = |state: &AppState| {
        let library = state.model.library_manager.get_library(&library_name);
        (
            library
                .and_then(|library| library.get_cell("myamp"))
                .is_some(),
            (state.model.model_library_manager.get_library("myamp")).is_some(),
        )
    };
    assert_eq!(held(&state), (true, true));

    assert!(state.undo_project_design().expect("undo").is_some());
    assert_eq!(held(&state), (false, false));
    assert!(state.redo_project_design().expect("redo").is_some());
    assert_eq!(held(&state), (true, true));

    let mut changed = state
        .model
        .model_library_manager
        .get_library("myamp")
        .expect("the model file")
        .clone();
    changed.version = "2".to_owned();
    state.model.model_library_manager.add_library(changed);
    assert!(!state.model.can_undo_project_design());
    assert_eq!(state.undo_project_design(), Ok(None));
    assert_eq!(held(&state), (true, true));
}

/// The binding one placement of a project cell currently carries.
fn placed_binding<'a>(
    state: &'a AppState,
    document: &CellViewRef,
    object: u64,
) -> &'a LibraryCellInstance {
    state
        .model
        .workspace
        .content
        .schematic_buffers
        .get(&document.key())
        .expect("the buffer that placed the master")
        .document()
        .components
        .iter()
        .find(|component| component.id == object)
        .expect("the placed instance")
        .library_cell
        .as_ref()
        .expect("a placement keeps its binding even when its master is gone")
}

/// A published cell is undone from a document that never placed it, while a
/// second buffer holds an instance of it. That buffer is not named by the
/// record, so nothing in the transaction re-checks it: without the sweep it
/// keeps the copy of the master's netlist identity it was placed with and goes
/// on netlisting a cell the project no longer holds.
#[test]
fn undoing_a_publish_unresolves_the_placements_it_leaves_behind() {
    let mut state = AppState::default();
    state.open_project_session();
    let library_name = state.model.workspace.content.active_view.library.clone();
    let mut candidate = state.model.library_manager.clone();
    let mut cell = Cell::new("published_symbol");
    cell.add_view(View::new("symbol", ViewType::Symbol));
    candidate
        .get_library_mut(&library_name)
        .expect("writable project library")
        .add_cell(cell);
    publish_symbol_definition_candidate(
        &mut state.model,
        candidate,
        &library_name,
        "published_symbol",
        "publish symbol definition",
    )
    .expect("publish");

    let elsewhere = CellViewRef::new(&library_name, "elsewhere", "schematic");
    let mut buffer = SchematicState::default();
    let mut binding = LibraryCellInstance::new(&library_name, "published_symbol", "symbol");
    binding.module_name = Some("published_symbol".to_owned());
    binding.source_path = Some(std::path::PathBuf::from("published_symbol.va"));
    binding.netlist_template = Some("X{name} {nodes} {model}".to_owned());
    binding.parameter_order = vec!["w".to_owned()];
    let placed = buffer.add_library_cell_component(Point::origin(), binding);
    state
        .model
        .workspace
        .insert_schematic_editor(elsewhere.key(), buffer);
    assert_ne!(
        state.model.workspace.content.active_schematic_reference(),
        elsewhere
    );

    assert!(state.undo_project_design().expect("undo").is_some());

    let stranded = placed_binding(&state, &elsewhere, placed);
    assert_eq!(stranded.module_name, None);
    assert_eq!(stranded.source_path, None);
    assert_eq!(stranded.netlist_template, None);
    assert!(stranded.parameter_order.is_empty());
    // Undoing a publish is not a licence to edit a drawing the step never
    // named: the placement stays, and stays pointed at the master it wants.
    assert_eq!(stranded.library, library_name);
    assert_eq!(stranded.cell, "published_symbol");

    assert!(state.redo_project_design().expect("redo").is_some());

    let resolved = placed_binding(&state, &elsewhere, placed);
    assert_eq!(resolved.module_name.as_deref(), Some("published_symbol"));
    assert_eq!(
        resolved.source_path,
        Some(std::path::PathBuf::from("published_symbol.va"))
    );
    assert_eq!(
        resolved.netlist_template.as_deref(),
        Some("X{name} {nodes} {model}")
    );
    assert_eq!(resolved.parameter_order, vec!["w".to_owned()]);
}

fn owned_model_definition(vth0: f64) -> ProjectModelDefinition {
    ProjectModelDefinition {
        name: "history_nch".to_owned(),
        spice_type: "NMOS".to_owned(),
        description: "History integration model".to_owned(),
        numeric_parameters: std::collections::BTreeMap::from([
            ("level".to_owned(), 1.0),
            ("vth0".to_owned(), vth0),
        ]),
        string_parameters: std::collections::BTreeMap::new(),
        source_text: None,
    }
}

/// Save the model `history_nch` with `vth0` in a file of the project's own.
fn save_history_model(state: &mut AppState, vth0: f64) {
    let held = state
        .model
        .model_library_manager
        .get_library("history-models")
        .cloned();
    if let Some(mut library) = held {
        library
            .models
            .get_mut("history_nch")
            .expect("the file holds the model")
            .parameters
            .insert("vth0".to_owned(), vth0);
        publish_model_library(&mut state.model, library, "save history_nch")
            .expect("the model is saved");
        return;
    }
    let mut candidate = state.model.model_library_manager.clone();
    let commit = candidate
        .create_project_model("history-models", &owned_model_definition(vth0))
        .expect("the model validates");
    state
        .model
        .publish_project_model_candidate(candidate, commit, "save history_nch")
        .expect("the model is saved");
}

/// The threshold the project's `history_nch` holds, or `None` without one.
fn history_model_threshold(state: &AppState) -> Option<f64> {
    state
        .model
        .model_library_manager
        .get_library("history-models")?
        .models
        .get("history_nch")?
        .parameters
        .get("vth0")
        .copied()
}

/// Two saves of one model undo one after the other, newest first, and redo
/// in the order they were made.
#[test]
fn two_model_saves_in_a_row_both_undo_and_redo() {
    let mut state = AppState::default();
    state.open_project_session();
    save_history_model(&mut state, 0.48);
    save_history_model(&mut state, 0.61);
    assert_eq!(history_model_threshold(&state), Some(0.61));

    assert!(state.undo_project_design().expect("undo").is_some());
    assert_eq!(history_model_threshold(&state), Some(0.48));
    assert!(state.undo_project_design().expect("undo").is_some());
    assert_eq!(history_model_threshold(&state), None);

    assert!(state.redo_project_design().expect("redo").is_some());
    assert_eq!(history_model_threshold(&state), Some(0.48));
    assert!(state.redo_project_design().expect("redo").is_some());
    assert_eq!(history_model_threshold(&state), Some(0.61));
}

/// A model whose library was changed since it was saved keeps that change:
/// the save refuses to undo.
#[test]
fn a_model_save_refuses_to_undo_once_its_library_changed() {
    let mut state = AppState::default();
    state.open_project_session();
    save_history_model(&mut state, 0.48);
    let mut library = state
        .model
        .model_library_manager
        .get_library("history-models")
        .expect("the saved library")
        .clone();
    library.models.remove("history_nch");
    state.model.model_library_manager.add_library(library);

    assert!(!state.model.can_undo_project_design());
    assert_eq!(state.undo_project_design().expect("guarded"), None);
    assert_eq!(history_model_threshold(&state), None);
}

/// A sheet renamed and then a model saved: Undo pressed twice takes back
/// both, and Redo pressed twice puts both back.
#[test]
fn a_sheet_rename_and_the_model_save_after_it_both_undo() {
    let (mut state, _before, _after) = state_with_design_management_record();
    let key = state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    let sheet_name = |state: &AppState| {
        state
            .model
            .workspace
            .content
            .design_management
            .sheet_catalog(&key)
            .expect("the drawing's sheets")
            .sheets()[0]
            .name()
            .to_owned()
    };
    state
        .model
        .edit_sheet_catalog("rename sheet", |catalog| {
            let sheet = &catalog.sheets()[0];
            let (id, revision) = (sheet.id(), sheet.revision());
            catalog
                .rename_sheet(id, revision, "Bias".to_owned())
                .map_err(|error| error.to_string())
        })
        .expect("the sheet is renamed");
    save_history_model(&mut state, 0.48);

    assert!(state.undo_project_design().expect("undo").is_some());
    assert_eq!(history_model_threshold(&state), None);
    assert_eq!(sheet_name(&state), "Bias");
    assert!(state.undo_project_design().expect("undo").is_some());
    assert_eq!(sheet_name(&state), "Main");

    assert!(state.redo_project_design().expect("redo").is_some());
    assert_eq!(sheet_name(&state), "Bias");
    assert!(state.redo_project_design().expect("redo").is_some());
    assert_eq!(history_model_threshold(&state), Some(0.48));
}

/// A part placed on a drawing with sheets joins the sheet in view, which
/// moves the project's revision. The model save before it still undoes.
#[test]
fn a_model_save_undoes_after_a_part_was_placed_on_a_drawing_with_sheets() {
    use crate::workbench::RSpiceApp;
    use rspice_app_state::workbench::workspace::Workspace;
    use rspice_app_workbench::workbench::framework::command_registry::ids;

    let mut app = RSpiceApp::test_instance();
    let state = &mut app.state;
    state.open_project_session();
    state.workbench.activate(Workspace::Design);
    let key = state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .clear();
    state
        .model
        .workspace
        .content
        .design_management
        .bootstrap_for_cell_view(&key, "Main", [])
        .expect("the drawing's first sheet");
    save_history_model(state, 0.48);
    let revision = state.model.workspace.content.project.revision();
    assert!(state.model.schematic.with_undo("place R1", |schematic| {
        schematic.add_component(ComponentType::Resistor, Point::origin());
    }));
    state.sync_active_schematic_to_workspace();
    assert!(
        state.model.workspace.content.project.revision() > revision,
        "the part joined the sheet in view"
    );

    app.execute_command_key(ids::UNDO);
    assert!(app.state.model.schematic.document().components.is_empty());
    assert_eq!(history_model_threshold(&app.state), Some(0.48));
    app.execute_command_key(ids::UNDO);
    assert_eq!(history_model_threshold(&app.state), None);
}

#[test]
fn project_model_publication_is_atomic_dirty_and_globally_undoable() {
    let mut state = AppState::default();
    state.open_project_session();
    state.model.model_library_manager.filter_text = "nch".to_owned();
    let initial_revision = state.model.workspace.content.project.revision();
    let initial_epoch = state.model.design_execution_epoch;
    let mut candidate = state.model.model_library_manager.clone();
    let commit = candidate
        .create_project_model("history-models", &owned_model_definition(0.48))
        .expect("candidate model validates");

    let committed_revision = state
        .model
        .publish_project_model_candidate(candidate, commit, "create project model history_nch")
        .expect("candidate publishes");
    assert!(committed_revision > initial_revision);
    assert!(state.model.workspace.content.project_metadata_dirty);
    assert_eq!(
        state.model.design_execution_epoch,
        initial_epoch.wrapping_add(1)
    );
    assert_eq!(state.model.model_library_manager.filter_text, "nch");
    assert!(
        state
            .model
            .model_library_manager
            .get_library("history-models")
            .is_some()
    );
    assert!(state.model.can_undo_project_design());

    assert_eq!(
        state.undo_project_design().expect("undo"),
        Some("create project model history_nch".to_owned())
    );
    assert!(
        state
            .model
            .model_library_manager
            .get_library("history-models")
            .is_none()
    );
    assert_eq!(
        state.model.design_execution_epoch,
        initial_epoch.wrapping_add(2)
    );
    let undo_revision = state.model.workspace.content.project.revision();
    assert!(undo_revision > committed_revision);
    assert!(state.model.can_redo_project_design());

    assert_eq!(
        state.redo_project_design().expect("redo"),
        Some("create project model history_nch".to_owned())
    );
    assert!(
        state
            .model
            .model_library_manager
            .get_library("history-models")
            .is_some()
    );
    assert_eq!(
        state.model.design_execution_epoch,
        initial_epoch.wrapping_add(3)
    );
    assert!(state.model.workspace.content.project.revision() > undo_revision);
    assert_eq!(state.model.model_library_manager.filter_text, "nch");
}

#[test]
fn project_model_publication_rejects_closed_or_read_only_projects_without_mutation() {
    let mut state = AppState::default();
    state.close_project_session();
    let mut candidate = state.model.model_library_manager.clone();
    let commit = candidate
        .create_project_model("history-models", &owned_model_definition(0.48))
        .expect("candidate model validates");
    let revision = state.model.workspace.content.project.revision();
    let error = state
        .model
        .publish_project_model_candidate(candidate.clone(), commit.clone(), "create project model")
        .expect_err("closed project must reject publication");
    assert!(error.contains("Open a project"));
    assert_eq!(state.model.workspace.content.project.revision(), revision);
    assert!(
        state
            .model
            .model_library_manager
            .get_library("history-models")
            .is_none()
    );

    state.open_project_session();
    state.model.safe_mode.activate(
        LocalSafeModeOptions {
            open_project_read_only: true,
            ..LocalSafeModeOptions::default()
        },
        "retained session".to_owned(),
    );
    let error = state
        .model
        .publish_project_model_candidate(candidate, commit, "create project model")
        .expect_err("read-only project must reject publication");
    assert!(error.contains("read-only"));
    assert_eq!(state.model.workspace.content.project.revision(), revision);
    assert!(
        state
            .model
            .model_library_manager
            .get_library("history-models")
            .is_none()
    );
}

#[test]
fn symbol_definition_history_fails_closed_after_external_cell_edit() {
    let mut state = AppState::default();
    state.open_project_session();
    let library_name = state.model.workspace.content.active_view.library.clone();
    let mut candidate = state.model.library_manager.clone();
    let mut cell = Cell::new("imported_symbol");
    cell.add_view(View::new("symbol", ViewType::Symbol));
    candidate
        .get_library_mut(&library_name)
        .expect("writable project library")
        .add_cell(cell);
    publish_symbol_definition_candidate(
        &mut state.model,
        candidate,
        &library_name,
        "imported_symbol",
        "import symbol definition",
    )
    .expect("publish");

    state
        .model
        .library_manager
        .get_library_mut(&library_name)
        .and_then(|library| library.get_cell_mut("imported_symbol"))
        .expect("imported cell")
        .description = "external edit".to_owned();

    assert!(!state.model.can_undo_project_design());
    assert_eq!(state.undo_project_design().expect("guarded"), None);
    assert_eq!(
        state
            .model
            .library_manager
            .get_library(&library_name)
            .and_then(|library| library.get_cell("imported_symbol"))
            .expect("cell retained")
            .description,
        "external edit"
    );
}

/// Edit > Undo greys with why when the project edit it would take back was
/// made on a drawing that has changed since, rather than offering a step
/// that would refuse.
#[test]
fn undo_is_greyed_with_why_when_the_project_edits_drawing_changed() {
    use crate::workbench::RSpiceApp;
    use rspice_app_state::workbench::workspace::Workspace;
    use rspice_app_workbench::workbench::framework::command_registry::{CommandAvailability, ids};

    let mut app = RSpiceApp::test_instance();
    let (state, _, _) = hierarchy_record_in(std::mem::take(&mut app.state));
    app.state = state;
    app.state.workbench.activate(Workspace::Design);
    app.state.model.schematic.document_mut_for_test().components[0].value = "changed".to_owned();

    assert_eq!(
        app.command_availability(ids::UNDO),
        CommandAvailability::Disabled(
            "Undo is unavailable because something the last project-wide edit changed has been \
             changed since."
        )
    );
}
