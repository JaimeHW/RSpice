//! File > Import Verilog-A/AMS: a root file and every file its includes
//! reach become cell views of their own, whatever view is in front. The
//! views are of the root's language: a `.v` root makes `verilog` views, a
//! `.va` root `veriloga` views and a `.vams` root `verilogams` views.
//!
//! The dialog names the file, by its path from the project folder when it
//! is inside it. A file outside it is copied in with the includes beside
//! it, unless the reader unticks the copy and the view uses the file where
//! it is; nothing is ever written over. It asks which library and, when the
//! file declares several, which top modules get a cell. Each include not
//! yet found is a row with Locate… at its end, and nothing is created while
//! one is missing or the source cannot be read.
//!
//! Add model files brings a Verilog-A file in without this dialog: its sheet
//! asks the same questions, and [`import_veriloga_file`] makes the cells.

use std::path::Path;

use egui::Context;

use crate::state::workspace::DeclaredModule;
use crate::state::workspace::ImportedInclude;
use crate::state::{
    CellViewRef, ProjectSourceBundle, ProjectSourceDependency, ProjectSourceFile,
    ProjectSourceOwner,
};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::{Cell, Column, DataTable, TextRun};
use crate::ui::widgets::{
    CheckState, Dialog, DialogChoice, DialogHintTone, DialogSize, SettingGrid, band_header, select,
    setting_value,
};
use crate::workbench::app_state::Model;
use crate::workbench::documents::source_editing::{
    PickedSource, VerilogAImportFormState, VerilogAWorkbenchState, close_veriloga_import_form,
    import_dropped_veriloga_sources, request_veriloga_import_locate, writable_libraries,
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

/// What a copy into the project folder takes: the root and each include
/// found beside it, from where each is to where it goes. Headers from
/// include folders and the built-in headers stay where they are.
#[derive(Debug, Clone)]
pub(in crate::workbench) struct CopyPlan {
    /// The project folder's name.
    pub project: String,
    /// Each file by the path the import names it by, with where it is read
    /// from and where it is written.
    pub files: Vec<(String, std::path::PathBuf, std::path::PathBuf)>,
}

impl CopyPlan {
    /// The first file the project folder already has, by its name there.
    fn clash(&self) -> Option<&str> {
        self.files
            .iter()
            .find(|(_, _, to)| to.exists())
            .map(|(name, _, _)| name.as_str())
    }
}

/// Whether `path` is inside `folder`, compared as the disk resolves both.
fn is_inside(path: &Path, folder: &Path) -> bool {
    let resolved = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    resolved(path).starts_with(resolved(folder))
}

/// The copy the form offers: for a file read from a folder outside the
/// project folder, when the project has one.
pub(in crate::workbench) fn copy_plan(
    form: &VerilogAImportFormState,
    project_folder: Option<&Path>,
) -> Option<CopyPlan> {
    let folder = form.folder.as_deref()?;
    let project = project_folder?;
    if is_inside(folder, project) {
        return None;
    }
    let names = std::iter::once(form.file_name.clone()).chain(
        form.closure
            .files
            .iter()
            .filter(|file| {
                file.include == ImportedInclude::Found && !form.from_folders.contains(&file.path)
            })
            .map(|file| file.path.clone()),
    );
    Some(CopyPlan {
        project: project.file_name().map_or_else(
            || project.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        ),
        files: names
            .map(|name| {
                let (from, to) = (folder.join(&name), project.join(&name));
                (name, from, to)
            })
            .collect(),
    })
}

/// Copy each file of `copy`, never over a file already there. A copy that
/// fails part way takes back what it wrote. Returns the files written.
#[cfg(not(target_arch = "wasm32"))]
fn copy_into_project(copy: &CopyPlan) -> Result<Vec<std::path::PathBuf>, String> {
    let mut written = Vec::new();
    for (name, from, to) in &copy.files {
        let copied = (|| -> std::io::Result<()> {
            if let Some(folder) = to.parent() {
                std::fs::create_dir_all(folder)?;
            }
            let mut source = std::fs::File::open(from)?;
            let mut target = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(to)?;
            std::io::copy(&mut source, &mut target).map(|_| ())
        })();
        if let Err(error) = copied {
            if error.kind() != std::io::ErrorKind::AlreadyExists {
                let _ = std::fs::remove_file(to);
            }
            for path in &written {
                let _ = std::fs::remove_file(path);
            }
            return Err(format!(
                "{name} could not be copied into {}: {error}",
                copy.project
            ));
        }
        written.push(to.clone());
    }
    Ok(written)
}

/// Keep `bundle` in its file on disk when the form's file was read from
/// one: the copy in the project folder when the reader asked for it, else
/// the file where it is. The folders Locate found includes in become the
/// source's include folders. Returns the files the copy wrote.
#[cfg(not(target_arch = "wasm32"))]
fn keep_in_file(
    model: &Model,
    form: &VerilogAImportFormState,
    module: &str,
    bundle: &mut ProjectSourceBundle,
) -> Result<Vec<std::path::PathBuf>, String> {
    let Some(folder) = form.folder.as_deref() else {
        return Ok(Vec::new());
    };
    let project_folder = model.workspace.content.project.data_root();
    if !form.include_folders.is_empty() {
        let mut profile =
            rspice_simulation::project_veriloga::build_profile::VerilogABuildProfile::starter(
                module,
            );
        // Every module of the file is a cell's, so none is singled out.
        profile.entry_modules.clear();
        profile.include_paths = form
            .include_folders
            .iter()
            .map(|folder| folder.display().to_string())
            .collect();
        let file = ProjectSourceFile::try_new(".rspice/veriloga-build.toml", profile.to_toml()?)
            .map_err(|error| error.to_string())?;
        bundle
            .add_build_profile_file(&form.file_name, file)
            .map_err(|error| error.to_string())?;
    }
    let (target, written) = match copy_plan(form, project_folder).filter(|_| form.copy) {
        Some(copy) => (
            project_folder.map_or_else(
                || folder.join(&form.file_name),
                |project| project.join(&form.file_name),
            ),
            copy_into_project(&copy)?,
        ),
        None => (folder.join(&form.file_name), Vec::new()),
    };
    if let Err(error) =
        crate::state::workspace::keep_bundle_in_file(bundle, Some(&target), project_folder)
    {
        for path in &written {
            let _ = std::fs::remove_file(path);
        }
        return Err(error);
    }
    Ok(written)
}

/// Why the form cannot create its cells yet, when it cannot: the source does
/// not parse, a file is missing, no library can be written, no module is
/// chosen, or the copy would write over a file the project folder has. A
/// missing file is stated before a parse failure it may cause.
fn import_refusal(
    messages: crate::workbench::MessageCatalog,
    form: &VerilogAImportFormState,
    libraries: &[String],
    copy: Option<&CopyPlan>,
) -> Option<String> {
    let missing = form.closure.missing().collect::<Vec<_>>();
    let clash = copy.filter(|_| form.copy).and_then(CopyPlan::clash);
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
        ([], Ok(_)) => clash
            .map(|file| messages.format(MessageId::VerilogAImportCopyClash, &[("file", file)]))
            .or_else(|| form.error.clone()),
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

/// The dialog's width: a file's whole path on a line.
const DIALOG_WIDTH: f32 = 600.0;
/// The least the label column is, so a help line wraps to two lines at most.
const LABEL_LEAST: f32 = 180.0;
/// The tallest the list of modules grows before it scrolls.
const MODULE_LIST_HEIGHT: f32 = 8.0 * 28.0;

fn mono() -> egui::FontId {
    theme::mono(tokens::FS_1, FontWeight::Regular)
}

fn sans() -> egui::FontId {
    theme::sans(tokens::FS_1, FontWeight::Regular)
}

/// The file the dialog imports, as the File row names it: by its path from
/// the project folder when it is inside it, else whole.
fn shown_path(form: &VerilogAImportFormState, project_folder: Option<&Path>) -> String {
    let Some(folder) = form.folder.as_deref() else {
        return form.file_name.clone();
    };
    let whole = folder.join(&form.file_name);
    let resolved = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    project_folder
        .and_then(|project| {
            resolved(&whole)
                .strip_prefix(resolved(project))
                .ok()
                .map(|inside| inside.display().to_string())
        })
        .unwrap_or_else(|| whole.display().to_string())
}

/// What the copy's tooltip says goes into the project folder.
fn copy_hint(messages: &MessageCatalog, form: &VerilogAImportFormState, copy: &CopyPlan) -> String {
    let leaf = |name: &str| name.rsplit('/').next().unwrap_or(name).to_owned();
    let includes = copy
        .files
        .iter()
        .skip(1)
        .map(|(name, _, _)| leaf(name))
        .collect::<Vec<_>>();
    let root = leaf(&form.file_name);
    match includes.split_last() {
        None => messages.format(
            MessageId::VerilogAImportCopyHintAlone,
            &[("file", &root), ("project", &copy.project)],
        ),
        Some((last, [])) => messages.format(
            MessageId::VerilogAImportCopyHint,
            &[
                ("file", &root),
                ("includes", last),
                ("project", &copy.project),
            ],
        ),
        Some((last, rest)) => messages.format(
            MessageId::VerilogAImportCopyHint,
            &[
                ("file", &root),
                ("includes", &format!("{} and {last}", rest.join(", "))),
                ("project", &copy.project),
            ],
        ),
    }
}

/// A check box with `words` beside it on the control's height, the whole
/// line its target. Returns its response.
fn check_line(ui: &mut egui::Ui, words: &str, on: bool) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let galley = ui
        .painter()
        .layout_no_wrap(words.to_owned(), sans(), t.color.text);
    let side = crate::ui::widgets::CHECK_BOX_SIDE;
    let gap = tokens::SP_2;
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(side + gap + galley.size().x, t.metrics.ctl_h),
        egui::Sense::click(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), on, words)
    });
    let mark = egui::Rect::from_min_size(
        egui::pos2(rect.left(), rect.center().y - side * 0.5),
        egui::Vec2::splat(side),
    );
    crate::ui::widgets::paint_check_box(
        ui.painter(),
        mark,
        on.into(),
        ui.is_enabled(),
        response.hovered(),
    );
    ui.painter().galley(
        egui::pos2(mark.right() + gap, rect.center().y - galley.size().y * 0.5),
        galley,
        t.color.text,
    );
    response
}

