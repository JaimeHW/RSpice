//! Where parts come from: every part, the ones the design uses, then each
//! model file and the RSpice library, first to last as a run looks a name
//! up.

use egui::Ui;

use crate::ui::widgets::{ListRow, Problem};
use crate::workbench::app_state::Model;
use crate::workbench::design_system::{WorkbenchIcon, section_header};
use rspice_app_state::workbench::app_state::model::ModelFileMark;

use super::ModelsWorkspace;
use super::catalog::{Catalog, SourceKey};

pub(super) fn show(ui: &mut Ui, workspace: &mut ModelsWorkspace, catalog: &Catalog, model: &Model) {
    let mut asked = None;
    section_header(ui, "Parts", None);
    let every = catalog.parts.len().to_string();
    // The parts the design uses, and the names it gives that nothing
    // defines.
    let used = catalog
        .in_scope(SourceKey::UsedInDesign)
        .count()
        .to_string();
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
            asked = Some(key);
        }
    }
    section_header(ui, "Looked up first to last", None);
    for source in &catalog.sources {
        let count = source.parts.to_string();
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
        let row = ListRow::new(&source.name)
            .glyph(glyph)
            .meta(&count)
            .problem(problem)
            .open(workspace.scope == source.key && !workspace.editor_shown)
            .show(ui);
        if row.response.clicked() {
            asked = Some(source.key.clone());
        }
    }
    if let Some(key) = asked {
        if workspace.scope != key {
            workspace.selected = None;
            workspace.table = Default::default();
        }
        workspace.scope = key;
        workspace.show_parts();
    }
}
