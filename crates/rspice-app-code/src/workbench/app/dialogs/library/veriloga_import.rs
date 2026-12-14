//! File > Import Verilog/Verilog-A/AMS: a root file and every file its
//! includes reach become cell views of their own, whatever view is in front.
//! The views are of the root's language: a `.v` root makes `verilog` views,
//! a `.va` root `veriloga` views and a `.vams` root `verilogams` views.
//! Replacing an open view's source from a file is the Verilog-A editor's own
//! command, and waits for the confirmation below.
//!
//! The dialog, titled for the file's language, states the file's location,
//! asks which library and, when the file declares several, which top modules
//! get a cell, and names the cells the answer makes. Each module lands in the
//! cell named after it, or the first free suffixed name. Its Includes band
//! lists what the root's includes reach and where each comes from: beside the
//! file, or supplied by RSpice as a standard header. A file still missing is
//! listed among them in the warning tone, with Locate… at its row's end.
//! Nothing is created while a file is missing or the source cannot be read.
//!
//! Add model files brings a Verilog-A file in without this dialog: its sheet
//! asks the same questions, and [`import_veriloga_file`] makes the cells.

use std::path::Path;

use egui::Context;

use crate::state::MAX_PROJECT_CODE_SOURCE_BYTES;
use crate::state::workspace::DeclaredModule;
use crate::state::workspace::ImportedInclude;
use crate::state::workspace::VERILOGA_LIBRARY_NAME;
use crate::state::{
    CellViewRef, ProjectSourceBundle, ProjectSourceDependency, ProjectSourceFile,
    ProjectSourceOwner,
};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::{Cell, Column, DataTable, TextRun, Tone};
use crate::ui::widgets::{
    CheckState, CommandForm, Dialog, DialogChoice, DialogHintTone, DialogSize, PROBLEM_MARK_SIDE,
    Problem, SettingGrid, band_header, paint_problem_mark, select, setting_value,
};
use crate::workbench::app_state::Model;
use crate::workbench::documents::source_editing::persist_global_veriloga_library;
use crate::workbench::documents::source_editing::{
    PickedSource, VerilogAImportFormState, VerilogAReplaceReview, VerilogAWorkbenchState,
    close_veriloga_import_form, import_dropped_veriloga_sources, request_veriloga_import_locate,
    writable_libraries,
};
use crate::workbench::framework::requests::VerilogAFileToImport;
use crate::workbench::{MessageCatalog, MessageId};

/// Where each chosen top module of the form's file lands in its library:
/// the module, its cell view, and whether that cell is new.
fn planned_cells(
    model: &Model,
    form: &VerilogAImportFormState,
) -> Vec<(DeclaredModule, CellViewRef, bool)> {
    if form.closure.modules.is_err() {
        return Vec::new();
    }
    model.plan_veriloga_cells(&form.library, &form.file_name, &form.chosen_modules())
}

/// The files the root's includes reach, as bundle files at the paths the
/// form found them under.
fn imported_files(form: &VerilogAImportFormState) -> Result<Vec<ProjectSourceFile>, String> {
    form.closure
        .files
        .iter()
        .filter(|file| file.include == ImportedInclude::Found)
        .map(|file| {
            let contents = form
                .files
                .get(&file.path)
                .ok_or_else(|| format!("{} is not in the import.", file.path))?;
            ProjectSourceFile::try_new(file.path.clone(), contents.clone())
                .map_err(|error| error.to_string())
        })
        .collect()
}

/// The include each found file was first reached by, as bundle edges.
fn imported_edges(form: &VerilogAImportFormState) -> Result<Vec<ProjectSourceDependency>, String> {
    form.closure
        .edges
        .iter()
        .map(|(importer, imported)| {
            ProjectSourceDependency::try_new(importer.clone(), imported.clone())
                .map_err(|error| error.to_string())
        })
        .collect()
}

