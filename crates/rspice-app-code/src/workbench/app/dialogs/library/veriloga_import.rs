//! File > Import HDL: a root file and every file its includes
//! reach become cell views of their own, whatever view is in front. The
//! views are of the root's language: a `.v` root makes `verilog` views, a
//! `.va` root `veriloga` views, a `.vams` root `verilogams` views and an
//! `.sv` root `systemverilog` views.
//!
//! The dialog names the file, by its path from the project folder when it
//! is inside it. A file outside it is copied in with the includes beside
//! it, unless the reader unticks the copy and the view uses the file where
//! it is; the dialog writes over nothing. It asks which library and, when the
//! file declares several, which top modules get a cell. Each include not
//! yet found is a row with Locate… at its end, and nothing is created while
//! one is missing or the source cannot be read. What the preprocessor reads
//! the file with, and the files its includes were found in, are always in
//! view.
//!
//! Add model files brings a Verilog-A file in without this dialog: its sheet
//! asks the same questions, and [`import_veriloga_file`] makes the cells. The
//! sheet also asks what becomes of a file whose name the project folder has:
//! its copy can take the place of the file there, in one step that Undo takes
//! back on disk too, or be kept beside it under a free name.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use egui::Context;

use crate::state::workspace::DeclaredModule;
use crate::state::workspace::{ImportedInclude, VerilogACopy, WhenTaken};
#[cfg(not(target_arch = "wasm32"))]
use crate::state::workspace::{ReplacedFile, write_replaced_files};
use crate::state::{
    CellViewRef, ProjectSourceBundle, ProjectSourceDependency, ProjectSourceFile,
    ProjectSourceOwner,
};
use crate::ui::widgets::table::{CELL_PAD, Cell, Column, DataTable, fitted_standard_width};
use crate::ui::widgets::{CommandForm, DIALOG_BODY_INSET, DialogChoice, FormRows, TableColumn};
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

/// The exact closure the project will own, before a file or a cell has
/// been created. This also lets a refused survey use the compiler's mapped
/// diagnostics, including the line in an included SystemVerilog header.
fn import_bundle(
    form: &VerilogAImportFormState,
    owner: ProjectSourceOwner,
) -> Result<ProjectSourceBundle, String> {
    let root = form
        .files
        .get(&form.file_name)
        .ok_or_else(|| format!("{} is not in the import.", form.file_name))?;
    let mut bundle = ProjectSourceBundle::try_new(
        owner,
        form.file_name.as_str(),
        root.as_str(),
        imported_files(form)?,
        imported_edges(form)?,
    )
    .map_err(|error| error.to_string())?;
    if form.unit_profile.is_some() || form.preprocessing != Default::default() {
        let file =
            ProjectSourceFile::try_new(".rspice/veriloga-build.toml", form.profile().to_toml()?)
                .map_err(|error| error.to_string())?;
        bundle
            .add_build_profile_file(&form.file_name, file)
            .map_err(|error| error.to_string())?;
    }
    Ok(bundle)
}

fn systemverilog_message(file: &str, line: Option<usize>, message: &str) -> String {
    let at = line.map(|line| format!(" line {line}")).unwrap_or_default();
    format!("{file}{at} — {message}")
}

pub(crate) fn systemverilog_parse_error(form: &VerilogAImportFormState) -> Option<String> {
    let bundle = import_bundle(form, ProjectSourceOwner::ProjectWide).ok()?;
    let error = rspice_simulation::project_veriloga::live_check::check_source(&bundle, None)
        .into_iter()
        .find(|finding| {
            finding.severity == rspice_vocabulary::diagnostics::DiagnosticSeverity::Error
        })?;
    Some(systemverilog_message(
        error.source_path.as_deref().unwrap_or(&form.file_name),
        error.line,
        &error.message,
    ))
}

