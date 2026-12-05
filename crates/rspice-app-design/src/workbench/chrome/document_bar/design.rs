//! The document bar's Design tabs: one per open cell view, each named by its
//! cell and the kind of view it is.

use crate::state::{CellViewRef, ViewType};
use crate::workbench::app::actions::workspace::NavigationParts;
use crate::workbench::app_state::Model;
use crate::workbench::state::WorkspaceDocumentId;

use crate::workbench::state::workbench_session::WorkspaceDocument;

/// One tab per cell view open in Design, named by its cell and view. A cell
/// whose name is open from two libraries names its library too, on every
/// view of it, so no two tabs read alike however far a narrow strip cuts
/// them, and each says where it comes from as the window's title does. A
/// project whose simulation is its deck and that has no schematic has no
/// schematic tab: the empty top cell it keeps is not a document anyone drew.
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
    open.iter()
        .map(|document| {
            let reference = &document.reference;
            let kind = document.view_type.caption_for(&reference.view);
            let elsewhere = open.iter().any(|other| {
                other.reference.cell == reference.cell
                    && other.reference.library != reference.library
            });
            WorkspaceDocument {
                id: WorkspaceDocumentId::CellView(reference.clone()),
                label: if elsewhere {
                    format!("{}/{} · {kind}", reference.library, reference.cell)
                } else {
                    format!("{} · {kind}", reference.cell)
                },
                dirty: document.dirty,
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