/// Why the form cannot create its cells yet, when it cannot: the source does
/// not parse, a file is missing, no library can be written, or no module is
/// chosen. A missing file is stated before a parse failure it may cause.
fn import_refusal(
    messages: crate::workbench::MessageCatalog,
    form: &VerilogAImportFormState,
    libraries: &[String],
) -> Option<String> {
    let missing = form.closure.missing().collect::<Vec<_>>();
    match (missing.as_slice(), &form.closure.modules) {
        ([], Err(reason)) => Some(messages.format(
            MessageId::VerilogAImportRefused,
            &[("file_name", &form.file_name), ("reason", reason)],
        )),
        ([], Ok(_)) if libraries.is_empty() => {
            Some(messages.text(MessageId::VerilogAImportNoLibrary))
        }
        ([], Ok(_)) if form.chosen_modules().is_empty() => {
            Some(messages.text(MessageId::VerilogAImportNoModuleChosen))
        }
        ([], Ok(_)) => form.error.clone(),
        ([file], _) => Some(messages.format(
            MessageId::VerilogAImportMissingOne,
            &[("file", &file.path), ("including", included_by(file))],
        )),
        (files, _) => Some(messages.format(
            MessageId::VerilogAImportMissingMany,
            &[("count", &files.len().to_string())],
        )),
    }
}

/// The file whose directive asks for `file`.
fn included_by(file: &crate::state::workspace::ImportClosureFile) -> &str {
    match &file.include {
        ImportedInclude::Missing { included_by } => included_by,
        ImportedInclude::Found | ImportedInclude::BuiltIn => "",
    }
}

/// The dialog's width: a file's folder and a few cell names whole on a line.
const DIALOG_WIDTH: f32 = 600.0;
/// The least the label column is, so a help line wraps to two lines at most.
const LABEL_LEAST: f32 = 180.0;
/// The tallest the list of includes grows before it scrolls.
const INCLUDE_LIST_HEIGHT: f32 = 8.0 * 28.0;

/// The dialog's title, naming the language of the file it imports.
fn import_title(messages: &MessageCatalog, file_name: &str) -> String {
    let language = match crate::state::ViewType::of_hdl_root(file_name) {
        Some(crate::state::ViewType::Verilog) => "Verilog",
        Some(crate::state::ViewType::VerilogAms) => "Verilog-AMS",
        _ => "Verilog-A",
    };
    messages.format(MessageId::VerilogAImportTitle, &[("language", language)])
}

fn mono() -> egui::FontId {
    theme::mono(tokens::FS_1, FontWeight::Regular)
}

/// An include that is not found: its name in the warning tone, behind the
/// warning's mark.
fn missing_include(path: &str) -> Cell {
    Cell::text(path)
        .toned(Tone::Caution)
        .mark(|painter, square, _| {
            let mark =
                egui::Rect::from_center_size(square.center(), egui::Vec2::splat(PROBLEM_MARK_SIDE));
            paint_problem_mark(painter, mark, Problem::Warning);
        })
}

fn sans() -> egui::FontId {
    theme::sans(tokens::FS_1, FontWeight::Regular)
}

fn text_format(font: egui::FontId, color: egui::Color32) -> egui::TextFormat {
    egui::TextFormat {
        font_id: font,
        color,
        valign: egui::Align::Center,
        ..Default::default()
    }
}

