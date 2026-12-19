//! The document bar's Design tabs: one per open cell view, each named by its
//! cell, and by the kind of view it is when that is not a schematic.

use crate::state::{CellViewRef, OpenCellView, ViewType};
use crate::workbench::app::actions::workspace::NavigationParts;
use crate::workbench::app_state::Model;
use crate::workbench::state::WorkspaceDocumentId;

use crate::workbench::state::workbench_session::{DocumentStanding, WorkspaceDocument};

/// One tab per cell view open in Design, named by its cell alone, "amp":
/// a schematic is the view a cell is opened in, so its tab spends no room
/// on saying so. Any other view names its kind, "amp · symbol", and so
/// does a schematic whose tab would read as another's. A cell whose name
/// is open from two libraries names its library too, on every view of it,
/// "user/filter" beside "vendor/filter · symbol", as the window's title
/// does. The tab's tooltip names the library, cell and view whole. A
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
    let kind = |document: &OpenCellView| {
        document
            .view_type
            .caption_for(&document.reference.view)
            .to_owned()
    };
    let mut documents = open
        .iter()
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
                kind: (document.view_type != ViewType::Schematic).then(|| kind(document)),
                dirty: document.dirty,
                standing: DocumentStanding::Current,
            }
        })
        .collect::<Vec<_>>();
    let labels = documents
        .iter()
        .map(WorkspaceDocument::label)
        .collect::<Vec<_>>();
    for (index, (document, view)) in documents.iter_mut().zip(&open).enumerate() {
        let alike = labels
            .iter()
            .enumerate()
            .any(|(other, label)| other != index && *label == labels[index]);
        if alike && document.kind.is_none() {
            document.kind = Some(kind(view));
        }
    }
    documents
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