/// The copy the form offers into the project of `model`. A library kept in
/// a folder of its own takes the source's text into its own files, so
/// nothing is copied beside the project for it.
fn offered_copy(model: &Model, form: &VerilogAImportFormState) -> Option<VerilogACopy> {
    if model.library_manager.is_referenced(&form.library) {
        return None;
    }
    VerilogACopy::plan(
        &form.file_name,
        form.folder.as_deref()?,
        &form.closure,
        &form.from_folders,
        model.workspace.content.project.data_root()?,
    )
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct WrittenCopy {
    files: Vec<PathBuf>,
    private_folder: Option<PathBuf>,
    /// The files of the project folder the copy took the places of.
    replaced: Vec<ReplacedFile>,
}

#[cfg(not(target_arch = "wasm32"))]
impl WrittenCopy {
    fn rollback(&self) {
        let _ = write_replaced_files(&self.replaced, false);
        for path in &self.files {
            let _ = std::fs::remove_file(path);
        }
        if let Some(folder) = &self.private_folder {
            // Only empty directories created below the private folder may go.
            for path in &self.files {
                for parent in path
                    .ancestors()
                    .skip(1)
                    .take_while(|p| p.starts_with(folder) && *p != folder)
                {
                    let _ = std::fs::remove_dir(parent);
                }
            }
            let _ = std::fs::remove_dir(folder);
        }
    }
}

/// Copy each file of `copy`. One already there stays as it is, and the copy
/// is refused, unless it is to `replace` those. An included file that is
/// there with the same text stays as it is. A copy that fails part way takes
/// back what it wrote. Returns the files written.
#[cfg(not(target_arch = "wasm32"))]
fn copy_into_project(copy: &VerilogACopy, replace: bool) -> Result<WrittenCopy, String> {
    let mut written = WrittenCopy::default();
    if copy.isolated && !(replace && copy.destination.is_dir()) {
        std::fs::create_dir(&copy.destination)
            .map_err(|error| format!("{} could not be created: {error}", copy.project))?;
        written.private_folder = Some(copy.destination.clone());
    }
    let mut replaced = Vec::new();
    for (name, from, to) in copy.files_to_write() {
        let copied = (|| -> std::io::Result<()> {
            if replace && to.exists() {
                replaced.extend(ReplacedFile::by(to, from)?);
                return Ok(());
            }
            if let Some(folder) = to.parent() {
                std::fs::create_dir_all(folder)?;
            }
            let mut source = std::fs::File::open(from)?;
            let mut target = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(to)?;
            written.files.push(to.clone());
            std::io::copy(&mut source, &mut target).map(|_| ())
        })();
        if let Err(error) = copied {
            written.rollback();
            return Err(format!(
                "{name} could not be copied into {}: {error}",
                copy.project
            ));
        }
    }
    // Every file there was read before the first is written over.
    if let Err(error) = write_replaced_files(&replaced, true) {
        written.rollback();
        return Err(error);
    }
    written.replaced = replaced;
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
    bundle: &mut ProjectSourceBundle,
    copy: Option<&VerilogACopy>,
    replace: bool,
) -> Result<WrittenCopy, String> {
    let Some(folder) = form.folder.as_deref() else {
        return Ok(WrittenCopy::default());
    };
    let project_folder = model.workspace.content.project.data_root();
    let base = copy.map_or(folder, |plan| plan.destination.as_path());
    // The copy's main file can have a name of its own there.
    let target = copy
        .and_then(|plan| plan.files.first())
        .map_or_else(|| base.join(&form.file_name), |(_, _, to)| to.clone());
    let written = copy
        .map(|copy| copy_into_project(copy, replace))
        .transpose()?
        .unwrap_or_default();
    let result =
        crate::state::workspace::store_include_folders_from(bundle, &target, project_folder)
            .and_then(|()| {
                crate::state::workspace::keep_bundle_in_file(bundle, Some(&target), project_folder)
            })
            .and_then(|_| {
                // A file may have changed while the form was open. A copy can
                // also encounter a different, higher-priority header.
                let mut current = bundle
                    .files()
                    .iter()
                    .filter(|f| !bundle.is_build_profile(f.logical_path()))
                    .map(|f| (f.logical_path().to_lowercase(), f.content()))
                    .collect::<std::collections::BTreeMap<_, _>>();
                let same = Some(bundle.root().content())
                    == form.files.get(&form.file_name).map(String::as_str)
                    && form
                        .closure
                        .files
                        .iter()
                        .filter(|file| file.include == ImportedInclude::Found)
                        .all(|file| {
                            let logical = if form.from_folders.contains(&file.path) {
                                file.path.clone()
                            } else {
                                rspice_design::project_sources::disk_logical_path(
                                    &base.join(&file.path).to_string_lossy(),
                                )
                                .unwrap_or_default()
                            };
                            current.remove(&logical.to_lowercase()).is_some_and(|text| {
                                form.files
                                    .get(&file.path)
                                    .is_some_and(|expected| text == expected)
                            })
                        })
                    && current.is_empty();
                if !same {
                    return Err(format!(
                        "The files for {} changed. Read the modules again before creating cells.",
                        form.file_name
                    ));
                }
                Ok(())
            });
    if let Err(error) = result {
        written.rollback();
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
    clash: Option<&str>,
) -> Option<String> {
    if form.survey_pending {
        return form.error.clone();
    }
    let missing = form.closure.missing().collect::<Vec<_>>();
    match (missing.as_slice(), &form.closure.modules) {
        ([], Err(reason)) => Some(messages.format(
            MessageId::VerilogAImportRefused,
            &[("file_name", &form.file_name), ("reason", reason)],
        )),
        ([], Ok(_)) if libraries.is_empty() => {
            Some(messages.text(MessageId::VerilogAImportNoLibrary))
        }
        ([], Ok(modules)) if modules.is_empty() => {
            Some(messages.text(MessageId::VerilogABuildSettingsNoModules))
        }
        ([], Ok(_)) if form.chosen.is_empty() => {
            Some(messages.text(MessageId::VerilogAImportNoModuleChosen))
        }
        ([], Ok(_)) => clash
            .filter(|_| form.copy)
            .map(|file| messages.format(MessageId::VerilogAImportCopyClash, &[("file", file)]))
            .or_else(|| form.error.clone()),
        ([file], _) => Some(match form.unreadable.get(&file.path) {
            Some(why) => messages.format(
                MessageId::VerilogAImportUnreadable,
                &[
                    ("file", &file.path),
                    ("including", included_by(file)),
                    ("why", why),
                ],
            ),
            None => messages.format(
                MessageId::VerilogAImportMissingOne,
                &[("file", &file.path), ("including", included_by(file))],
            ),
        }),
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

/// The library choice's id.
const LIBRARY_ID: &str = "workbench.veriloga-import.library";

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
fn copy_hint(
    messages: &MessageCatalog,
    form: &VerilogAImportFormState,
    copy: &VerilogACopy,
) -> String {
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

/// Planning can walk the library and probe a large tree on disk. Do that
/// once per relevant change. The commit still checks the live files and
/// library, even if they changed while the dialog was open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportDestinations {
    catalog: u64,
    project_folder: Option<PathBuf>,
    path: String,
    copy_hint: Option<String>,
    copy_destination: Option<PathBuf>,
    clash: Option<String>,
    changes: Vec<(String, String, bool)>,
}

impl ImportDestinations {
    fn read(model: &Model, form: &VerilogAImportFormState, messages: &MessageCatalog) -> Self {
        let project = model.workspace.content.project.data_root();
        let copy = offered_copy(model, form);
        let changes = planned_cells(model, form)
            .into_iter()
            .filter(|(module, view, new)| !new || view.cell != module.name)
            .map(|(module, view, new)| (module.name, view.display_path(), new))
            .collect();
        Self {
            catalog: model.library_manager.catalog().stamp(),
            project_folder: project.map(Path::to_path_buf),
            path: shown_path(form, project),
            copy_hint: copy.as_ref().map(|plan| copy_hint(messages, form, plan)),
            copy_destination: copy.as_ref().map(|plan| plan.destination.clone()),
            clash: copy
                .as_ref()
                .and_then(|plan| plan.clash(&[]))
                .map(str::to_owned),
            changes,
        }
    }

    fn show_changes(&self, rows: &mut FormRows<'_>, messages: &MessageCatalog) {
        if self.changes.is_empty() {
            return;
        }
        let module = messages.text(MessageId::VerilogAImportModule);
        let to = messages.text(MessageId::VerilogAImportDestination);
        let add = messages.text(MessageId::VerilogAImportAddView);
        let create = messages.text(MessageId::VerilogAImportNewCell);
        let changes = self
            .changes
            .iter()
            .map(|(name, dest, new)| {
                let action = if *new { &create } else { &add };
                vec![name.clone(), format!("{action} · {dest}")]
            })
            .collect::<Vec<_>>();
        rows.table(
            &[
                TableColumn {
                    header: &module,
                    mono: true,
                },
                TableColumn {
                    header: &to,
                    mono: false,
                },
            ],
            &changes,
        );
    }
}

/// Absolute search roots have a logical spelling in the bundle. Show the
/// original drive and directory here so the user can find the file on disk.
fn external_header(form: &VerilogAImportFormState, path: &str) -> String {
    let profile = form
        .preview_preprocessing
        .as_ref()
        .unwrap_or(&form.preprocessing);
    profile
        .include_paths
        .iter()
        .find_map(|root| {
            let prefix = rspice_design::project_sources::disk_logical_path(root)?;
            let relative = Path::new(path).strip_prefix(&prefix).ok()?;
            Some(Path::new(root).join(relative).display().to_string())
        })
        .unwrap_or_else(|| path.to_owned())
}

/// The files the includes were found in and where each stands. A missing one
/// already has its Locate row.
fn included_files(
    form: &VerilogAImportFormState,
    linked: bool,
    messages: &MessageCatalog,
) -> Vec<(String, String)> {
    form.closure
        .files
        .iter()
        .filter_map(|file| {
            let (status, path) = match file.include {
                ImportedInclude::Missing { .. } => return None,
                ImportedInclude::BuiltIn => (MessageId::VerilogAImportBuiltIn, file.path.clone()),
                ImportedInclude::Found if form.from_folders.contains(&file.path) => (
                    MessageId::VerilogAImportExternal,
                    external_header(form, &file.path),
                ),
                ImportedInclude::Found if linked => {
                    let absolute = form
                        .folder
                        .as_ref()?
                        .join(Path::new(&file.path).components().collect::<PathBuf>());
                    (
                        MessageId::VerilogAImportExternal,
                        absolute.display().to_string(),
                    )
                }
                ImportedInclude::Found => (MessageId::VerilogAImportBundled, file.path.clone()),
            };
            Some((path, messages.text(status)))
        })
        .collect()
}

/// The included files under the form, edge to edge.
fn included_table(ui: &mut egui::Ui, files: &[(String, String)], messages: &MessageCatalog) {
    if files.is_empty() {
        return;
    }
    let edge = DIALOG_BODY_INSET - CELL_PAD;
    let location = messages.text(MessageId::VerilogAImportLocation);
    let places: Vec<Cell> = files.iter().map(|(_, place)| Cell::text(place)).collect();
    let columns = [
        Column::reading(
            messages.text(MessageId::VerilogAImportIncludedFile),
            INCLUDED_FILE_MIN_W + edge,
        ),
        Column::words(
            &location,
            fitted_standard_width(ui, &location, places.iter()) + edge,
        ),
    ];
    DataTable::new("veriloga-import-included", &columns, files.len())
        .standard_rows()
        .edge_inset(DIALOG_BODY_INSET)
        .show(ui, |row| {
            let Some((path, place)) = files.get(row) else {
                return Vec::new();
            };
            vec![Cell::path(path), Cell::text(place).secondary()]
        });
}

/// The least width of the included files' paths.
const INCLUDED_FILE_MIN_W: f32 = 220.0;
const FILTER_THRESHOLD: usize = 8;

/// A lone module is normally chosen on arrival. A user may have explicitly
/// deselected it before changing a macro hid the others. Offer it again
/// without silently reversing their choice.
fn show_module_choices(modules: &[DeclaredModule], chosen: &[String]) -> bool {
    modules.len() > 1 || (modules.len() == 1 && chosen.is_empty())
}

fn module_choices(
    rows: &mut FormRows<'_>,
    modules: &[DeclaredModule],
    chosen: &[String],
    filter: &mut String,
    messages: &MessageCatalog,
) -> Option<Vec<String>> {
    if !show_module_choices(modules, chosen) {
        return None;
    }
    let label = messages.text(MessageId::VerilogAImportModules);
    let searchable = modules.len() > FILTER_THRESHOLD;
    let bulk = if searchable {
        rows.filter_actions(
            &label,
            egui::Id::new("veriloga-import-filter"),
            filter,
            &messages.text(MessageId::VerilogAImportFilterModules),
            &messages.text(MessageId::VerilogAImportSelectAll),
            &messages.text(MessageId::VerilogAImportSelectNone),
        )
    } else {
        None
    };
    let needle = if searchable {
        filter.trim().to_ascii_lowercase()
    } else {
        String::new()
    };
    let selected = chosen.iter().collect::<BTreeSet<_>>();
    let mut states = modules
        .iter()
        .map(|module| selected.contains(&module.name))
        .collect::<Vec<_>>();
    let mut matching = modules
        .iter()
        .zip(&mut states)
        .filter(|(module, _)| {
            needle.is_empty() || module.name.to_ascii_lowercase().contains(&needle)
        })
        .map(|(module, on)| (module.name.as_str(), on))
        .collect::<Vec<_>>();
    if let Some(select) = bulk {
        for (_, on) in &mut matching {
            **on = select;
        }
    }
    let changed = if matching.is_empty() {
        rows.derived(&messages.text(MessageId::VerilogAImportNoMatch));
        false
    } else {
        rows.checks(if searchable { "" } else { &label }, &mut matching)
    };
    if searchable {
        let visible = matching.iter().filter(|(_, on)| **on).count();
        let total = states.iter().filter(|on| **on).count();
        let mut count = messages.format(
            MessageId::VerilogAImportSelected,
            &[
                ("selected", &total.to_string()),
                ("total", &modules.len().to_string()),
            ],
        );
        if total > visible {
            count.push_str(" · ");
            count.push_str(&messages.format(
                MessageId::VerilogAImportHiddenSelections,
                &[("count", &(total - visible).to_string())],
            ));
        }
        rows.derived(&count);
    }
    (changed || bulk.is_some()).then(|| {
        modules
            .iter()
            .zip(states)
            .filter(|(_, on)| *on)
            .map(|(module, _)| module.name.clone())
            .collect()
    })
}

/// Allow a burst of typing to settle before walking include directories.
/// The optional manual refresh bypasses the delay, and commits draft text.
const PREVIEW_DELAY: Duration = Duration::from_millis(350);

fn refresh_due(
    ctx: &Context,
    form: &mut VerilogAImportFormState,
    messages: &MessageCatalog,
    now: Duration,
) {
    let Some(due) = form.survey_due else { return };
    if due > now {
        ctx.request_repaint_after(due - now);
    } else if let Err(reason) = form.preview_modules(messages) {
        form.error = Some(reason);
    }
}

/// Draw Import Verilog-A/AMS while it is open, over the Verilog-A views'
/// state, the model and the reader's messages. Returns whether the reader
/// asked to import a plan that is ready.
///
/// Its rows name the file and, for a file outside the project folder,
/// whether it is copied in; the library its cells are made in; which
/// modules become cells; each include not yet found, with Locate… at its
/// end; and what the preprocessor reads the file with. The files the
/// includes were found in are a table under them.
pub(in crate::workbench) fn render_veriloga_import_dialog(
    veriloga: &mut VerilogAWorkbenchState,
    model: &Model,
    messages: &MessageCatalog,
    ctx: &Context,
) -> bool {
    let Some(form) = veriloga.import_form.as_mut() else {
        return false;
    };
    let now = Duration::from_secs_f64(ctx.input(|input| input.time).max(0.0));
    refresh_due(ctx, form, messages, now);
    let libraries = writable_libraries(&model.library_manager);
    let project_folder = model.workspace.content.project.data_root();
    if form.destination_preview.as_ref().is_none_or(|preview| {
        preview.catalog != model.library_manager.catalog().stamp()
            || preview.project_folder.as_deref() != project_folder
    }) {
        form.destination_preview = Some(ImportDestinations::read(model, form, messages));
    }
    let Some(preview) = &form.destination_preview else {
        return false;
    };
    let refusal = import_refusal(*messages, form, &libraries, preview.clash.as_deref());
    let ready = refusal.is_none() && !form.survey_pending;
    let title = messages.text(MessageId::VerilogAImportTitle);
    let primary = messages.text(MessageId::VerilogAImportPrimary);
    let description = messages.text(MessageId::VerilogAImportDescription);
    let file_label = messages.text(MessageId::VerilogAImportFile);
    let copy_label = messages.text(MessageId::VerilogAImportCopy);
    let library_label = messages.text(MessageId::VerilogAImportLibrary);
    let modules_label = messages.text(MessageId::VerilogAImportModules);
    let not_found_label = messages.text(MessageId::VerilogAImportNotFound);
    let locate = messages.text(MessageId::VerilogAImportLocate);
    let source_root = messages.text(MessageId::VerilogAImportSourceRoot);
    let survey = messages.text(MessageId::VerilogAImportSurvey);
    let includes = messages.text(MessageId::VerilogABuildSettingsIncludePaths);
    let defines = messages.text(MessageId::VerilogABuildSettingsDefines);
    let undefines = messages.text(MessageId::VerilogABuildSettingsUndefines);
    let mut filter = form.module_filter.clone();
    let mut preprocessing = form.preprocessing.clone();
    let mut edited = false;
    let mut folder = None;
    let mut selected_root = None;
    let mut copy_on = form.copy;
    let mut picked = None;
    let mut locate_path = None;
    let mut chosen = None;
    let labels = [
        file_label.as_str(),
        library_label.as_str(),
        modules_label.as_str(),
        not_found_label.as_str(),
        source_root.as_str(),
        includes.as_str(),
        defines.as_str(),
        undefines.as_str(),
    ];
    let pending = messages.text(if form.survey_due.is_some() {
        MessageId::VerilogAImportRefreshing
    } else {
        MessageId::VerilogAImportPending
    });
    let invalid_field = form.survey_pending && preprocessing.has_invalid_entry(messages);
    let refreshing = form.survey_due.is_some() && !invalid_field;
    let dialog = CommandForm::new(&title, &primary)
        .describe(&description)
        .fit_labels(ctx, &labels)
        .primary_enabled(ready)
        .status(match refusal.as_deref() {
            _ if invalid_field => Ok(None),
            Some(reason) => Err(reason),
            None if form.survey_pending && !refreshing => Ok(Some(&pending)),
            None => Ok(None),
        });
    // Reading again by hand is for what no pause in typing starts.
    let stalled = form.survey_pending && form.survey_due.is_none();
    let dialog = if stalled || form.error.is_some() || preview.clash.is_some() {
        dialog.secondary(&survey).secondary_enabled(!invalid_field)
    } else {
        dialog
    };
    let linked = form.folder.is_some()
        && !model.library_manager.is_referenced(&form.library)
        && (project_folder.is_none() || (preview.copy_hint.is_some() && !copy_on));
    let included = included_files(form, linked, messages);
    let rows = |rows: &mut FormRows<'_>| {
        if form.root_choices.len() > 1 {
            selected_root = rows.select(
                &file_label,
                "veriloga-import-root",
                &form.file_name,
                &form.root_choices,
            );
            edited |= selected_root.is_some();
        } else {
            rows.value_mono(&file_label, &preview.path);
        }
        if let Some(hint) = preview.copy_hint.as_deref() {
            rows.check_with_hint("", &copy_label, &mut copy_on, hint);
        }
        if libraries.is_empty() {
            rows.value(&library_label, &form.library);
        } else {
            picked = rows.select(&library_label, LIBRARY_ID, &form.library, &libraries);
        }
        rows.group_enabled(!form.survey_pending && !edited, |rows| {
            if let Ok(modules) = &form.closure.modules {
                chosen = module_choices(rows, modules, &form.chosen, &mut filter, messages);
            }
            if chosen.is_none() && picked.is_none() {
                preview.show_changes(rows, messages);
            }
            for (index, file) in form.closure.missing().enumerate() {
                let label = if index == 0 { &not_found_label } else { "" };
                if rows.value_action(label, &file.path, &locate) {
                    locate_path = Some(file.path.clone());
                }
            }
        });
        if let Some(base) = &form.folder {
            let options = form
                .source_folders()
                .into_iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>();
            if let Some(index) = rows.select(
                &source_root,
                "veriloga-import-source-folder",
                &base.display().to_string(),
                &options,
            ) {
                folder = options.get(index).map(std::path::PathBuf::from);
                edited |= folder.as_ref() != Some(base);
            }
        }
        edited |= preprocessing.render(rows, messages, form.missing_folder.as_deref());
        None
    };
    let choice = dialog.show_over(ctx, rows, |ui| {
        ui.add_enabled_ui(!form.survey_pending, |ui| {
            included_table(ui, &included, messages);
        });
    });
    form.module_filter = filter;
    if edited {
        form.preprocessing = preprocessing;
        if let Some(index) = selected_root {
            form.select_root(index);
        }
        if let Some(folder) = folder {
            form.select_source_folder(folder);
        }
        form.survey_pending = true;
        form.survey_due = Some(now + PREVIEW_DELAY);
        form.error = None;
        form.missing_folder = None;
        ctx.request_repaint_after(PREVIEW_DELAY);
    }
    if let Some(index) = picked
        && let Some(library) = libraries.get(index)
    {
        form.library = library.clone();
        form.destination_preview = None;
        if !form.survey_pending {
            form.error = None;
        }
    }
    if let Some(chosen) = chosen {
        form.chosen = chosen;
        form.destination_preview = None;
        form.error = None;
    }
    if copy_on != form.copy {
        form.copy = copy_on;
        if !form.survey_pending {
            form.error = None;
        }
    }
    if choice == DialogChoice::Secondary
        && let Err(error) = form.resurvey(messages)
    {
        form.error = Some(error);
    }
    if let Some(path) = locate_path {
        request_veriloga_import_locate(veriloga, &path);
    }
    match choice {
        DialogChoice::Primary if ready && !edited => true,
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
    publish_import(model, veriloga, WhenTaken::Skip, &[])
}

/// Why `copy` cannot take the places of the files it meets in the project
/// folder, when it cannot: one is not among those the reader was `told_of`,
/// or a source holds a change of it that is not saved.
fn replacing_refusal(model: &Model, copy: &VerilogACopy, told_of: &[PathBuf]) -> Option<String> {
    let mut over = copy.written_over();
    if let Some((name, _, _)) = over.find(|(_, _, to)| !told_of.contains(to)) {
        return Some(format!(
            "The project folder has another {name} now, and nothing is written over it. Add the \
             file again to choose what becomes of the two."
        ));
    }
    let unsaved = model.unsaved_source_file(copy.written_over().map(|(_, _, to)| to.as_path()))?;
    let name = unsaved.file_name().unwrap_or(unsaved.as_os_str());
    Some(format!(
        "{} has changes on the Code page that are not saved, so it was not replaced.",
        name.display()
    ))
}

/// [`publish_veriloga_import`], where `when_taken` says what becomes of a copy
/// that meets another file of its name, and the reader was `told_of` the
/// files it takes the places of.
fn publish_import(
    model: &mut Model,
    veriloga: &mut VerilogAWorkbenchState,
    when_taken: WhenTaken,
    told_of: &[PathBuf],
) -> Result<ImportedVerilogACells, String> {
    let form = veriloga
        .import_form
        .clone()
        .ok_or_else(|| "No HDL import is open.".to_owned())?;
    if form.project_id != model.workspace.content.project.id() {
        return Err("The active project changed while the import was open.".to_owned());
    }
    if form.survey_pending {
        return Err("Read the modules with the current settings before creating cells.".to_owned());
    }
    if let Some(missing) = form.closure.missing().next() {
        return Err(format!("{} is missing.", missing.path));
    }
    if let Err(reason) = &form.closure.modules {
        return Err(format!("{} cannot be read: {reason}", form.file_name));
    }
    let copy = offered_copy(model, &form).filter(|_| form.copy);
    // A project header can appear or disappear while the dialog is open.
    // Imports without a preview use the live plan directly.
    if form.copy
        && let Some(preview) = &form.destination_preview
        && preview.copy_destination.as_ref() != copy.as_ref().map(|plan| &plan.destination)
    {
        return Err(format!(
            "The files for {} changed. Read the modules again before creating cells.",
            form.file_name
        ));
    }
    let copy = match when_taken {
        WhenTaken::KeepBoth => copy.map(|plan| plan.kept_beside(&[])),
        WhenTaken::Skip | WhenTaken::Replace => copy,
    };
    let met = copy.as_ref().and_then(|plan| plan.clash(&[]));
    let replacing = when_taken == WhenTaken::Replace && met.is_some();
    match met {
        Some(_) if replacing => {
            let refusal = |plan| replacing_refusal(model, plan, told_of);
            if let Some(refusal) = copy.as_ref().and_then(refusal) {
                return Err(refusal);
            }
        }
        Some(file) => {
            return Err(format!(
                "The project folder already has {file}, and nothing is written over it."
            ));
        }
        None => {}
    }
    if !writable_libraries(&model.library_manager).contains(&form.library) {
        return Err(format!("Library '{}' cannot be written.", form.library));
    }
    let plan = planned_cells(model, &form);
    let Some((_, first, first_is_new)) = plan.first().cloned() else {
        return Err(format!("{} declares no module.", form.file_name));
    };

    // One source for every module: the first cell's view owns it, and
    // each other cell's view shares it, so an edit made through any of
    // them is the source all of them compile.
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    let mut bundle = import_bundle(&form, ProjectSourceOwner::cell_view(first.clone()))?;
    // A syntactically valid module may use a net type, package or other
    // feature the RNM compiler cannot elaborate. Check every selected top
    // before the first copy or library mutation, using the run compiler.
    if form.unit_profile.is_some()
        || crate::state::ViewType::of_hdl_root(&form.file_name)
            == Some(crate::state::ViewType::SystemVerilog)
    {
        for (module, _, _) in &plan {
            rspice_simulation::project_veriloga::receipt::compile_project_bundle_receipt(
                form.project_id,
                &bundle,
                Some(&module.name),
            )
            .map_err(|errors| {
                errors.first().map_or_else(
                    || {
                        format!(
                            "SystemVerilog module {} could not be compiled.",
                            module.name
                        )
                    },
                    |error| {
                        systemverilog_message(
                            error.source_path.as_deref().unwrap_or(&form.file_name),
                            error.line,
                            &error.message,
                        )
                    },
                )
            })?;
        }
    }
    // A file read from this computer stays a file: the source is read from
    // it, and saved to it. A library in a folder of its own keeps the text
    // in its own files instead, which its other readers have too.
    #[cfg(not(target_arch = "wasm32"))]
    let written = keep_in_file(model, &form, &mut bundle, copy.as_ref(), replacing)?;
    #[cfg(not(target_arch = "wasm32"))]
    if replacing {
        return publish_over(model, veriloga, &form, bundle, written);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if model.library_manager.is_referenced(&form.library)
        && let Err(error) = bundle.keep_as_text()
    {
        written.rollback();
        return Err(error.to_string());
    }
    let bundle_id = bundle.id();
    if let Err(error) = model.publish_veriloga_cells(&plan, first_is_new, bundle, None) {
        #[cfg(not(target_arch = "wasm32"))]
        written.rollback();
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
    // A copy kept beside another file has a name of its own.
    let copied = copy
        .as_ref()
        .and_then(|plan| plan.files.first()?.2.file_name())
        .map(|name| name.to_string_lossy())
        .filter(|name| *name != form.file_name)
        .map(|name| format!(", copied as {name},"))
        .unwrap_or_default();
    Ok(ImportedVerilogACells {
        first,
        record: format!("Imported {}{copied} as {created}.", form.file_name),
    })
}

/// Make the project read the files the copy `written` took the places of:
/// `bundle`, read from the copy, becomes a source of the project, unless one
/// is kept in that file already. The cells of that one read the new text, and
/// each module that none of them selects gets a cell.
#[cfg(not(target_arch = "wasm32"))]
fn publish_over(
    model: &mut Model,
    veriloga: &mut VerilogAWorkbenchState,
    form: &VerilogAImportFormState,
    bundle: ProjectSourceBundle,
    written: WrittenCopy,
) -> Result<ImportedVerilogACells, String> {
    use crate::workbench::documents::source_editing::VerilogAModuleKey;
    let kept = bundle
        .file_path(model.workspace.content.project.data_root())
        .map(|root| model.sources_kept_in(&root))
        .unwrap_or_default();
    let read = model.modules_of_sources(&kept);
    let mut modules = form.chosen_modules();
    modules.retain(|module| {
        !read
            .iter()
            .any(|(_, selected)| selected.as_deref() == Some(module.name.as_str()))
    });
    let plan = model.plan_veriloga_cells(&form.library, &form.file_name, &modules);
    let names = written
        .replaced
        .iter()
        .filter_map(|file| file.path().file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" and ");
    let published = match model.publish_replaced_source(&plan, bundle, written.replaced.clone()) {
        Ok(published) => published,
        Err(error) => {
            written.rollback();
            return Err(error);
        }
    };
    for source in published.changed {
        veriloga.source_changed(source);
    }
    let made = plan
        .iter()
        .map(|(module, reference, _)| (reference.clone(), Some(module.name.clone())))
        .collect::<Vec<_>>();
    for (reference, module) in read.iter().chain(&made) {
        veriloga.compiles.ask(
            reference.clone(),
            VerilogAModuleKey {
                bundle_id: published.source,
                module: module.clone(),
            },
        );
    }
    close_veriloga_import_form(veriloga);
    let paths = |cells: &[(CellViewRef, Option<String>)]| {
        let paths = cells.iter().map(|(reference, _)| reference.display_path());
        paths.collect::<Vec<_>>().join(", ")
    };
    let mut record = Vec::new();
    if !names.is_empty() {
        record.push(format!("Replaced {names} in the project folder."));
    }
    if !made.is_empty() {
        record.push(format!("Imported {} as {}.", form.file_name, paths(&made)));
    }
    Ok(ImportedVerilogACells {
        first: made
            .first()
            .or(read.first())
            .map(|(reference, _)| reference.clone())
            .ok_or_else(|| format!("{} declares no module.", form.file_name))?,
        record: record.join(" "),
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
            form.copy = file.copy;
        }
        publish_import(model, veriloga, file.when_taken, &file.told_of)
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
    let contents = crate::workbench::documents::source_editing::source_text(&name, &bytes)?;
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
    const DOUBLER: &str = "package p; nettype real rnet; endpackage\nmodule doubler(x, y); import p::*; input rnet x; output rnet y; assign y = 2.0 * x; endmodule\n";

    #[test]
    fn a_debounced_macro_edit_keeps_the_remaining_unchecked_module_selectable() {
        use rspice_simulation::project_veriloga::build_profile::resolve_veriloga_build_profile;
        let mut h = harness();
        let editor = &mut h.state.source_editing.veriloga;
        let text = "module amplifier(p,n); inout p,n; electrical p,n; analog I(p,n) <+ V(p,n); endmodule\n`ifndef HIDE_SENSOR\nmodule sensor(p,n); inout p,n; electrical p,n; analog I(p,n) <+ 0.5 * V(p,n); endmodule\n`endif\n";
        import_dropped_veriloga_sources(
            &h.model,
            editor,
            vec![PickedSource {
                name: "amplifier.va".into(),
                contents: text.into(),
                folder: None,
            }],
        )
        .unwrap();
        let messages = MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates);
        let ctx = Context::default();
        let form = editor.import_form.as_mut().unwrap();
        assert_eq!(form.chosen, ["amplifier", "sensor"]);
        form.chosen = vec!["sensor".into()];
        form.preprocessing.define_draft = "HIDE_SENSOR=1".into();
        form.survey_pending = true;
        form.survey_due = Some(PREVIEW_DELAY);
        refresh_due(&ctx, form, &messages, Duration::ZERO);
        assert_eq!(form.chosen, ["sensor"]);
        assert!(publish_veriloga_import(&mut h.model, editor).is_err());

        let form = editor.import_form.as_mut().unwrap();
        refresh_due(&ctx, form, &messages, PREVIEW_DELAY);
        assert!(!form.survey_pending);
        assert_eq!(form.survey_due, None);
        assert_eq!(form.preprocessing.define_draft, "HIDE_SENSOR=1");
        let modules = form.closure.modules.as_ref().unwrap();
        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].name, "amplifier");
        assert!(form.chosen.is_empty());
        assert!(show_module_choices(modules, &form.chosen));

        form.chosen.push("amplifier".into());
        let first = publish_veriloga_import(&mut h.model, editor).unwrap().first;
        let bundle = h
            .model
            .workspace
            .content
            .project_sources
            .bundle_for_owner(&ProjectSourceOwner::cell_view(first))
            .unwrap();
        let profile = resolve_veriloga_build_profile(bundle).unwrap().profile;
        assert_eq!(profile.preprocessor.defines["HIDE_SENSOR"], "1");
    }

    #[test]
    fn invalid_draft_keeps_the_entire_edit_and_blocks_a_stale_import() {
        let mut h = harness();
        let editor = &mut h.state.source_editing.veriloga;
        import_dropped_veriloga_sources(
            &h.model,
            editor,
            vec![PickedSource {
                name: "count.v".into(),
                contents: COUNT.into(),
                folder: None,
            }],
        )
        .unwrap();
        let messages = MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates);
        let form = editor.import_form.as_mut().unwrap();
        form.preprocessing.include_draft = "valid".into();
        form.preprocessing.define_draft = "3invalid=1".into();
        assert!(form.preview_modules(&messages).is_err());
        assert_eq!(form.preprocessing.include_draft, "valid");
        assert!(form.preprocessing.include_paths.is_empty());
        assert!(form.survey_pending);
        assert!(publish_veriloga_import(&mut h.model, editor).is_err());
        let form = editor.import_form.as_mut().unwrap();
        form.preprocessing.define_draft = "VALID=1".into();
        form.resurvey(&messages).unwrap();
        assert_eq!(form.preprocessing.include_paths, ["valid"]);
        assert!(!form.survey_pending);
    }

    /// Browser picks deliver one in-memory file at a time. Locate must add
    /// the package to the same closure, without promoting it to a root.
    #[test]
    fn systemverilog_browser_pick_and_locate_publish_only_the_selected_module() {
        use crate::workbench::code::SourceFeature;
        use crate::workbench::documents::source_editing::complete_veriloga_file_pick;
        let mut h = harness();
        let root = "`include \"types.svh\"\nmodule unused; endmodule\nmodule doubler(x,y); import p::*; input rnet x; output rnet y; assign y=2.0*x; endmodule\n";
        let header = "package p; nettype real rnet; endpackage\n";
        h.state.source_editing.veriloga.import_requested = true;
        complete_veriloga_file_pick(
            &mut SourceFeature::workspace_parts(&mut h.cx()),
            "root.sv",
            root,
        );
        assert_eq!(
            h.state
                .source_editing
                .veriloga
                .import_form
                .as_ref()
                .unwrap()
                .closure
                .missing()
                .next()
                .unwrap()
                .path,
            "types.svh"
        );
        request_veriloga_import_locate(&mut h.state.source_editing.veriloga, "types.svh");
        complete_veriloga_file_pick(
            &mut SourceFeature::workspace_parts(&mut h.cx()),
            "types.svh",
            header,
        );
        let editor = &mut h.state.source_editing.veriloga;
        let form = editor.import_form.as_mut().unwrap();
        assert_eq!(form.chosen, ["unused", "doubler"]);
        form.chosen = vec!["doubler".to_owned()];
        let first = publish_veriloga_import(&mut h.model, editor).unwrap().first;
        assert_eq!(first.view, "systemverilog");
        assert_eq!(first.cell, "doubler");
        assert!(editor.import_form.is_none() && editor.import_queue.is_empty());
        let library = h.model.library_manager.get_library(&first.library).unwrap();
        assert!(library.get_cell("unused").is_none());
        let source = h
            .model
            .workspace
            .content
            .project_sources
            .bundle_for_owner(&ProjectSourceOwner::cell_view(first))
            .unwrap();
        assert_eq!(source.file_content("types.svh"), Some(header));
        assert_eq!(source.root().content(), root);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn ordered_unit_picked_profile_reads_only_active_files_once_inside_its_tree() {
        use rspice_simulation::project_veriloga::build_profile::{
            VerilogABuildProfile, VerilogAUnitRoot,
        };
        let mut h = harness();
        let editor = &mut h.state.source_editing.veriloga;
        let tree = std::env::temp_dir().join(format!("rspice-hdl-unit-{}", uuid::Uuid::new_v4()));
        let base = tree.join("src");
        for dir in [".rspice", "pkg", "rtl", "inc"] {
            std::fs::create_dir_all(base.join(dir)).unwrap();
        }
        let mut profile = VerilogABuildProfile::starter("chip");
        profile.unit_roots = ["pkg/settings.sv", "rtl/top.sv"]
            .map(|path| VerilogAUnitRoot {
                path: path.into(),
                language: None,
            })
            .to_vec();
        profile.include_paths.push("inc".into());
        let manifest = base.join(".rspice/veriloga-build.toml");
        std::fs::write(&manifest, profile.to_toml().unwrap()).unwrap();
        let picked = || vec![read_source(&manifest).unwrap()];
        let settings = base.join("pkg/settings.sv");
        std::fs::write(
            &settings,
            "`define SELECT\npackage settings; localparam int CODE=1; endpackage\n",
        )
        .unwrap();
        let top = base.join("rtl/top.sv");
        let source = "module chip(output wire q); import settings::*;\n\
                      `ifdef SELECT\n`include \"drive.svh\"\n`else\n\
                      `include \"inactive.svh\"\n`endif\nendmodule\n";
        std::fs::write(&top, source).unwrap();
        std::fs::write(base.join("rtl/inactive.svh"), [0xff]).unwrap();
        let active = base.join("inc/drive.svh");
        std::fs::write(&active, "`include \"../../outside.svh\"\n").unwrap();
        std::fs::write(tree.join("outside.svh"), "assign q=CODE;\n").unwrap();
        assert!(import_dropped_veriloga_sources(&h.model, editor, picked()).is_err());
        assert!(editor.import_form.is_none());
        std::fs::write(&active, "assign q=CODE;\n").unwrap();
        import_dropped_veriloga_sources(&h.model, editor, picked()).unwrap();
        close_veriloga_import_form(editor);
        assert!(editor.import_form.is_none());
        assert!(h.model.workspace.content.project_sources.is_empty());
        import_dropped_veriloga_sources(&h.model, editor, picked()).unwrap();
        let form = editor.import_form.as_ref().unwrap();
        assert_eq!(form.chosen, ["chip"], "{:?}", form.closure);
        assert_eq!(form.files.len(), 3);
        assert_eq!(form.files["inc/drive.svh"], "assign q=CODE;\n");
        assert_eq!(form.files["rtl/top.sv"], source);
        // The original directory is absent at publication.
        std::fs::remove_dir_all(&tree).unwrap();
        let first = publish_veriloga_import(&mut h.model, editor).unwrap().first;
        let bundle = h
            .model
            .workspace
            .content
            .project_sources
            .bundle_for_owner(&ProjectSourceOwner::cell_view(first))
            .unwrap();
        assert_eq!(bundle.root().logical_path(), "rtl/top.sv");
        assert_eq!(
            bundle.file_content("inc/drive.svh"),
            Some("assign q=CODE;\n")
        );
    }

    #[test]
    fn ordered_unit_secondary_view_opens_its_declaring_file_until_the_reader_chooses_another() {
        use crate::workbench::documents::source_editing::{
            select_source_document, selected_veriloga_editor_snapshot_in,
        };
        use rspice_simulation::project_veriloga::build_profile::{
            VerilogABuildProfile, VerilogAUnitRoot,
        };
        let mut h = harness();
        h.open_project_session();
        let mut profile = VerilogABuildProfile::starter("counter");
        profile.entry_modules.push("pwm".into());
        profile.unit_roots = ["rtl/counter.sv", "rtl/pwm.sv"]
            .map(|path| VerilogAUnitRoot {
                path: path.into(),
                language: None,
            })
            .to_vec();
        let pwm = "module pwm (\n    input  logic       clk,\n    input  logic       reset,\n    input  logic [7:0] duty,\n    output logic       pulse\n);\n\n    logic [7:0] count;\n\n    always_ff @(posedge clk) begin\n        if (reset)\n            count <= 0;\n        else\n            count <= count + 1;\n    end\n\n    assign pulse = count < duty;\nendmodule\n";
        let picks = [
            ("veriloga-build.toml", profile.to_toml().unwrap()),
            (
                "rtl/counter.sv",
                "module counter(output wire q); assign q=1; endmodule\n".into(),
            ),
            ("rtl/pwm.sv", pwm.into()),
        ]
        .map(|(name, contents)| PickedSource {
            name: name.into(),
            contents,
            folder: None,
        });
        let editor = &mut h.state.source_editing.veriloga;
        import_dropped_veriloga_sources(&h.model, editor, picks.to_vec()).unwrap();
        let plan = planned_cells(&h.model, editor.import_form.as_ref().unwrap());
        assert_eq!(plan.len(), 2);
        let second = plan[1].1.clone();
        let first = publish_veriloga_import(&mut h.model, editor).unwrap().first;
        assert_eq!(first, plan[0].1);
        h.model.workspace.open_view(second, ViewType::SystemVerilog);
        let selected =
            selected_veriloga_editor_snapshot_in(&h.model, &h.state.source_editing).unwrap();
        assert_eq!(selected.active_path(), "rtl/pwm.sv");
        assert_eq!(
            crate::workbench::documents::source_editing::active_bundle_path(
                &h.model,
                &h.state.source_editing
            )
            .as_deref(),
            Some(selected.active_path())
        );
        select_source_document(
            &h.model.workspace,
            &mut h.state.source_editing,
            "rtl/counter.sv",
        )
        .unwrap();
        let selected =
            selected_veriloga_editor_snapshot_in(&h.model, &h.state.source_editing).unwrap();
        assert_eq!(selected.active_path(), "rtl/counter.sv");
        assert_eq!(
            crate::workbench::documents::source_editing::active_bundle_path(
                &h.model,
                &h.state.source_editing
            )
            .as_deref(),
            Some(selected.active_path())
        );
    }

    #[test]
    fn ordered_unit_import_preserves_sibling_headers_entry_owner_and_mode() {
        use rspice_simulation::project_veriloga::build_profile::{
            RootLanguage, VerilogABuildProfile, VerilogAUnitRoot, resolve_veriloga_build_profile,
        };
        use rspice_simulation::project_veriloga::project_bundle_source_closure;

        let mut profile = VerilogABuildProfile::starter("chip");
        profile.unit_roots = ["package/cfg.sv", "ip/child.v", "rtl/top.v"]
            .map(|path| VerilogAUnitRoot {
                path: path.into(),
                language: (path == "rtl/top.v").then_some(RootLanguage::SystemVerilog),
            })
            .to_vec();
        let picked = |folder: &str, name: &str, content: &str| PickedSource {
            folder: Some(Path::new("portable").join(folder)),
            name: name.into(),
            contents: content.into(),
        };
        let top = "module chip(output wire [1:0] q); import cfg::*;\n\
                   child #(.CODE(CODE)) u(.q(q)); endmodule\n";
        // Pick in a different order than compilation. No file exists on disk.
        let picks = vec![
            picked("rtl", "top.v", top),
            picked("package", "defs.svh", "`define INITIAL 2\n"),
            picked("ip", "defs.svh", "`define WIDTH 2\n"),
            picked(
                "package",
                "cfg.sv",
                "`include \"defs.svh\"\npackage cfg; localparam int CODE=`INITIAL; endpackage\n",
            ),
            picked(
                "ip",
                "child.v",
                "`include \"defs.svh\"\nmodule child #(parameter CODE=0)(output [`WIDTH-1:0] q); assign q=CODE; endmodule\n",
            ),
            picked("unused", "defs.svh", "bad source"),
            picked(
                ".rspice",
                "veriloga-build.toml",
                &profile.to_toml().unwrap(),
            ),
        ];
        let mut h = harness();
        let editor = &mut h.state.source_editing.veriloga;
        let mut duplicate = picks.clone();
        duplicate.push(picked("IP", "Defs.svh", "collision"));
        assert!(import_dropped_veriloga_sources(&h.model, editor, duplicate.clone()).is_err());
        assert!(editor.import_form.is_none() && editor.import_queue.is_empty());
        import_dropped_veriloga_sources(&h.model, editor, picks).unwrap();
        // The same collision during a valid preview must leave the selected
        // module and both accepted headers intact for publication below.
        let error = import_dropped_veriloga_sources(&h.model, editor, duplicate).unwrap_err();
        assert!(error.contains("collide"), "{error}");
        assert!(editor.import_queue.is_empty());
        let form = editor.import_form.as_ref().unwrap();
        assert_eq!(form.chosen, ["chip"], "{:?}", form.closure);
        assert_eq!(form.file_name, "rtl/top.v");
        let first = publish_veriloga_import(&mut h.model, editor).unwrap().first;
        assert_eq!(first.view, ViewType::SystemVerilog.display_name());
        let view = h
            .model
            .library_manager
            .get_library(&first.library)
            .unwrap()
            .get_cell(&first.cell)
            .unwrap()
            .get_view(&first.view)
            .unwrap();
        assert_eq!(view.view_type, ViewType::SystemVerilog);
        assert_eq!(view.metadata["veriloga.source"], "rtl/top.v");
        let bundle = h
            .model
            .workspace
            .content
            .project_sources
            .bundle_for_owner(&ProjectSourceOwner::cell_view(first.clone()))
            .unwrap();
        assert_eq!(bundle.root().content(), top);
        assert_eq!(bundle.root().logical_path(), "rtl/top.v");
        assert_eq!(bundle.file_content("unused/defs.svh"), None);
        assert_eq!(
            resolve_veriloga_build_profile(bundle).unwrap().profile,
            profile
        );
        let closure = project_bundle_source_closure(bundle, "chip").unwrap();
        let edges: Vec<_> = closure
            .include_graph
            .iter()
            .map(|e| (e.including_path.as_str(), e.included_path.as_str()))
            .collect();
        assert_eq!(
            edges,
            [
                ("package/cfg.sv", "package/defs.svh"),
                ("ip/child.v", "ip/defs.svh")
            ]
        );
        #[cfg(not(target_arch = "wasm32"))]
        check_header_finding(&mut h, first);
    }

    /// Compile invalid text after import, then follow its finding through the
    /// editor's cross-file problem step. A same-named sibling is not the target.
    #[cfg(not(target_arch = "wasm32"))]
    fn check_header_finding(
        h: &mut crate::workbench::code::tests::SourceHarness,
        view: CellViewRef,
    ) {
        use crate::workbench::documents::source_editing as source;
        use std::time::{Duration, Instant};

        h.model.workspace.open_view(view, ViewType::SystemVerilog);
        let id = h.model.workspace.active_source_bundle().unwrap().id();
        let path = "ip/defs.svh";
        h.model
            .workspace
            .content
            .project_sources
            .replace_bundle_file_content(
                id,
                path,
                "`define WIDTH 2\nmodule broken (output wire = ); endmodule\n".to_owned(),
            )
            .unwrap();
        let ctx = egui::Context::default();
        source::consume_veriloga_compile_request(&h.model, &mut h.state.source_editing, None, &ctx);
        let start = Instant::now();
        while h.state.source_editing.veriloga.compiles.running().is_some() {
            assert!(start.elapsed() < Duration::from_secs(60));
            std::thread::sleep(Duration::from_millis(5));
            source::poll_veriloga_compile(&mut h.model, &mut h.state.source_editing, &mut h.wb);
        }
        let selected = source::selected_veriloga_source_in(&h.model).unwrap();
        let findings = source::veriloga_diagnostics(&h.state.source_editing.veriloga, &selected);
        let diagnostic = &findings.as_slice()[0];
        assert_eq!(diagnostic.source_path.as_deref(), Some(path));
        assert_eq!((diagnostic.line, diagnostic.column), (Some(2), Some(28)));
        source::step_to_problem_in_next_file(
            &ctx,
            &h.model.workspace,
            &mut h.state.source_editing,
            selected.bundle(),
            "rtl/top.v",
            &findings,
            source::ProblemStep::Next,
            h.wb.messages(),
        )
        .unwrap();
        assert!(ctx.memory(|memory| memory.has_focus(source::source_editor_id(id, path))));
        assert!(
            source::select_source_document(
                &h.model.workspace,
                &mut h.state.source_editing,
                "gone/defs.svh"
            )
            .is_none()
        );
        assert_eq!(
            source::active_bundle_path(&h.model, &h.state.source_editing).as_deref(),
            Some(path)
        );
    }

    #[test]
    fn import_profile_resurveys_dropped_systemverilog_and_keeps_only_the_active_header() {
        use rspice_simulation::project_veriloga::build_profile::resolve_veriloga_build_profile;
        let mut h = harness();
        let editor = &mut h.state.source_editing.veriloga;
        let root = "`ifdef USE_PACKAGE\n`ifndef __VAMS_ENABLE__\n`include \"types.svh\"\n`endif\n`else\n`include \"unavailable.svh\"\n`endif\nmodule doubler(x,y); import p::*; input rnet x; output rnet y; assign y=2.0*x; endmodule\n";
        let header = "package p; nettype real rnet; endpackage\n";
        let files = [
            (
                "wrapper.sv",
                "`ifndef USE_PACKAGE\n`include \"device.sv\"\n`endif\n",
            ),
            ("device.sv", root),
            ("active/types.svh", header),
            ("unused/types.svh", "invalid"),
            ("types.svh", "invalid"),
        ];
        import_dropped_veriloga_sources(
            &h.model,
            editor,
            files
                .into_iter()
                .map(|(name, contents)| PickedSource {
                    name: name.into(),
                    contents: contents.into(),
                    folder: None,
                })
                .collect(),
        )
        .unwrap();
        let form = editor.import_form.as_mut().unwrap();
        assert_eq!(form.root_choices, ["wrapper.sv", "device.sv"]);
        assert_eq!(form.file_name, "wrapper.sv");
        assert_eq!(
            form.closure.missing().next().unwrap().path,
            "unavailable.svh"
        );
        form.select_root(1);
        form.preprocessing.include_paths = vec!["active".into(), "unused".into()];
        form.preprocessing.define_draft = "USE_PACKAGE=1".to_owned();
        form.preprocessing.undefine_draft = "__VAMS_ENABLE__".to_owned();
        form.survey_pending = true;
        assert!(publish_veriloga_import(&mut h.model, editor).is_err());
        let form = editor.import_form.as_mut().unwrap();
        form.resurvey(&MessageCatalog::new(
            crate::workbench::UiTextLocale::EnglishUnitedStates,
        ))
        .unwrap();
        assert_eq!(form.chosen, ["doubler"], "{:?}", form.closure);
        let first = publish_veriloga_import(&mut h.model, editor).unwrap().first;
        let bundle = h
            .model
            .workspace
            .content
            .project_sources
            .bundle_for_owner(&ProjectSourceOwner::cell_view(first))
            .unwrap();
        assert_eq!(bundle.file_content("active/types.svh"), Some(header));
        assert_eq!(bundle.root().logical_path(), "device.sv");
        assert_eq!(
            bundle.files().len(),
            2,
            "only the active header and profile"
        );
        let profile = resolve_veriloga_build_profile(bundle).unwrap().profile;
        assert_eq!(profile.include_paths, ["active", "unused"]);
        assert_eq!(profile.preprocessor.defines["USE_PACKAGE"], "1");
        assert_eq!(profile.preprocessor.undefines, ["__VAMS_ENABLE__"]);
        assert_eq!(
            crate::state::workspace::survey_veriloga_bundle(bundle)
                .unwrap()
                .tops[0]
                .name,
            "doubler"
        );
    }

    #[test]
    fn import_profile_distinguishes_disk_folders_and_rejects_ambiguous_virtual_names() {
        let mut h = harness();
        let editor = &mut h.state.source_editing.veriloga;
        let source = |name: &str, module: &str, folder: Option<&str>| PickedSource {
            name: name.into(),
            contents: format!("module {module}; endmodule\n"),
            folder: folder.map(Into::into),
        };
        let conflict = vec![
            source("gain.va", "amp", None),
            source("Gain.va", "other", None),
        ];
        assert!(
            import_dropped_veriloga_sources(&h.model, editor, conflict)
                .unwrap_err()
                .contains("distinct paths")
        );
        assert!(editor.import_form.is_none());
        let distinct = vec![
            source("gain.va", "amp", Some("one")),
            source("gain.va", "other", Some("two")),
        ];
        import_dropped_veriloga_sources(&h.model, editor, distinct).unwrap();
        assert_eq!(editor.import_form.as_ref().unwrap().chosen, ["amp"]);
        assert_eq!(editor.import_queue[0].chosen, ["other"]);
    }

    /// The original project might already contain a different model's
    /// discipline.h. The destination in the hint must keep the preview's
    /// built-in header and leave the existing file alone.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn an_import_keeps_its_builtin_header_beside_an_older_project_copy() {
        let mut h = harness();
        let tree = std::env::temp_dir().join(format!(
            "rspice-hdl-{}",
            h.model.workspace.content.project.id()
        ));
        let project = tree.join("project");
        std::fs::create_dir_all(&project).unwrap();
        h.model
            .workspace
            .content
            .project
            .set_path(project.join("test.rspiceproj"));
        let header = project.join("discipline.h");
        std::fs::write(&header, "vendor header\n").unwrap();
        let source = tree.join("amp.va");
        std::fs::write(
            &source,
            "`include \"discipline.h\"\nmodule amp; endmodule\n",
        )
        .unwrap();
        let editor = &mut h.state.source_editing.veriloga;
        import_dropped_veriloga_sources(&h.model, editor, vec![read_source(&source).unwrap()])
            .unwrap();
        let form = editor.import_form.as_ref().unwrap();
        let messages = MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates);
        let preview = ImportDestinations::read(&h.model, form, &messages);
        assert!(
            preview
                .copy_hint
                .as_deref()
                .unwrap()
                .contains("amp.va.sources")
        );
        let target = project.join("amp.va.sources");
        editor.import_form.as_mut().unwrap().destination_preview = Some(preview);
        let parked = tree.join("parked.h");
        std::fs::rename(&header, &parked).unwrap();
        assert!(publish_veriloga_import(&mut h.model, editor).is_err());
        assert!(!project.join("amp.va").exists() && !target.exists());
        std::fs::rename(&parked, &header).unwrap();
        // Add model files can also publish without ever showing a dialog.
        editor.import_form.as_mut().unwrap().destination_preview = None;
        // A source change after preview still refuses the copy and leaves no
        // new directory to block a second attempt.
        std::fs::write(&source, "module changed; endmodule\n").unwrap();
        assert!(publish_veriloga_import(&mut h.model, editor).is_err());
        assert!(!target.exists());
        let form = editor.import_form.as_mut().unwrap();
        std::fs::write(&source, &form.files["amp.va"]).unwrap();
        let first = publish_veriloga_import(&mut h.model, editor).unwrap().first;
        let bundle = h
            .model
            .workspace
            .content
            .project_sources
            .bundle_for_owner(&ProjectSourceOwner::cell_view(first))
            .unwrap();
        assert_eq!(bundle.file(), Some(Path::new("amp.va.sources/amp.va")));
        assert!(bundle.files().is_empty());
        assert_eq!(std::fs::read_to_string(&header).unwrap(), "vendor header\n");
        std::fs::remove_file(target.join("amp.va")).unwrap();
        std::fs::remove_dir(target).unwrap();
        std::fs::remove_file(header).unwrap();
        std::fs::remove_dir(project).unwrap();
        std::fs::remove_file(source).unwrap();
        std::fs::remove_dir(tree).unwrap();
    }

    /// A library kept in a folder of its own takes the source's text into
    /// its own files: no copy is offered beside the project, none is made,
    /// and the source is bound to no file of this computer.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn an_import_into_a_shared_library_copies_nothing_beside_the_project() {
        let mut h = harness();
        let tree = std::env::temp_dir().join(format!(
            "rspice-hdl-{}",
            h.model.workspace.content.project.id()
        ));
        let project = tree.join("project");
        std::fs::create_dir_all(&project).unwrap();
        h.model
            .workspace
            .content
            .project
            .set_path(project.join("test.rspiceproj"));
        h.model.create_library("shared").unwrap();
        h.model
            .move_library_to_folder("shared", &tree.join("shared"))
            .unwrap();
        let source = tree.join("amp.va");
        std::fs::write(&source, "module amp; endmodule\n").unwrap();
        let editor = &mut h.state.source_editing.veriloga;
        import_dropped_veriloga_sources(&h.model, editor, vec![read_source(&source).unwrap()])
            .unwrap();
        let messages = MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates);
        let form = editor.import_form.as_mut().unwrap();
        assert!(
            ImportDestinations::read(&h.model, form, &messages)
                .copy_hint
                .is_some(),
            "a library of the project is offered the copy"
        );
        form.library = "shared".to_owned();
        assert_eq!(
            ImportDestinations::read(&h.model, form, &messages).copy_hint,
            None
        );
        let first = publish_veriloga_import(&mut h.model, editor).unwrap().first;
        let bundle = h
            .model
            .workspace
            .content
            .project_sources
            .bundle_for_owner(&ProjectSourceOwner::cell_view(first))
            .unwrap();
        assert_eq!(bundle.file(), None);
        assert_eq!(bundle.root().logical_path(), "amp.va");
        assert!(!project.join("amp.va").exists());
        std::fs::remove_dir_all(tree).unwrap();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn import_profile_selects_a_source_tree_and_refuses_changed_disk_content() {
        let tree = std::env::temp_dir().join(format!("rspice-hdl-profile-{}", std::process::id()));
        let models = tree.join("models");
        let common = tree.join("common");
        std::fs::create_dir_all(&models).unwrap();
        std::fs::create_dir_all(&common).unwrap();
        let root = "`include \"../common/gain.vh\"\n`include \"body.vh\"\n";
        let body = "module gain; parameter real g = `GAIN; endmodule\n";
        let header = common.join("gain.vh");
        std::fs::write(&header, "`define GAIN 2\n").unwrap();
        std::fs::write(common.join("body.vh"), body).unwrap();
        std::fs::write(models.join("gain.va"), root).unwrap();
        let mut h = harness();
        let editor = &mut h.state.source_editing.veriloga;
        import_dropped_veriloga_sources(
            &h.model,
            editor,
            vec![read_source(&models.join("gain.va")).unwrap()],
        )
        .unwrap();
        let form = editor.import_form.as_mut().unwrap();
        form.select_source_folder(tree);
        form.preprocessing.include_draft = "../common".to_owned();
        let messages = MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates);
        form.resurvey(&messages).unwrap();
        assert_eq!(form.file_name, "models/gain.va");
        assert_eq!(form.chosen, ["gain"], "{:?}", form.closure);
        std::fs::write(&header, "`define GAIN 3\n").unwrap();
        assert!(
            publish_veriloga_import(&mut h.model, editor)
                .err()
                .unwrap()
                .contains("changed")
        );
        editor
            .import_form
            .as_mut()
            .unwrap()
            .resurvey(&messages)
            .unwrap();
        let first = publish_veriloga_import(&mut h.model, editor).unwrap().first;
        let bundle = h
            .model
            .workspace
            .content
            .project_sources
            .bundle_for_owner(&ProjectSourceOwner::cell_view(first))
            .unwrap();
        assert_eq!(bundle.files().len(), 3);
        assert_eq!(
            crate::state::workspace::survey_veriloga_bundle(bundle)
                .unwrap()
                .tops[0]
                .name,
            "gain"
        );
        for path in [models.join("gain.va"), header, common.join("body.vh")] {
            std::fs::remove_file(path).unwrap();
        }
        std::fs::remove_dir(&common).unwrap();
        std::fs::remove_dir(&models).unwrap();
        std::fs::remove_dir(models.parent().unwrap()).unwrap();
    }

    #[test]
    fn systemverilog_pwm_and_sar_publish_only_the_selected_module_with_its_dependencies() {
        use rspice_app_runs::simulation::veriloga_tests::test_support::{PWM_SV, PWM_SVH, SAR8_SV};

        for (module, source) in [("pwm", PWM_SV), ("sar8", SAR8_SV)] {
            let mut h = harness();
            let editor = &mut h.state.source_editing.veriloga;
            let root = PickedSource {
                name: format!("{module}.sv"),
                contents: source.to_owned(),
                folder: None,
            };
            let mut files = vec![root];
            if module == "pwm" {
                let revision = h.model.library_manager.revision();
                let sources = h.model.workspace.content.project_sources.clone();
                import_dropped_veriloga_sources(&h.model, editor, files.clone()).unwrap();
                let error = publish_veriloga_import(&mut h.model, editor).err().unwrap();
                assert!(error.contains("width.svh"), "{error}");
                assert_eq!(h.model.library_manager.revision(), revision);
                assert_eq!(h.model.workspace.content.project_sources, sources);
                close_veriloga_import_form(editor);
                files.push(PickedSource {
                    name: "width.svh".into(),
                    contents: PWM_SVH.into(),
                    folder: None,
                });
            }
            import_dropped_veriloga_sources(&h.model, editor, files).unwrap();
            let form = editor.import_form.as_mut().unwrap();
            assert!(form.chosen.iter().any(|name| name == module));
            form.chosen = vec![module.to_owned()];
            let first = publish_veriloga_import(&mut h.model, editor).unwrap().first;
            assert_eq!(first.view, "systemverilog");
            assert_eq!(first.cell, module);
            let library = h.model.library_manager.get_library(&first.library).unwrap();
            assert!(library.get_cell("unused").is_none());
            let saved = h
                .model
                .workspace
                .content
                .project_sources
                .bundle_for_owner(&ProjectSourceOwner::cell_view(first))
                .unwrap();
            assert_eq!(saved.root().content(), source);
            if module == "pwm" {
                assert_eq!(saved.file_content("width.svh"), Some(PWM_SVH));
            }
        }
    }

    #[test]
    fn systemverilog_import_retains_typed_register_declarations() {
        for source in [
            "module dff(input logic clk, d, output logic q); always @(posedge clk) q <= d; endmodule",
            "module dff(input logic clk, input var bit d, output bit q); always @(posedge clk) q <= d; endmodule",
        ] {
            let mut h = harness();
            let editor = &mut h.state.source_editing.veriloga;
            import_dropped_veriloga_sources(
                &h.model,
                editor,
                vec![PickedSource {
                    name: "dff.sv".to_owned(),
                    contents: source.to_owned(),
                    folder: None,
                }],
            )
            .unwrap();
            let first = publish_veriloga_import(&mut h.model, editor).unwrap().first;
            assert_eq!(first.view, "systemverilog");
            assert_eq!(first.cell, "dff");
            let saved = h
                .model
                .workspace
                .content
                .project_sources
                .bundle_for_owner(&ProjectSourceOwner::cell_view(first))
                .unwrap();
            assert_eq!(saved.root().content(), source);
        }
    }

    #[test]
    fn systemverilog_refusals_name_the_missing_or_unsupported_input_before_publishing() {
        for (source, reason) in [
            (
                "`include \"missing.svh\"\nmodule bad; endmodule\n",
                "missing.svh",
            ),
            ("module bad;\n  shortreal l;\nendmodule\n", "SV-RNM subset"),
            ("module bad;\n  missing_type x;\nendmodule\n", "nettype"),
        ] {
            let mut h = harness();
            let revision = h.model.library_manager.revision();
            let sources = h.model.workspace.content.project_sources.clone();
            let editor = &mut h.state.source_editing.veriloga;
            import_dropped_veriloga_sources(
                &h.model,
                editor,
                vec![PickedSource {
                    name: "bad.sv".to_owned(),
                    contents: source.to_owned(),
                    folder: None,
                }],
            )
            .unwrap();
            let error = publish_veriloga_import(&mut h.model, editor)
                .err()
                .expect("refused");
            assert!(error.contains(reason), "{error}");
            if !source.contains("missing.svh") {
                assert!(
                    error.contains("bad.sv") && error.contains("line 2"),
                    "{error}"
                );
            }
            assert_eq!(h.model.library_manager.revision(), revision);
            assert_eq!(h.model.workspace.content.project_sources, sources);
        }
    }
    const GAIN: &str = "`include \"disciplines.vams\"\nmodule gain(a, b);\n  inout a, b;\n  electrical a, b;\n  analog I(a, b) <+ V(a, b);\nendmodule\n";
    const LEVEL: &str = "`include \"disciplines.vams\"\nmodule level(a, d);\n  inout a;\n  electrical a;\n  output d;\n  reg d;\n  initial d = 0;\n  analog V(a) <+ 0.5;\nendmodule\n";

    /// File > Import makes each root's cells in the root's own language: a
    /// `.v` file Verilog views, a `.va` file Verilog-A views and a `.vams`
    /// file Verilog-AMS views, each named for its type as New View names it.
    #[test]
    fn an_import_makes_views_of_the_language_its_file_states() {
        let mut harness = harness();
        let dropped = [
            ("count.v", COUNT),
            ("gain.va", GAIN),
            ("level.vams", LEVEL),
            ("doubler.sv", DOUBLER),
        ]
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
            ("doubler", "systemverilog", ViewType::SystemVerilog),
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