/// Draw Import Verilog/Verilog-A/AMS… while it is open, over the Verilog-A views'
/// state, the model and the reader's messages. Returns whether the reader
/// asked to import a plan that is ready.
///
/// The file's band says where it is, which library its cells are made in,
/// which modules become cells and which cells they become; the Includes band
/// lists each file its includes reach and where it comes from, a missing one
/// with Locate… at the end of its row.
pub(in crate::workbench) fn render_veriloga_import_dialog(
    veriloga: &mut VerilogAWorkbenchState,
    model: &Model,
    messages: &MessageCatalog,
    ctx: &Context,
) -> bool {
    let Some(form) = veriloga.import_form.clone() else {
        return false;
    };
    let libraries = writable_libraries(&model.library_manager);
    let plan = planned_cells(model, &form);
    let refusal = import_refusal(*messages, &form, &libraries);
    let ready = refusal.is_none() && !plan.is_empty();
    let title = import_title(messages, &form.file_name);
    let primary = messages.text(MessageId::VerilogAImportPrimary);
    let description = messages.text(MessageId::VerilogAImportDescription);
    let location_label = messages.text(MessageId::VerilogAImportLocation);
    let file_header = messages.text(MessageId::VerilogAImportFile);
    let library_label = messages.text(MessageId::VerilogAImportLibrary);
    let modules_label = messages.text(MessageId::VerilogAImportModules);
    let module_header = messages.text(MessageId::VerilogAImportModule);
    let ports_header = messages.text(MessageId::VerilogAImportPorts);
    let creates_label = messages.text(MessageId::VerilogAImportCreates);
    let locate = messages.text(MessageId::VerilogAImportLocate);
    let include_header = messages.text(MessageId::VerilogAImportIncludes);
    let source_header = messages.text(MessageId::VerilogAImportIncludeSource);
    let found = messages.text(MessageId::VerilogAImportIncludeFound);
    let built_in = messages.text(MessageId::VerilogAImportIncludeBuiltIn);
    // Each file the includes reach, where it comes from, and whether it is
    // missing.
    let includes = form
        .closure
        .files
        .iter()
        .map(|file| match &file.include {
            ImportedInclude::Found => (file.path.clone(), found.clone(), false),
            ImportedInclude::BuiltIn => (file.path.clone(), built_in.clone(), false),
            ImportedInclude::Missing { included_by } => (
                file.path.clone(),
                messages.format(
                    MessageId::VerilogAImportMissingFile,
                    &[("including", included_by)],
                ),
                true,
            ),
        })
        .collect::<Vec<_>>();
    let any_missing = includes.iter().any(|(_, _, missing)| *missing);
    let modules = form
        .closure
        .modules
        .as_ref()
        .map_or_else(|_| Vec::new(), Clone::clone);
    let mut chosen = modules
        .iter()
        .map(|module| form.chosen.contains(&module.name))
        .collect::<Vec<_>>();
    let mut picked = None;
    let mut locate_path = None;
    let mut chosen_changed = false;
    let mut shell = Dialog::new(title, primary)
        .description(description)
        .size(DialogSize::Transaction)
        .width_from_content(DIALOG_WIDTH)
        .flush_body()
        .overlay_scrollbar()
        .ghost("Cancel")
        .primary_enabled(ready);
    if let Some(reason) = refusal.as_deref() {
        shell = shell.hint(reason).hint_tone(DialogHintTone::Error);
    }
    let choice = shell.show(ctx, |ui| {
        let t = Tokens::get(ui.ctx());
        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
        let labels = [
            location_label.as_str(),
            library_label.as_str(),
            modules_label.as_str(),
            creates_label.as_str(),
        ];
        let grid = SettingGrid::new(ui, &labels, LABEL_LEAST);
        band_header(ui, &form.file_name, None);
        grid.row(ui, &location_label, None, |ui| {
            // The whole path shortened from the front, its folder muted and
            // its name in the primary text; whole on hover.
            let name = form.file_name.as_str();
            let whole = form.folder.as_ref().map_or_else(
                || name.to_owned(),
                |folder| folder.join(name).display().to_string(),
            );
            let shown =
                crate::ui::panels::elide_path_front(ui, &whole, &sans(), ui.available_width());
            let folder = shown.strip_suffix(name).unwrap_or(&shown);
            let mut job = egui::text::LayoutJob::default();
            job.append(folder, 0.0, text_format(sans(), t.color.text_dim));
            job.append(name, 0.0, text_format(sans(), t.color.text));
            let response = setting_value(ui, job);
            if shown != whole {
                response.on_hover_text(whole);
            }
        });
        grid.row(
            ui,
            &library_label,
            Some("The design library the cells are made in."),
            |ui| {
                ui.add_enabled_ui(!libraries.is_empty(), |ui| {
                    picked = select(
                        ui,
                        "workbench.veriloga-import.library",
                        &library_label,
                        &form.library,
                        &libraries,
                        grid.control_width(ui),
                    );
                });
            },
        );
        if !plan.is_empty() {
            grid.row(ui, &creates_label, None, |ui| {
                let mut job = egui::text::LayoutJob::default();
                for (index, (module, reference, new_cell)) in plan.iter().enumerate() {
                    if index > 0 {
                        job.append(", ", 0.0, text_format(sans(), t.color.text_dim));
                    }
                    job.append(&reference.cell, 0.0, text_format(mono(), t.color.text));
                    if module.name != reference.cell {
                        job.append(
                            &format!(" for module {}", module.name),
                            0.0,
                            text_format(sans(), t.color.text_dim),
                        );
                    }
                    if !new_cell {
                        job.append(
                            ", an existing cell",
                            0.0,
                            text_format(sans(), t.color.text_dim),
                        );
                    }
                }
                setting_value(ui, job);
            });
        }
        // One module is chosen by importing at all; several are each the
        // reader's choice.
        if modules.len() > 1 {
            band_header(ui, &modules_label, Some(&modules.len().to_string()));
            let ticked = chosen.iter().filter(|on| **on).count();
            let columns = [
                Column::name(module_header.clone(), 200.0)
                    .checks(CheckState::of(ticked, modules.len()))
                    .unsortable(),
                Column::reading(ports_header.clone(), 240.0).unsortable(),
            ];
            let response =
                DataTable::new("workbench.veriloga-import.modules", &columns, modules.len())
                    .standard_rows()
                    .max_height(INCLUDE_LIST_HEIGHT)
                    .show(ui, |index| {
                        let module = &modules[index];
                        vec![
                            Cell::code(module.name.clone()).check(chosen[index]),
                            Cell::runs(vec![TextRun::Muted(module.ports.join(", "))]),
                        ]
                    });
            if let Some((index, on)) = response.checked
                && let Some(chosen) = chosen.get_mut(index)
            {
                *chosen = on;
                chosen_changed = true;
            }
            if let Some((_, on)) = response.checked_all {
                chosen.iter_mut().for_each(|chosen| *chosen = on);
                chosen_changed = true;
            }
        }
        if !includes.is_empty() {
            band_header(ui, &include_header, Some(&includes.len().to_string()));
            // A missing file's row ends in Locate…, in a column of its own.
            let mut columns = vec![
                Column::name(file_header.clone(), 200.0),
                Column::reading(source_header.clone(), 240.0),
            ];
            if any_missing {
                columns.push(Column::name("", 0.0).unsortable());
            }
            let response = DataTable::new(
                "workbench.veriloga-import.includes",
                &columns,
                includes.len(),
            )
            .standard_rows()
            .max_height(INCLUDE_LIST_HEIGHT)
            .show(ui, |index| {
                let (path, from, missing) = &includes[index];
                let mut cells = vec![
                    if *missing {
                        missing_include(path)
                    } else {
                        Cell::text(path.clone())
                    },
                    Cell::runs(vec![TextRun::Muted(from.clone())]),
                ];
                if any_missing {
                    cells.push(if *missing {
                        Cell::button(locate.clone())
                    } else {
                        Cell::empty()
                    });
                }
                cells
            });
            if let Some((index, _)) = response.pressed
                && let Some((path, _, _)) = includes.get(index)
            {
                locate_path = Some(path.clone());
            }
        }
    });
    if let Some(form) = veriloga.import_form.as_mut() {
        if let Some(index) = picked
            && let Some(library) = libraries.get(index)
        {
            form.library = library.clone();
            form.error = None;
        }
        if chosen_changed {
            form.chosen = modules
                .iter()
                .zip(&chosen)
                .filter(|(_, on)| **on)
                .map(|(module, _)| module.name.clone())
                .collect();
            form.error = None;
        }
    }
    if let Some(path) = locate_path {
        request_veriloga_import_locate(veriloga, &path);
    }
    match choice {
        DialogChoice::Primary if ready => true,
        DialogChoice::Ghost | DialogChoice::Cancelled => {
            close_veriloga_import_form(veriloga);
            false
        }
        DialogChoice::Primary | DialogChoice::None | DialogChoice::Secondary => false,
    }
}

