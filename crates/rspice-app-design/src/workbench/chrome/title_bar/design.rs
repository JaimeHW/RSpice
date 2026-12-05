//! The title bar's Design cell and the window's title: the open cell and its
//! view.

use crate::workbench::app_state::Model;

/// Design's title cell: the open cell and its view, "amp · schematic", with
/// its library where another open library has a cell of that name, as the
/// window's title has. The title names the view even where the cell's tab
/// leaves a schematic's unsaid.
pub fn design_title_cell(model: &Model) -> String {
    let content = &model.workspace.content;
    let view = &content.active_view.view;
    let kind = content
        .active_view_type()
        .map_or(view.as_str(), |view_type| view_type.caption_for(view));
    format!("{} \u{b7} {kind}", window_title_cell(model))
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
