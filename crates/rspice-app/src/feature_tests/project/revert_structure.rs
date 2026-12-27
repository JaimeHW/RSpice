//! Revert to saved on the Project page after cells were renamed, moved,
//! deleted or made: the saved project's cells come back, each with the
//! drawings, sheets and sources it holds, and edits made in a renamed cell
//! are kept.

use crate::workbench::RSpiceApp;
use crate::workbench::app_state::AppState;
use crate::workbench::app_state::services_access::revert_document;
use rspice_app_project::workbench::project::workspace_state::DeletionInstanceResolution;
use rspice_app_services::workbench::lifecycle::project_lifecycle::{
    ProjectDocumentId, dirty_documents_fresh, snapshot,
};
use rspice_app_state::state::{
    Cell, CellViewRef, ComponentType, Point, ProjectSourceOwner, View, ViewType,
};

use super::library_undo::{app_with_parts, delete};

const SCHEMATIC: &str = "schematic";

/// [`app_with_parts`] with sheets on the drawing of `parts/amp`, whose
/// placement on the top carries the netlist identity it was placed with, as
/// just saved.
fn saved_app() -> RSpiceApp {
    let mut app = app_with_parts();
    let state = &mut app.state;
    let amp = view("amp", SCHEMATIC);
    let objects = drawing_ids(state, &amp);
    state
        .model
        .workspace
        .content
        .design_management
        .bootstrap_for_cell_view(&amp.key(), "Main", objects)
        .expect("the drawing takes a sheet");
    for component in &mut state.model.schematic.document_mut_for_test().components {
        if let Some(binding) = &mut component.library_cell {
            binding.module_name = Some("amp".to_owned());
        }
    }
    state.sync_active_schematic_to_workspace();
    state.model.unsaved_library_operations.clear();
    let baseline = snapshot(state).expect("the project is captured");
    state
        .platform
        .project_lifecycle
        .accept_project(baseline, None);
    assert_eq!(dirty_documents_fresh(state), Vec::new());
    app
}

fn view(cell: &str, view: &str) -> CellViewRef {
    CellViewRef::new("parts", cell, view)
}

fn drawing_ids(state: &AppState, reference: &CellViewRef) -> Vec<u64> {
    state.model.workspace.content.schematic_buffers[&reference.key()]
        .document()
        .components
        .iter()
        .map(|component| component.id)
        .collect()
}

fn holds(state: &AppState, library: &str, cell: &str) -> bool {
    state
        .model
        .library_manager
        .get_library(library)
        .is_some_and(|library| library.get_cell(cell).is_some())
}

/// Add a capacitor to the drawing of `parts/<cell>`, which is not in front.
fn draw_in(state: &mut AppState, cell: &str) {
    state
        .model
        .workspace
        .schematic_editor_mut(&view(cell, SCHEMATIC).key())
        .expect("the drawing is in the project")
        .editor
        .add_component(ComponentType::Capacitor, Point::new(80, 0));
}

fn revert_project(state: &mut AppState) {
    revert_document(state, ProjectDocumentId::ProjectConfiguration).expect("the project reverts");
}

/// A cell renamed since the save gets its saved name back with everything it
/// holds, everything that names it follows, and what was drawn in it since
/// stays, unsaved.
#[test]
fn reverting_the_project_gives_a_renamed_cell_its_saved_name_and_keeps_its_drawing() {
    let mut app = saved_app();
    let state = &mut app.state;
    let drawn = drawing_ids(state, &view("amp", SCHEMATIC)).len();
    state
        .rename_cell("parts", "amp", "gain")
        .expect("the cell is renamed");
    draw_in(state, "gain");

    revert_project(state);

    assert!(!holds(state, "parts", "gain"));
    assert_eq!(
        drawing_ids(state, &view("amp", SCHEMATIC)).len(),
        drawn + 1,
        "the part drawn since the save is kept"
    );
    assert_eq!(
        dirty_documents_fresh(state),
        [ProjectDocumentId::CellView(view("amp", SCHEMATIC))],
        "the edited drawing is all that is unsaved"
    );
    assert!(!state.model.can_undo_project_design());
}

/// A cell moved to another library and a library renamed since the save go
/// back as well, whatever was done after them.
#[test]
fn reverting_the_project_takes_moved_cells_and_renamed_libraries_back() {
    let mut app = saved_app();
    let state = &mut app.state;
    state
        .move_cell("parts", "leaf", "scratch", "sprout")
        .expect("the cell is moved");
    state
        .rename_library("parts", "blocks")
        .expect("the library is renamed");
    state
        .rename_cell("blocks", "amp", "leaf")
        .expect("the cell takes the name the moved one left");

    revert_project(state);

    assert_eq!(dirty_documents_fresh(state), Vec::new());
    assert!(!holds(state, "scratch", "sprout"));
    assert!(state.model.library_manager.get_library("blocks").is_none());
}

/// A deleted cell comes back with its views, drawing, sheets and source, and
/// the placements of it that stayed on the top read it again.
#[test]
fn reverting_the_project_brings_a_deleted_cell_back_with_all_it_holds() {
    let mut app = saved_app();
    // A cell a configuration starts at is not deleted before that goes.
    app.state
        .model
        .workspace
        .content
        .replace_configuration_sets(Default::default())
        .expect("the configurations are deleted");
    app.state.project.pending_delete_cell = Some(("parts".to_owned(), "amp".to_owned()));
    app.state.project.library_deletion_review.resolution =
        Some(DeletionInstanceResolution::KeepUnresolved);
    delete(&mut app);
    let state = &mut app.state;
    assert!(!holds(state, "parts", "amp"));

    revert_project(state);

    assert_eq!(dirty_documents_fresh(state), Vec::new());
    let content = &state.model.workspace.content;
    assert!(
        content
            .design_management
            .sheet_catalog(&view("amp", SCHEMATIC).key())
            .is_some()
    );
    assert!(
        content
            .project_sources
            .bundle_for_owner(&ProjectSourceOwner::cell_view(view("amp", "model")))
            .is_some()
    );
}

/// A new cell that took a renamed cell's old name is not the saved cell: it
/// goes with its drawing, and the renamed cell gets the name back.
#[test]
fn a_new_cell_under_a_renamed_cells_old_name_makes_way_for_it() {
    let mut app = saved_app();
    let state = &mut app.state;
    state
        .rename_cell("parts", "amp", "gain")
        .expect("the cell is renamed");
    let mut cell = Cell::new("amp");
    cell.add_view(View::new(SCHEMATIC, ViewType::Schematic));
    state
        .model
        .library_manager
        .get_library_mut("parts")
        .expect("the library")
        .add_cell(cell);
    state
        .model
        .workspace
        .insert_schematic_editor(view("amp", SCHEMATIC).key(), Default::default());

    revert_project(state);

    assert_eq!(dirty_documents_fresh(state), Vec::new());
    assert!(!holds(state, "parts", "gain"));
}