/// The confirmation "Replace source from file…" opens once a file is
/// picked: which file it replaces, and with what. Nothing is replaced until
/// it is confirmed.
pub(in crate::workbench) fn render_veriloga_replace_dialog(
    replace_review: &mut Option<VerilogAReplaceReview>,
    messages: &MessageCatalog,
    ctx: &Context,
) -> bool {
    let Some(review) = replace_review.clone() else {
        return false;
    };
    let title = messages.text(MessageId::VerilogAReplaceTitle);
    let primary = messages.text(MessageId::VerilogAReplacePrimary);
    let description = messages.text(MessageId::VerilogAReplaceDescription);
    let view_label = messages.text(MessageId::VerilogAReplaceView);
    let replaces = messages.text(MessageId::VerilogAReplaceFile);
    let with = messages.text(MessageId::VerilogAReplaceWith);
    let view = review.target.view.display_path();
    let choice = CommandForm::new(&title, &primary)
        .describe(&description)
        .show(ctx, |rows| {
            rows.value_mono(&view_label, &view);
            rows.value_mono(&replaces, &review.target.logical_path);
            rows.value_mono(&with, &review.file_name);
            None
        });
    match choice {
        DialogChoice::Primary => true,
        DialogChoice::Ghost | DialogChoice::Cancelled => {
            *replace_review = None;
            false
        }
        DialogChoice::None | DialogChoice::Secondary => false,
    }
}

