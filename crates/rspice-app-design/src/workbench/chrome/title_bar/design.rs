//! The title bar's Design cell and the window's title: the open cell and its
//! view, named as its tab names them.

use crate::workbench::app_state::Model;
use crate::workbench::chrome::document_bar::design::design_documents;
use crate::workbench::state::WorkspaceDocumentId;

/// Design's title cell: the open cell and its view, as its tab reads, so a
/// cell whose name another open library shares names its library here too.
pub fn design_title_cell(model: &Model) -> String {
    let content = &model.workspace.content;
    let active = WorkspaceDocumentId::CellView(content.active_view.clone());
    design_documents(model)
        .into_iter()
        .find(|document| document.id == active)
        .map_or_else(
            || {
                format!(
                    "{} · {}",
                    content.active_view.cell,
                    content
                        .active_view_type()
                        .map_or(content.active_view.view.as_str(), |view_type| {
                            view_type.caption_for(&content.active_view.view)
                        })
                )
            },
            |document| document.label(),
        )
}

/// The open cell as the window's title names it: with its library where an
/// open view of another library has a cell of the same name.
pub fn window_title_cell(model: &Model) -> String {
    let content = &model.workspace.content;
    let active = &content.active_view;
    if content
        .open_views
        .iter()
        .any(|open| open.reference.cell == active.cell && open.reference.library != active.library)
    {
        format!("{}/{}", active.library, active.cell)
    } else {
        active.cell.clone()
    }
}
