//! The library folders: the folder the navigator chose, with the files it
//! holds, and a part of one put in hand, whose file is copied into the
//! project before anything there can use it.

use egui::Ui;

use rspice_app_state::diagnostics::{LogSeverity, LogSource};

use crate::ui::widgets::Problem;
use crate::ui::widgets::table::{Cell, Column, DataTable, TableState};
use crate::workbench::design_system::{Fact, fact_rows};
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::ArmPartPlacement;
use crate::workbench::models::ModelsFeature;

use super::catalog::{
    Catalog, FolderFile, FolderFileRead, FolderState, LibraryFolder, ListedElsewhere, PartRow,
    SourceRow,
};
use super::detail;

/// The library folder at `source`'s path, as it was last read.
pub(super) fn folder_of<'a>(catalog: &'a Catalog, source: &SourceRow) -> Option<&'a LibraryFolder> {
    let folders = catalog.library_folders().folders();
    folders
        .iter()
        .find(|folder| Some(&folder.path) == source.path.as_ref())
}

/// A library folder: where it is, what listing it here means, and each of
/// its files with how many parts it holds or why there are none.
pub(super) fn folder_detail(ui: &mut Ui, catalog: &Catalog, source: &SourceRow) {
    let Some(folder) = folder_of(catalog, source) else {
        return;
    };
    let files = catalog
        .library_folders()
        .files_of(folder)
        .collect::<Vec<_>>();
    let line = match &folder.state {
        FolderState::Unreadable(_) => "Library folder".to_owned(),
        _ => format!(
            "Library folder \u{b7} {} \u{b7} {}",
            counted(files.len(), "file"),
            counted(source.parts, "part")
        ),
    };
    detail::head(ui, &source.name, false, &line, |_| {});
    let path = folder.path.display().to_string();
    let mut facts = vec![Fact::path("Path", &path)];
    let said;
    match &folder.state {
        FolderState::Read => {}
        FolderState::Reading => facts.push(Fact::new("Status", "Its files are being read.")),
        FolderState::Unreadable(reason) => {
            said = format!(
                "{reason} The library folders are chosen on the Libraries page of Preferences."
            );
            facts[0] = Fact::path("Path", &path).problem(Problem::Failure);
            facts.push(Fact::new("Status", &said).problem(Problem::Failure));
        }
    }
    facts.push(Fact::new(
        "In a project",
        "Every project lists the parts of this folder, and no run reads them from here. Placing a \
         part, or choosing it for a component, copies its file into the project.",
    ));
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        fact_rows(ui, &facts);
    });
    ui.add_space(10.0);
    if files.is_empty() {
        return;
    }
    let columns = [
        Column::name("File", 140.0),
        Column::number("Parts", 52.0),
        Column::reading("Note", 180.0),
    ];
    let ground = crate::ui::tokens::Tokens::get(ui.ctx()).color.bg_app;
    ui.painter()
        .rect_filled(ui.available_rect_before_wrap(), 0.0, ground);
    DataTable::new("workbench.models.folder.files", &columns, files.len())
        .state(&mut TableState::default())
        .standard_rows()
        .max_height(ui.available_height())
        .show(ui, |row| {
            let Some((at, file)) = files.get(row) else {
                return Vec::new();
            };
            let mut name = Cell::code(&file.name);
            let note = match note(file, catalog.listed_elsewhere(*at)) {
                None => Cell::empty(),
                Some((note, sound)) => {
                    if !sound {
                        name = name.marked(Problem::Warning);
                    }
                    Cell::text(&note).secondary().hint(note)
                }
            };
            let parts = match (file.parts().len(), catalog.listed_elsewhere(*at)) {
                (0, _) | (_, Some(_)) => Cell::absent(),
                (parts, None) => Cell::number(parts.to_string()),
            };
            vec![name, parts, note]
        });
}

/// What there is to say of a folder's file beside how many parts it lists,
/// and whether the file is sound.
fn note(file: &FolderFile, elsewhere: Option<&ListedElsewhere>) -> Option<(String, bool)> {
    match (&file.read, elsewhere) {
        (Err(reason), _) => Some((format!("Not read: {reason}"), false)),
        (Ok(_), Some(ListedElsewhere::Project(library))) => {
            Some((format!("In this project already, as {library}"), true))
        }
        (Ok(_), Some(ListedElsewhere::File(reader))) => Some((
            format!("Read by {reader}, whose parts include its own"),
            true,
        )),
        (Ok(FolderFileRead::VerilogA(modules)), None) if !modules.is_empty() => Some((
            format!(
                "Verilog-A source of {}. The Add model file\u{2026} button makes a cell of it.",
                modules.join(", ")
            ),
            true,
        )),
        (Ok(_), None) if file.parts().is_empty() => {
            Some(("Defines no model and no subcircuit".to_owned(), true))
        }
        (Ok(_), None) => None,
    }
}

fn counted(count: usize, thing: &str) -> String {
    match count {
        1 => format!("1 {thing}"),
        count => format!("{count} {thing}s"),
    }
}

/// Put the part in hand on the cursor: a library folder's once its file is
/// in the project.
pub(crate) fn place_part_in_hand(cx: &mut Cx<'_, ModelsFeature>) {
    let Some(Ok(mut placement)) = cx.state.workspace.part_in_hand_placement(cx.model) else {
        return;
    };
    let in_folder = cx
        .state
        .workspace
        .part_in_hand()
        .is_some_and(|part| part.in_folder.is_some());
    if in_folder {
        let Some(part) = copy_part_in_hand_into_project(cx) else {
            return;
        };
        match part.placement(&cx.model.model_library_manager) {
            Some(Ok(copy)) => placement = copy,
            Some(Err(reason)) => {
                cx.wb.prompt_warning(reason);
                return;
            }
            None => return,
        }
    }
    cx.wb.outbox.push(ArmPartPlacement(placement));
    cx.state.focus_schematic = true;
}

/// Copy the file of the library folder's part in hand into the project, say
/// so, and put the project's own copy of the part in hand.
pub(crate) fn copy_part_in_hand_into_project(cx: &mut Cx<'_, ModelsFeature>) -> Option<PartRow> {
    let part = cx.state.workspace.part_in_hand()?.clone();
    match cx.model.copy_folder_part_into_project(&part) {
        Ok(copied) => {
            cx.wb.prompt(copied.receipt);
            let workspace = &mut cx.state.workspace;
            if matches!(workspace.scope, super::SourceKey::Folder(_)) {
                workspace.scope = copied.part.source.clone();
                workspace.table = Default::default();
            }
            workspace.selected = Some(copied.part.key.clone());
            Some(copied.part)
        }
        Err(refusal) => {
            cx.model
                .record(LogSeverity::Warning, LogSource::Studio, refusal.clone());
            cx.wb.prompt_warning(refusal);
            None
        }
    }
}