/// What an import made: the first module's cell view, which opens in
/// Design, and the line the log records.
pub struct ImportedVerilogACells {
    pub first: CellViewRef,
    pub record: String,
}

/// Create the form's cells in one library transaction. Nothing is published
/// unless every cell, view and bundle is. The shell opens the first in Design
/// (commands/veriloga_commits.rs).
pub fn publish_veriloga_import(
    model: &mut Model,
    veriloga: &mut VerilogAWorkbenchState,
) -> Result<ImportedVerilogACells, String> {
    let form = veriloga
        .import_form
        .clone()
        .ok_or_else(|| "No Verilog-A import is open.".to_owned())?;
    if form.project_id != model.workspace.content.project.id() {
        return Err("The active project changed while the import was open.".to_owned());
    }
    if let Some(missing) = form.closure.missing().next() {
        return Err(format!("{} is missing.", missing.path));
    }
    if let Err(reason) = &form.closure.modules {
        return Err(format!("{} cannot be read: {reason}", form.file_name));
    }
    if !writable_libraries(&model.library_manager).contains(&form.library) {
        return Err(format!("Library '{}' cannot be written.", form.library));
    }
    let plan = planned_cells(model, &form);
    let Some((_, first, first_is_new)) = plan.first().cloned() else {
        return Err(format!("{} declares no module.", form.file_name));
    };

    let root = form
        .files
        .get(&form.file_name)
        .ok_or_else(|| format!("{} is not in the import.", form.file_name))?;
    // One source for every module: the first cell's view owns it, and
    // each other cell's view shares it, so an edit made through any of
    // them is the source all of them compile.
    let bundle = ProjectSourceBundle::try_new(
        ProjectSourceOwner::cell_view(first.clone()),
        form.file_name.as_str(),
        root.as_str(),
        imported_files(&form)?,
        imported_edges(&form)?,
    )
    .map_err(|error| error.to_string())?;
    let bundle_id = bundle.id();
    model.publish_veriloga_cells(&plan, first_is_new, bundle, None)?;
    // Every module the import made a cell for is compiled, so each has the
    // symbol and the parameters its module declares, not only the one
    // opened first.
    for (module, reference, _) in &plan {
        veriloga.compiles.ask(
            reference.clone(),
            crate::workbench::documents::source_editing::VerilogAModuleKey {
                bundle_id,
                module: Some(module.name.clone()),
            },
        );
    }
    close_veriloga_import_form(veriloga);
    if form.library == VERILOGA_LIBRARY_NAME {
        persist_global_veriloga_library(model);
    }
    let created = plan
        .iter()
        .map(|(_, reference, _)| reference.display_path())
        .collect::<Vec<_>>()
        .join(", ");
    Ok(ImportedVerilogACells {
        first,
        record: format!(
            "Imported {} as {created}; compile it before use.",
            form.file_name
        ),
    })
}