/// Draw Import Verilog-A/AMS while it is open, over the Verilog-A views'
/// state, the model and the reader's messages. Returns whether the reader
/// asked to import a plan that is ready.
///
/// Its rows name the file and, for a file outside the project folder,
/// whether it is copied in; the library its cells are made in; which
/// modules become cells; and each include not yet found, with Locate… at
/// its end.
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
    let project_folder = model.workspace.content.project.data_root();
    let copy = copy_plan(&form, project_folder);
    let refusal = import_refusal(*messages, &form, &libraries, copy.as_ref());
    let ready = refusal.is_none() && !plan.is_empty();
    let title = messages.text(MessageId::VerilogAImportTitle);
    let primary = messages.text(MessageId::VerilogAImportPrimary);
    let description = messages.text(MessageId::VerilogAImportDescription);
    let file_label = messages.text(MessageId::VerilogAImportFile);
    let copy_label = messages.text(MessageId::VerilogAImportCopy);
    let library_label = messages.text(MessageId::VerilogAImportLibrary);
    let modules_label = messages.text(MessageId::VerilogAImportModules);
    let module_header = messages.text(MessageId::VerilogAImportModule);
    let ports_header = messages.text(MessageId::VerilogAImportPorts);
    let not_found_label = messages.text(MessageId::VerilogAImportNotFound);
    let locate = messages.text(MessageId::VerilogAImportLocate);
    let hint = copy.as_ref().map(|copy| copy_hint(messages, &form, copy));
    let path = shown_path(&form, project_folder);
    let missing = form
        .closure
        .missing()
        .map(|file| file.path.clone())
        .collect::<Vec<_>>();
    let modules = form
        .closure
        .modules
        .as_ref()
        .map_or_else(|_| Vec::new(), Clone::clone);
    let mut chosen = modules
        .iter()
        .map(|module| form.chosen.contains(&module.name))
        .collect::<Vec<_>>();
    let mut copy_on = form.copy;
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
            file_label.as_str(),
            library_label.as_str(),
            modules_label.as_str(),
            not_found_label.as_str(),
        ];
        let grid = SettingGrid::new(ui, &labels, LABEL_LEAST);
        grid.row(ui, &file_label, None, |ui| {
            // A long path is shortened from the front, whole on hover.
            let shown =
                crate::ui::panels::elide_path_front(ui, &path, &mono(), ui.available_width());
            let mut job = egui::text::LayoutJob::default();
            job.append(
                &shown,
                0.0,
                egui::TextFormat {
                    font_id: mono(),
                    color: t.color.text,
                    valign: egui::Align::Center,
                    ..Default::default()
                },
            );
            let response = setting_value(ui, job);
            if shown != path {
                response.on_hover_text(&path);
            }
        });
        if let Some(hint) = hint.as_deref() {
            grid.row(ui, "", None, |ui| {
                if check_line(ui, &copy_label, copy_on)
                    .on_hover_text(hint)
                    .clicked()
                {
                    copy_on = !copy_on;
                }
            });
        }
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
                    .max_height(MODULE_LIST_HEIGHT)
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
        for (index, name) in missing.iter().enumerate() {
            let label = if index == 0 {
                not_found_label.as_str()
            } else {
                ""
            };
            grid.row(ui, label, None, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = tokens::SP_3;
                    let galley = ui
                        .painter()
                        .layout_no_wrap(name.clone(), mono(), t.color.text);
                    let (rect, response) = ui.allocate_exact_size(
                        egui::vec2(galley.size().x, t.metrics.ctl_h),
                        egui::Sense::hover(),
                    );
                    response.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::Label, true, name)
                    });
                    ui.painter().galley(
                        egui::pos2(rect.left(), rect.center().y - galley.size().y * 0.5),
                        galley,
                        t.color.text,
                    );
                    if crate::ui::widgets::Button::new(&locate).show(ui).clicked() {
                        locate_path = Some(name.clone());
                    }
                });
            });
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
        if copy_on != form.copy {
            form.copy = copy_on;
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
    let project_folder = model.workspace.content.project.data_root();
    if form.copy
        && let Some(file) = copy_plan(&form, project_folder)
            .as_ref()
            .and_then(CopyPlan::clash)
    {
        return Err(format!(
            "The project folder already has {file}, and nothing is written over it."
        ));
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
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    let mut bundle = ProjectSourceBundle::try_new(
        ProjectSourceOwner::cell_view(first.clone()),
        form.file_name.as_str(),
        root.as_str(),
        imported_files(&form)?,
        imported_edges(&form)?,
    )
    .map_err(|error| error.to_string())?;
    // A file read from this computer stays a file: the source is read from
    // it, and saved to it.
    #[cfg(not(target_arch = "wasm32"))]
    let written = keep_in_file(model, &form, &plan[0].0.name, &mut bundle)?;
    let bundle_id = bundle.id();
    if let Err(error) = model.publish_veriloga_cells(&plan, first_is_new, bundle, None) {
        #[cfg(not(target_arch = "wasm32"))]
        for path in &written {
            let _ = std::fs::remove_file(path);
        }
        return Err(error);
    }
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
    let created = plan
        .iter()
        .map(|(_, reference, _)| reference.display_path())
        .collect::<Vec<_>>()
        .join(", ");
    Ok(ImportedVerilogACells {
        first,
        record: format!("Imported {} as {created}.", form.file_name),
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
