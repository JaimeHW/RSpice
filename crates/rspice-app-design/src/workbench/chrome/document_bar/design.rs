//! One Design tab per open cell view.

use crate::state::{CellViewRef, OpenCellView, ViewType};
use crate::workbench::app::actions::workspace::NavigationParts;
use crate::workbench::app_state::Model;
use crate::workbench::state::WorkspaceDocumentId;

use crate::workbench::state::workbench_session::{DocumentStanding, WorkspaceDocument};

/// Include the view kind on every tab, and the library when cell names collide.
/// A netlist-only project keeps an empty top cell that is not a drawing.
pub fn design_documents(model: &Model) -> Vec<WorkspaceDocument> {
    let no_schematic = model.is_netlist_first_without_schematic();
    let open = model
        .workspace
        .content
        .open_views
        .iter()
        .filter(|document| {
            !(no_schematic
                && matches!(
                    document.view_type,
                    ViewType::Schematic | ViewType::Testbench
                ))
        })
        .collect::<Vec<_>>();
    let kind = |document: &OpenCellView| {
        match (document.view_type, document.reference.view.as_str()) {
            (ViewType::Schematic, "schematic") => "Schematic",
            (kind, name) => kind.caption_for(name),
        }
        .to_owned()
    };
    open.iter()
        .map(|document| {
            let reference = &document.reference;
            let elsewhere = open.iter().any(|other| {
                other.reference.cell == reference.cell
                    && other.reference.library != reference.library
            });
            WorkspaceDocument {
                id: WorkspaceDocumentId::CellView(reference.clone()),
                library: elsewhere.then(|| reference.library.clone()),
                name: reference.cell.clone(),
                kind: Some(kind(document)),
                dirty: document.dirty,
                standing: DocumentStanding::Current,
            }
        })
        .collect()
}

/// Show a cell view that is open in Design.
pub fn activate_cell_view(navigation: &mut NavigationParts<'_>, reference: &CellViewRef) -> bool {
    if navigation
        .model
        .workspace
        .content
        .open_views
        .iter()
        .any(|open| open.reference == *reference)
    {
        navigation.open_workspace_view(reference.clone());
        navigation.model.workspace.content.active_view == *reference
    } else {
        false
    }
}