/// Make the cells of the Verilog-A, Verilog or Verilog-AMS file `file` names
/// in its library without the dialog, with every top module it declares: Add
/// model files has asked its questions. A dialog the engineer has open
/// stays as it was.
pub fn import_veriloga_file(
    model: &mut Model,
    veriloga: &mut VerilogAWorkbenchState,
    file: &VerilogAFileToImport,
) -> Result<ImportedVerilogACells, String> {
    let sources = if file.handed_sources.is_empty() {
        vec![read_source(&file.path)?]
    } else {
        file.handed_sources
            .iter()
            .map(|(name, contents)| PickedSource {
                name: name.clone(),
                contents: contents.clone(),
                folder: None,
            })
            .collect()
    };
    let open = veriloga.import_form.take();
    let waiting = std::mem::take(&mut veriloga.import_queue);
    let result = import_dropped_veriloga_sources(model, veriloga, sources).and_then(|()| {
        if let Some(form) = veriloga.import_form.as_mut() {
            file.library.clone_into(&mut form.library);
        }
        publish_veriloga_import(model, veriloga)
    });
    veriloga.import_form = open;
    veriloga.import_queue = waiting;
    result
}

/// The Verilog-A source at `path`, with its folder, which its includes are
/// beside.
fn read_source(path: &Path) -> Result<PickedSource, String> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| format!("{} has no file name.", path.display()))?;
    let bytes =
        std::fs::read(path).map_err(|error| format!("{name} could not be read: {error}"))?;
    if bytes.len() > MAX_PROJECT_CODE_SOURCE_BYTES {
        return Err(format!(
            "{name} is larger than the {} bytes a project keeps a source at.",
            MAX_PROJECT_CODE_SOURCE_BYTES
        ));
    }
    let contents =
        String::from_utf8(bytes).map_err(|error| format!("{name} is not UTF-8 text: {error}"))?;
    Ok(PickedSource {
        name,
        contents,
        folder: path.parent().map(Path::to_path_buf),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ViewType;
    use crate::workbench::code::tests::harness;

    const COUNT: &str = "module count(clk, q);\n  input clk;\n  output reg q;\n  always @(posedge clk) q <= !q;\nendmodule\n";
    const GAIN: &str = "`include \"disciplines.vams\"\nmodule gain(a, b);\n  inout a, b;\n  electrical a, b;\n  analog I(a, b) <+ V(a, b);\nendmodule\n";
    const LEVEL: &str = "`include \"disciplines.vams\"\nmodule level(a, d);\n  inout a;\n  electrical a;\n  output d;\n  reg d;\n  initial d = 0;\n  analog V(a) <+ 0.5;\nendmodule\n";

    /// File > Import makes each root's cells in the root's own language: a
    /// `.v` file Verilog views, a `.va` file Verilog-A views and a `.vams`
    /// file Verilog-AMS views, each named for its type as New View names it.
    #[test]
    fn an_import_makes_views_of_the_language_its_file_states() {
        let mut harness = harness();
        let dropped = [("count.v", COUNT), ("gain.va", GAIN), ("level.vams", LEVEL)]
            .into_iter()
            .map(|(name, contents)| PickedSource {
                name: name.to_owned(),
                contents: contents.to_owned(),
                folder: None,
            })
            .collect();
        import_dropped_veriloga_sources(
            &harness.model,
            &mut harness.state.source_editing.veriloga,
            dropped,
        )
        .expect("every file is a root");
        for (cell, view, view_type) in [
            ("count", "verilog", ViewType::Verilog),
            ("gain", "veriloga", ViewType::VerilogA),
            ("level", "verilogams", ViewType::VerilogAms),
        ] {
            let imported = publish_veriloga_import(
                &mut harness.model,
                &mut harness.state.source_editing.veriloga,
            )
            .unwrap_or_else(|error| panic!("{cell}: {error}"));
            assert_eq!(
                (imported.first.cell.as_str(), imported.first.view.as_str()),
                (cell, view)
            );
            let made = harness
                .model
                .library_manager
                .get_library(&imported.first.library)
                .and_then(|library| library.get_cell(cell))
                .and_then(|cell| cell.get_view(view))
                .map(|view| view.view_type);
            assert_eq!(made, Some(view_type), "{cell}");
        }
        assert!(harness.state.source_editing.veriloga.import_form.is_none());
    }
}
