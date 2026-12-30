//! The host's project, as it is now, in the place of its earlier state.

use std::collections::HashSet;

use rspice_app_services::io::restore_execution_context;

use super::sheets;
use crate::io::ProjectSnapshot;
use crate::state::write_policy::OpenedReadOnly;
use crate::state::{ProjectWorkspace, SchematicSnapshot};
use crate::workbench::app_state::Model;

/// Put `project` into `model`, which has an earlier state of it open.
///
/// The guest stays where they are: the tabs, the page of each sheet, the
/// results and their windows are theirs. The sheets `keep` stay as they are
/// here, with their undo. After an error `model` is of no use.
pub fn put_changed(
    model: &mut Model,
    mut project: ProjectSnapshot,
    access: OpenedReadOnly,
    keep: &HashSet<String>,
) -> Result<(), String> {
    let mut context =
        (project.file.execution_context.take()).ok_or("The project has no simulation setup.")?;
    // What there is to say about these was said when the project opened.
    let _ = context.read_path_variables(model.preferences.path_variables());
    let (plan, models, _) = restore_execution_context(context)?;
    let library_files = model.read_referenced_libraries(&mut project.file);
    let _ = model.sync_active_schematic_to_workspace();

    let libraries = &project.file.libraries;
    let there = |library: &str, cell: &str, view: &str| {
        (libraries.get_library(library))
            .and_then(|library| library.get_cell(cell))
            .is_some_and(|cell| cell.get_view(view).is_some())
    };
    let mine = &model.workspace.content;
    let theirs = &mut project.file.workspace;
    let stay: Vec<_> = (mine.open_views.iter())
        .filter(|open| {
            let view = &open.reference;
            there(&view.library, &view.cell, &view.view)
        })
        .cloned()
        .collect();
    if stay.iter().any(|open| open.reference == mine.active_view) {
        theirs.active_view = mine.active_view.clone();
        theirs.hierarchy_stack = mine.hierarchy_stack.clone();
        theirs.hierarchy_instances = mine.hierarchy_instances.clone();
        theirs.open_views = stay;
    }
    for (key, pages) in mine.design_management.sheet_catalogs() {
        if let Some(page) = pages.active().map(|page| page.id())
            && let Some(pages) = theirs.design_management.sheet_catalog_mut(key)
            && pages.sheets().iter().any(|there| there.id() == page)
        {
            pages.set_active(page).map_err(|error| error.to_string())?;
        }
    }
    theirs.visualization_documents = mine.visualization_documents.clone();
    theirs.visualization_documents_dirty = mine.visualization_documents_dirty;
    theirs.visualization_documents_modified = mine.visualization_documents_modified.clone();
    theirs.visualization_documents_changed_at = mine.visualization_documents_changed_at.clone();

    let kept_pages: Vec<_> = keep
        .iter()
        .map(|view| (view.clone(), sheets::pages(model, view)))
        .collect();
    let symbols = model.workspace.session.symbol_sessions.clone();
    let mut workspace =
        ProjectWorkspace::from_parts(project.file.workspace, project.workspace_session);
    workspace.session.symbol_sessions = symbols;
    let views: Vec<String> = workspace
        .content
        .schematic_buffers
        .keys()
        .cloned()
        .collect();
    for view in views {
        let Some(mut drawing) = model.workspace.clone_schematic_editor(&view) else {
            continue;
        };
        if !keep.contains(&view)
            && let Some(theirs) = workspace.content.schematic_buffers.get(&view)
        {
            let theirs = SchematicSnapshot::capture(theirs.document());
            sheets::replace(&mut drawing, &theirs, None);
        }
        workspace.insert_schematic_editor(view, drawing);
    }

    (model.library_manager).replace_catalog_from_snapshot(&project.file.libraries)?;
    model.workspace = workspace;
    model.library_files = library_files;
    model.sim_setup = plan;
    model.model_library_manager = models;
    for (view, pages) in kept_pages {
        if let Some(drawing) = model
            .workspace
            .content
            .schematic_buffers
            .get(&view)
            .cloned()
        {
            sheets::put_pages(model, &view, &drawing, &pages)?;
        }
    }
    model.set_opened_read_only(Some(access));
    (model.workspace.content.project)
        .validate()
        .map_err(|error| error.to_string())
}
