//! Where parts come from: every part, the ones the design uses, then each
//! model file and the RSpice library, first to last as a run looks a name
//! up, and apart from that order the library folders.

use egui::Ui;

use crate::ui::widgets::{ListRow, Problem};
use crate::workbench::app_state::Model;
use crate::workbench::design_system::{WorkbenchIcon, section_header};
use rspice_app_state::workbench::app_state::model::ModelFileMark;

use super::ModelsWorkspace;
use super::catalog::{Catalog, FolderState, SourceKey};

/// Draw the sources, and return the row of the model file shown, which its
/// menu opens under.
pub(super) fn show(
    ui: &mut Ui,
    workspace: &mut ModelsWorkspace,
    catalog: &Catalog,
    model: &Model,
) -> Option<egui::Response> {
    // The source chosen, and whether by a press, which shows it.
    let mut asked = None;
    let mut file_row = None;
    section_header(ui, "Parts", None);
    let every = catalog.every_part().to_string();
    // The parts the design uses, and the names it gives that nothing
    // defines.
    let used = catalog.parts_in_design().to_string();
    for (key, label, count, glyph) in [
        (SourceKey::All, "All parts", &every, WorkbenchIcon::Models),
        (
            SourceKey::UsedInDesign,
            "Used in this design",
            &used,
            WorkbenchIcon::Design,
        ),
    ] {
        let row = ListRow::new(label)
            .glyph(glyph)
            .meta(count)
            .open(workspace.scope == key && !workspace.editor_shown)
            .show(ui);
        if row.response.clicked() {
            asked = Some((key, false));
        }
    }
    section_header(ui, "Looked up first to last", None);
    let parameters = super::parameters_of(workspace, model);
    for source in &catalog.sources {
        // A file a run reads only for its parameters, as a foundry's
        // switches file is, says how many it sets rather than no parts.
        let set = match &source.key {
            SourceKey::File(library) => parameters.get(library).map_or(0, Vec::len),
            _ => 0,
        };
        let count = if source.parts == 0 && set > 0 {
            super::detail::counted(set, "parameter")
        } else {
            source.parts.to_string()
        };
        // A file is marked as its status says, in every place that lists it.
        let status = match &source.key {
            SourceKey::File(library) => model.model_file_status(library),
            _ => None,
        };
        let problem = status.as_ref().and_then(|status| match status.mark() {
            ModelFileMark::None => None,
            ModelFileMark::Caution => Some(Problem::Warning),
            ModelFileMark::Error => Some(Problem::Failure),
        });
        let glyph = if source.key == SourceKey::RSpiceLibrary {
            WorkbenchIcon::Brand
        } else {
            WorkbenchIcon::File
        };
        let draft = catalog.draft_in(&source.key).is_some();
        let row = ListRow::new(&source.name)
            .glyph(glyph)
            .meta(&count)
            .problem(problem)
            .unsaved(draft)
            .open(workspace.scope == source.key && !workspace.editor_shown)
            .show(ui);
        // A right-click chooses the file its menu acts on, which a model not
        // saved yet does not have.
        let file = matches!(source.key, SourceKey::File(_)) && !draft;
        let menu = file && super::menu::asks_for_file_menu(&row.response);
        if row.response.clicked() || menu {
            asked = Some((source.key.clone(), !menu));
        }
        if menu || (file && workspace.scope == source.key && file_row.is_none()) {
            file_row = Some(row.response);
        }
    }
    if !catalog.folder_sources().is_empty() {
        section_header(ui, "Library folders", None);
    }
    for source in catalog.folder_sources() {
        let state = super::folders::folder_of(catalog, source).map(|folder| &folder.state);
        // A folder that cannot be read has no count to give.
        let unread = matches!(state, Some(FolderState::Unreadable(_)));
        let count = source.parts.to_string();
        let row = ListRow::new(&source.name)
            .glyph(WorkbenchIcon::Folder)
            .meta(if unread { "" } else { &count })
            .problem(unread.then_some(Problem::Failure))
            .open(workspace.scope == source.key && !workspace.editor_shown)
            .show(ui);
        if row.response.clicked() {
            asked = Some((source.key.clone(), true));
        }
    }
    if let Some((key, shown)) = asked {
        if workspace.scope != key {
            workspace.selected = None;
            workspace.table = Default::default();
        } else if shown {
            // A source has a page of its own, which stands where the part in
            // hand does.
            workspace.selected = None;
        }
        workspace.scope = key;
        workspace.show_parts();
    }
    file_row
}
