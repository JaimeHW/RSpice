//! What a row that stands for a library cell offers for the cell itself: its
//! views to open, and its rename, copy, move and delete. A placed block's
//! menu offers it for the cell the block places, and the shelf's row of a
//! cell for that cell.

use egui::Ui;

use crate::state::{CellViewRef, Library, ViewType};
use crate::ui::widgets::MenuRowReason as _;
use crate::workbench::app_state::Model;
use crate::workbench::framework::requests::{
    CellHousekeeping, CellHousekeepingAction, OpenInDesign,
};
use crate::workbench::state::WorkbenchSession;

/// The items of one cell a library of the project holds.
pub(super) struct CellMenu {
    library: String,
    cell: String,
    read_only: bool,
    /// The views that open in Design, each with the item that opens it.
    views: Vec<(String, CellViewRef)>,
}

impl CellMenu {
    /// The items of `cell` of `library`. A cell that did not resolve and a
    /// built-in device stand in no library, so there is nothing to offer for
    /// them.
    pub(super) fn of(model: &Model, library: &str, cell: &str) -> Option<Self> {
        let held = model.library_manager.get_library(library)?;
        held.get_cell(cell)?;
        Some(Self {
            library: held.name.clone(),
            cell: cell.to_owned(),
            read_only: held.read_only,
            views: openable_views(held, cell),
        })
    }

    /// Draw the items.
    ///
    /// The views open in Design. Rename, copy, move and delete go through the
    /// project's reviewed transactions, which remap or count every placement.
    /// A read-only library's cell keeps its name and its place, saying why in
    /// the sentence each dialog would refuse with.
    pub(super) fn show(self, ui: &mut Ui, wb: &mut WorkbenchSession) {
        let Self {
            library,
            cell,
            read_only,
            views,
        } = self;
        if !views.is_empty() {
            for (label, reference) in views {
                if ui.button(label).clicked() {
                    wb.outbox.push(OpenInDesign(reference));
                    ui.close();
                }
            }
            ui.separator();
        }
        let read_only = |verb: &str| {
            read_only
                .then(|| format!("Library '{library}' is read-only; its cells cannot be {verb}."))
        };
        for (label, action, refusal) in [
            (
                "Rename cell\u{2026}",
                CellHousekeepingAction::Rename,
                read_only("renamed"),
            ),
            ("Copy cell\u{2026}", CellHousekeepingAction::Copy, None),
            (
                "Move cell\u{2026}",
                CellHousekeepingAction::Move,
                read_only("moved"),
            ),
            (
                "Delete cell\u{2026}",
                CellHousekeepingAction::Delete,
                read_only("deleted"),
            ),
        ] {
            let response = ui.add_enabled(refusal.is_none(), egui::Button::new(label));
            let response = match refusal {
                Some(reason) => response.menu_row_reason(reason),
                None => response,
            };
            if response.clicked() {
                wb.outbox.push(CellHousekeeping {
                    library: library.clone(),
                    cell: cell.clone(),
                    action,
                });
                ui.close();
            }
        }
    }
}

/// The views of `cell` that open in Design: its drawings, then its symbols,
/// then its source. A view under its type's own name reads as the type, and
/// one with a name of its own by it.
fn openable_views(held: &Library, cell: &str) -> Vec<(String, CellViewRef)> {
    let mut views = held
        .get_cell(cell)
        .into_iter()
        .flat_map(|cell| cell.views.values())
        .filter_map(|view| {
            let order = match view.view_type {
                ViewType::Schematic => 0,
                ViewType::Testbench => 1,
                ViewType::Symbol => 2,
                ViewType::Spice => 3,
                view_type if view_type.is_hdl_source() => 4,
                _ => return None,
            };
            let named_by_type = view
                .name
                .eq_ignore_ascii_case(view.view_type.display_name());
            let label = if named_by_type {
                view.view_type.open_label().to_owned()
            } else {
                format!("Open {}", view.name)
            };
            let reference = CellViewRef::new(&held.name, cell, &view.name);
            Some((order, !named_by_type, label, reference))
        })
        .collect::<Vec<_>>();
    views.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
    views
        .into_iter()
        .map(|(_, _, label, reference)| (label, reference))
        .collect()
}
