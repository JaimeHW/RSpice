//! Add model file…: the model files an engineer picks or drops, read off the
//! interface thread, listed on one sheet with what each holds, and added to
//! the project's models.
//!
//! The toolbar, the Models menu, the palette and a drop on the Models page or
//! the Design canvas all start the same reading. The sheet opens at once and
//! says how many files are read while the reader works; Cancel stops it.
//!
//! A browser knows no file by its path: its picker, and a drop on its page,
//! hand over the files themselves, and the project always keeps a copy of
//! them. A picked file another one includes comes with that one. A file whose
//! include was not handed over says which one, and Add model folder… hands
//! over a whole folder, whose model files the engineer ticks first.
//!
//! Once read, the files are listed on top, each with what it holds and how
//! the project keeps it, and the selected file's contents below, a band for
//! each kind: its sections, models and subcircuits as lists of names, the
//! files it reads, and every definition a run passes over with its line and
//! why. A model file is copied into the project or linked where it is: a file
//! on its own is copied, a process library that reads other files or has
//! sections is linked, and the engineer can say otherwise. A Verilog-A file
//! says which design library its cells are made in and which cells, and its
//! includes. Add puts every file that can be added into the project.

use crate::diagnostics::display_source_path;
use std::path::{Path, PathBuf};

use egui::{Context, Ui};

use crate::diagnostics::{LogSeverity, LogSource};
use crate::state::model_library::file_reading::{
    HandedModelFiles, ModelFileContents, ModelFileRead, ModelFileReading,
};
use crate::state::model_library::{ModelLibrary, ModelSourceAuthority};
use crate::state::workspace::{DeclaredModule, ImportClosure, ImportedInclude};
use crate::ui::panels::{elide_path_front, elide_text};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::{Cell, Column, DataTable, TableState, TextRun, Tone};
use crate::ui::widgets::{
    CheckState, DIALOG_BODY_INSET, Dialog, DialogChoice, DialogHintTone, DialogSize,
    DialogTransactionTone, PROBLEM_MARK_ADVANCE, PROBLEM_MARK_SIDE, Problem, SegmentedWidth,
    SettingGrid, band_header, paint_problem_mark, segmented, select, setting_value,
};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::publish_model_library_candidate;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::{ImportVerilogAFiles, VerilogAFileToImport};
use crate::workbench::models::ModelsFeature;
#[cfg(target_arch = "wasm32")]
use rspice_app_services::workbench::browser::model_files::ModelFilePick;

/// The tallest the list of files grows before it scrolls: ten files.
const FILE_LIST_HEIGHT: f32 = 10.0 * 28.0;
/// The tallest the list of a folder's model files grows before it scrolls.
const FOLDER_LIST_HEIGHT: f32 = 16.0 * 28.0;
/// The tallest a Verilog-A file's list of includes grows before it scrolls.
const INCLUDE_LIST_HEIGHT: f32 = 8.0 * 28.0;
/// The grid's labels: its label column is as wide as the widest.
const GRID_LABELS: [&str; 4] = ["Location", "Keep", "Library", "Creates"];
/// The least the label column is, so a help line wraps to two lines at most.
const GRID_LABEL_LEAST: f32 = 200.0;
/// Air between two columns of names.
const COLUMN_GAP: f32 = 24.0;
/// Air between a name and the note after it.
const NOTE_GAP: f32 = 6.0;
/// How far a file a read file reads stands in from it.
const INCLUDE_INDENT: f32 = 16.0;

/// The extensions a model file is written under, for the picker: SPICE and
/// Spectre model sources, and Verilog-A. The picker offers every file too.
const MODEL_FILE_EXTENSIONS: &[&str] = &[
    "lib", "sub", "mod", "model", "inc", "scs", "ngspice", "sp", "spi", "spice", "cir", "ckt",
    "txt", "va", "vams",
];

/// The files the picker offers.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const MODEL_FILE: crate::io::file_exchange::FileKind =
    crate::io::file_exchange::FileKind {
        label: "Model file",
        extensions: MODEL_FILE_EXTENSIONS,
        subject: "The model file",
        fallback_name: "model file",
    };

/// What Add model file… keeps between frames: the reading in flight, then
/// the files it read, until the sheet is closed.
#[derive(Debug, Clone, Default)]
pub struct ModelFilesState {
    /// The browser's picker, until it hands the files over, and the project
    /// they were asked for.
    #[cfg(target_arch = "wasm32")]
    picking: Option<(crate::product::ProjectId, ModelFilePick)>,
    /// A folder's files, until the engineer has ticked the ones to add.
    choosing: Option<FolderChoice>,
    /// The files handed over that the sheet lists: one dropped after them
    /// joins them.
    handed: Option<HandedModelFiles>,
    reading: Option<ModelFileReading>,
    read: Option<Vec<ModelFileRead>>,
    /// For each file read, whether the project keeps a copy of it.
    copied: Vec<bool>,
    /// For each Verilog-A file read, the design library its cells are made
    /// in.
    libraries: Vec<String>,
    files: TableState,
    includes: TableState,
}

impl ModelFilesState {
    /// Whether model files are on their way in: the engineer ticks those of
    /// a folder to add, or the sheet is up.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.choosing.is_some() || self.has_sheet()
    }

    /// Whether the sheet is up: files are being read, or wait to be added.
    const fn has_sheet(&self) -> bool {
        self.reading.is_some() || self.read.is_some()
    }

    /// Whether the sheet lists files picked or dropped one by one, which one
    /// dropped now joins.
    #[must_use]
    pub fn takes_dropped_files(&self) -> bool {
        self.has_sheet() && self.handed.is_some()
    }

    /// Whether the files are read and the sheet lists them.
    #[must_use]
    pub const fn is_read(&self) -> bool {
        self.read.is_some()
    }
}

/// The files of a folder, and which of its model files are ticked to add.
#[derive(Debug, Clone)]
struct FolderChoice {
    folder: HandedModelFiles,
    files: Vec<String>,
    ticked: Vec<bool>,
    table: TableState,
}

/// One cell a Verilog-A file's module is made into: the module, the cell it
/// lands in, and whether that cell is new.
struct PlannedCell {
    module: String,
    cell: String,
    new: bool,
}

/// Where the cells of a Verilog-A file land: given the library and the file's
/// name and modules, each module's cell.
type CellPlan<'a> = dyn Fn(&str, &str, &[DeclaredModule]) -> Vec<PlannedCell> + 'a;

impl ModelsFeature {
    /// Add model file…: ask for model files, as many as the engineer picks,
    /// and read them for the sheet. A browser hands them over once its own
    /// file picker closes.
    pub(in crate::workbench) fn add_model_files(cx: &mut Cx<'_, ModelsFeature>) {
        #[cfg(target_arch = "wasm32")]
        Self::pick_in_browser(cx, || ModelFilePick::files(MODEL_FILE_EXTENSIONS));
        #[cfg(not(target_arch = "wasm32"))]
        {
            let paths = crate::io::file_exchange::pick_source_paths(MODEL_FILE);
            Self::read_model_files(cx, paths);
        }
    }

    /// Add model folder…, which a browser offers: its picker hands over every
    /// file of a folder.
    #[cfg(target_arch = "wasm32")]
    pub(in crate::workbench) fn add_model_folder(cx: &mut Cx<'_, ModelsFeature>) {
        Self::pick_in_browser(cx, ModelFilePick::folder);
    }

    /// Read `paths` for the sheet, off the interface thread: picked, or
    /// dropped on the Models page or the Design canvas. A path with no file
    /// is said at once and not read.
    pub fn read_model_files(cx: &mut Cx<'_, ModelsFeature>, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        if Self::cannot_add(cx) {
            return;
        }
        let (paths, missing): (Vec<_>, Vec<_>) = paths.into_iter().partition(|path| path.is_file());
        for path in missing {
            cx.model.report_warning(
                "Model file not added",
                format!(
                    "{} was not added: there is no file there.",
                    file_name(&path)
                ),
            );
        }
        if paths.is_empty() {
            return;
        }
        cx.state.model_files.handed = None;
        let reading = ModelFileReading::start(paths, cx.model.model_library_manager.clone(), || {});
        Self::list_once_read(cx, reading);
    }

    /// Read the files handed over for the sheet, as a browser's picker and a
    /// drop that names no path hand them over. One dropped while the sheet
    /// lists others so joins them, so an include left out can follow. Of a
    /// folder's model files the engineer ticks the ones to add, unless it
    /// holds one alone.
    pub fn add_handed_files(cx: &mut Cx<'_, ModelsFeature>, handed: HandedModelFiles) {
        if handed.is_folder() {
            if !Self::cannot_add(cx) {
                Self::add_folder(cx, handed);
            }
            return;
        }
        let state = &mut cx.state.model_files;
        let held = if state.takes_dropped_files() {
            state.handed.take()
        } else {
            None
        };
        let handed = match held {
            Some(held) => {
                state.read = None;
                if let Some(reading) = state.reading.take() {
                    reading.cancel();
                }
                held.with(handed)
            }
            None if Self::cannot_add(cx) => return,
            None => handed,
        };
        cx.state.model_files.handed = Some(handed.clone());
        Self::read_handed(cx, handed);
    }

    fn add_folder(cx: &mut Cx<'_, ModelsFeature>, folder: HandedModelFiles) {
        let files = folder.model_files();
        match files.as_slice() {
            [] => cx.model.report_failure(
                "Model files not added",
                "The folder holds no model file. A model file's name ends in .lib, .mod, .sub, \
                 .inc, .spice, .ngspice, .scs, .va or another extension SPICE models are written \
                 under.",
            ),
            [_] => {
                cx.state.model_files.handed = None;
                Self::read_handed(cx, folder.reading(files));
            }
            _ => {
                cx.state.model_files.choosing = Some(FolderChoice {
                    folder,
                    ticked: vec![false; files.len()],
                    files,
                    table: TableState::default(),
                });
            }
        }
    }

    fn read_handed(cx: &mut Cx<'_, ModelsFeature>, handed: HandedModelFiles) {
        let reading =
            ModelFileReading::start_handed(handed, cx.model.model_library_manager.clone(), || {});
        Self::list_once_read(cx, reading);
    }

    /// Whether model files cannot be added now, saying why on the status
    /// bar.
    fn cannot_add(cx: &mut Cx<'_, ModelsFeature>) -> bool {
        let refusal = if cx.state.reading_model_files() {
            super::pdk_workflow::MODEL_OPERATION_RUNNING
        } else if cx.model.safe_mode.project_read_only() {
            "Model files cannot be added while the project is open read-only."
        } else {
            return false;
        };
        cx.wb.prompt(refusal);
        true
    }

    /// Open the sheet on what `reading` reads.
    fn list_once_read(cx: &mut Cx<'_, ModelsFeature>, reading: Result<ModelFileReading, String>) {
        match reading {
            Ok(reading) => {
                cx.state.model_files.reading = Some(reading);
                cx.state.model_files.files = TableState::default();
                cx.state.model_files.includes = TableState::default();
            }
            Err(error) => cx
                .model
                .report_failure("Model files not read", sentence(&error)),
        }
    }

    /// Open a browser's picker, which answers once the engineer has chosen.
    #[cfg(target_arch = "wasm32")]
    fn pick_in_browser(cx: &mut Cx<'_, ModelsFeature>, pick: impl FnOnce() -> ModelFilePick) {
        if !Self::cannot_add(cx) {
            let project = cx.model.workspace.content.project.id();
            cx.state.model_files.picking = Some((project, pick()));
        }
    }

    /// Take what the browser's picker handed over, once it has.
    #[cfg(target_arch = "wasm32")]
    fn take_picked_in_browser(cx: &mut Cx<'_, ModelsFeature>) {
        let Some((project, picked)) = cx
            .state
            .model_files
            .picking
            .as_ref()
            .and_then(|(project, pick)| Some((*project, pick.take()?)))
        else {
            return;
        };
        cx.state.model_files.picking = None;
        match picked {
            Ok(None) => {}
            Ok(Some(_)) if project != cx.model.workspace.content.project.id() => {
                cx.model.report_failure(
                    "Model files not added",
                    "The project changed while the files were chosen. Choose them again.",
                );
            }
            Ok(Some(handed)) => Self::add_handed_files(cx, handed),
            Err(error) => cx.model.report_failure("Model files not read", error),
        }
    }

    /// Take a finished reading onto the sheet, and draw the sheet while it
    /// is up.
    pub(in crate::workbench) fn show_model_file_sheet(
        cx: &mut Cx<'_, ModelsFeature>,
        ctx: &Context,
    ) {
        #[cfg(target_arch = "wasm32")]
        Self::take_picked_in_browser(cx);
        // A frame without the sheet sorts no library.
        if !cx.state.model_files.has_sheet() {
            return;
        }
        let writable = writable_libraries(cx.model);
        let state = &mut cx.state.model_files;
        if let Some(reading) = &state.reading
            && let Some(read) = reading.take()
        {
            let cancelled = reading.is_cancelled();
            state.reading = None;
            if !cancelled && !read.is_empty() {
                state.copied = read
                    .iter()
                    .map(|file| {
                        file.outcome.as_ref().is_ok_and(|read| {
                            read.contents.copied_by_default()
                                || !read.library.as_ref().is_some_and(can_link)
                        })
                    })
                    .collect();
                let library = cell_library(cx.model, &writable);
                state.libraries = vec![library; read.len()];
                // The contents below are the selected file's, so one is.
                state.files.select(0, None);
                state.read = Some(read);
            }
        }
        if !state.has_sheet() {
            return;
        }
        let progress = state.reading.as_ref().map(ModelFileReading::progress);
        if progress.is_some() {
            // The count moves and the files arrive without a pointer moving.
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        let verdicts = state
            .read
            .as_ref()
            .map_or_else(Vec::new, |read| refusals(read, &writable));
        let addable = verdicts.iter().filter(|refused| refused.is_none()).count();
        let mut dialog = Dialog::new("Add model files", "Add")
            .description(
                "Each file is listed with what a run reads from it, and the Add button brings \
                 the files into the project.",
            )
            .size(DialogSize::Transaction)
            .flush_body()
            .overlay_scrollbar()
            .primary_enabled(addable > 0)
            .ghost("Cancel");
        if let Some((done, total)) = progress {
            dialog = dialog.transaction_state(
                DialogTransactionTone::Progress,
                "Reading model files",
                format!("{done} of {total} files read."),
            );
        } else if addable < verdicts.len() {
            let held = verdicts.len() - addable;
            dialog = dialog
                .hint(if held == 1 {
                    "One file cannot be added; selecting it shows why.".to_owned()
                } else {
                    format!("{held} files cannot be added; selecting one shows why.")
                })
                .hint_tone(DialogHintTone::Warn);
        }
        let model = &*cx.model;
        let plan = |library: &str, file: &str, modules: &[DeclaredModule]| {
            model
                .plan_veriloga_cells(library, file, modules)
                .into_iter()
                .map(|(module, reference, new)| PlannedCell {
                    module: module.name,
                    cell: reference.cell,
                    new,
                })
                .collect()
        };
        let choice = dialog.show(ctx, |ui| sheet_body(ui, state, &writable, &plan));
        match choice {
            DialogChoice::Primary => add_read_files(cx),
            DialogChoice::Ghost | DialogChoice::Cancelled => {
                let state = &mut cx.state.model_files;
                if let Some(reading) = state.reading.take() {
                    reading.cancel();
                }
                state.read = None;
                state.handed = None;
            }
            DialogChoice::Secondary | DialogChoice::None => {}
        }
    }

    /// Which of a folder's model files to add, while the engineer is asked.
    pub(in crate::workbench) fn show_folder_choice(cx: &mut Cx<'_, ModelsFeature>, ctx: &Context) {
        let Some(choice) = &mut cx.state.model_files.choosing else {
            return;
        };
        let ticked = choice.ticked.iter().filter(|on| **on).count();
        let pressed = Dialog::new("Add model folder", "Read")
            .description("Tick the model files to add. The files they include come with them.")
            .size(DialogSize::Transaction)
            .flush_body()
            .overlay_scrollbar()
            .primary_enabled(ticked > 0)
            .ghost("Cancel")
            .show(ctx, |ui| folder_body(ui, choice, ticked));
        match pressed {
            DialogChoice::Primary => {
                if let Some(choice) = cx.state.model_files.choosing.take() {
                    let chosen = choice
                        .files
                        .into_iter()
                        .zip(choice.ticked)
                        .filter_map(|(file, ticked)| ticked.then_some(file))
                        .collect();
                    cx.state.model_files.handed = None;
                    Self::read_handed(cx, choice.folder.reading(chosen));
                }
            }
            DialogChoice::Ghost | DialogChoice::Cancelled => {
                cx.state.model_files.choosing = None;
            }
            DialogChoice::Secondary | DialogChoice::None => {}
        }
    }
}

/// The model files of a folder, each with its tick and the folder it is in.
fn folder_body(ui: &mut Ui, choice: &mut FolderChoice, ticked: usize) {
    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
    band_header(ui, "Model files", Some(&choice.files.len().to_string()));
    // A folder whose model files all sit at its top has no folder to name.
    let nested = choice.files.iter().any(|file| file.contains('/'));
    let mut columns = vec![
        Column::name("File", 260.0)
            .checks(CheckState::of(ticked, choice.files.len()))
            .unsortable(),
    ];
    if nested {
        columns.push(Column::reading("Folder", 260.0).unsortable());
    }
    let FolderChoice {
        files,
        ticked,
        table,
        ..
    } = choice;
    let response = DataTable::new("models.model-files.folder", &columns, files.len())
        .state(table)
        .standard_rows()
        .max_height(FOLDER_LIST_HEIGHT)
        .show(ui, |index| {
            let (folder, name) = files[index].rsplit_once('/').unwrap_or(("", &files[index]));
            let mut cells = vec![Cell::text(name.to_owned()).check(ticked[index])];
            if nested {
                cells.push(Cell::runs(vec![TextRun::Muted(folder.to_owned())]));
            }
            cells
        });
    if let Some((index, on)) = response.checked
        && let Some(tick) = ticked.get_mut(index)
    {
        *tick = on;
    }
    if let Some((_, on)) = response.checked_all {
        ticked.fill(on);
    }
}

/// The design libraries a cell can be made in, by name.
fn writable_libraries(model: &Model) -> Vec<String> {
    model
        .library_manager
        .libraries_sorted()
        .into_iter()
        .filter(|library| !library.read_only)
        .map(|library| library.name.clone())
        .collect()
}

/// The library a Verilog-A file's cells are made in unless the engineer
/// says otherwise, as File > Import chooses it: the open design's, else the
/// project's top library, else the first that can be written.
fn cell_library(model: &Model, writable: &[String]) -> String {
    [
        &model.workspace.content.active_view.library,
        &model.workspace.content.project.root_library,
    ]
    .into_iter()
    .find(|library| writable.contains(*library))
    .or_else(|| writable.first())
    .cloned()
    .unwrap_or_default()
}

/// Whether the project can link `library`'s file where it is: a file handed
/// over by its bytes is kept as a copy, which is all there is of it.
fn can_link(library: &ModelLibrary) -> bool {
    library.source_authority == ModelSourceAuthority::External
}

/// Why each of the files `read` together is not added, for those that are
/// not. The project names a model library by its file's name without the
/// extension, so of two files with one such name only the first is added.
fn refusals(read: &[ModelFileRead], writable: &[String]) -> Vec<Option<String>> {
    let mut named: Vec<(&str, &Path)> = Vec::new();
    read.iter()
        .map(|file| {
            refusal(file, writable).or_else(|| {
                let library = file.outcome.as_ref().ok()?.library.as_ref()?;
                let first = named.iter().find(|(name, _)| *name == library.name);
                if let Some((name, first)) = first {
                    return Some(format!(
                        "{} above is also named {name} without its extension, and the project \
                         holds one model file of a name. Rename one of the two files and add it \
                         again.",
                        file_name(first)
                    ));
                }
                named.push((library.name.as_str(), file.path.as_path()));
                None
            })
        })
        .collect()
}

/// Why `file` is not added for what it holds, when it is not.
fn refusal(file: &ModelFileRead, writable: &[String]) -> Option<String> {
    let read = match &file.outcome {
        Ok(read) => read,
        Err(error) => return Some(sentence(&format!("It was not read: {error}"))),
    };
    let closure = read.veriloga.as_ref()?;
    if let Some(missing) = closure.missing().next() {
        return Some(match read.handed {
            None => format!("{} is not beside it, so it cannot be read.", missing.path),
            Some(naming) => format!(
                "It includes {}, which is not {}. {}",
                missing.path,
                naming.looked_among(),
                naming.how_to_add()
            ),
        });
    }
    if let Err(reason) = &closure.modules {
        return Some(sentence(&format!("It cannot be read: {reason}")));
    }
    writable
        .is_empty()
        .then(|| "No design library can be written for its cells.".to_owned())
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// `text` as a sentence: its first letter capital and a full stop at its
/// end.
fn sentence(text: &str) -> String {
    let mut chars = text.trim().chars();
    let mut out = chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect::<String>())
        .unwrap_or_default();
    if !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

/// What a file holds, for its row: each count in the primary text and what
/// it counts muted.
fn holds(file: &ModelFileRead) -> Vec<TextRun> {
    let Ok(read) = &file.outcome else {
        return vec![TextRun::Muted("Not read".to_owned())];
    };
    let contents = &read.contents;
    let missing = read
        .veriloga
        .as_ref()
        .map_or(0, |closure| closure.missing().count());
    let parts = [
        (contents.models.len(), "model", "models"),
        (contents.subcircuits.len(), "subcircuit", "subcircuits"),
        (contents.sections.len(), "section", "sections"),
        (
            contents.veriloga_modules.len(),
            "Verilog-A module",
            "Verilog-A modules",
        ),
        (missing, "missing include", "missing includes"),
        (contents.skipped.len(), "skipped", "skipped"),
    ];
    let mut runs = Vec::new();
    for (count, one, many) in parts.into_iter().filter(|(count, ..)| *count > 0) {
        if !runs.is_empty() {
            runs.push(TextRun::Muted(" \u{b7} ".to_owned()));
        }
        runs.push(TextRun::Value(count.to_string()));
        runs.push(TextRun::Muted(format!(
            " {}",
            if count == 1 { one } else { many }
        )));
    }
    if runs.is_empty() {
        runs.push(TextRun::Muted("Nothing a run reads".to_owned()));
    }
    runs
}

/// How the project keeps `index`, for its row.
fn kept(state: &ModelFilesState, read: &[ModelFileRead], index: usize, refused: bool) -> Cell {
    if refused {
        return Cell::problem("Not added", Problem::Warning);
    }
    match &read[index].outcome {
        Ok(file) if file.library.is_some() => {
            if state.copied.get(index).copied().unwrap_or(false) {
                Cell::text("Copied")
            } else {
                Cell::text("Linked")
            }
        }
        Ok(file) => {
            let library = state.libraries.get(index).map_or("", String::as_str);
            let cells = file.contents.veriloga_modules.len();
            Cell::runs(vec![
                TextRun::Muted(if cells == 1 { "Cell in " } else { "Cells in " }.to_owned()),
                TextRun::Value(library.to_owned()),
            ])
        }
        Err(_) => Cell::problem("Not added", Problem::Warning),
    }
}

fn sheet_body(ui: &mut Ui, state: &mut ModelFilesState, writable: &[String], plan: &CellPlan<'_>) {
    let Some(read) = state.read.clone() else {
        return;
    };
    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
    let refusals = refusals(&read, writable);
    band_header(ui, "Files", Some(&read.len().to_string()));
    let columns = [
        Column::name("File", 180.0),
        Column::reading("Holds", 300.0),
        Column::words("Kept", 130.0),
    ];
    let rows = read
        .iter()
        .enumerate()
        .map(|(index, file)| {
            vec![
                Cell::text(file_name(&file.path)),
                Cell::runs(holds(file)),
                kept(state, &read, index, refusals[index].is_some()),
            ]
        })
        .collect::<Vec<_>>();
    let response = DataTable::new("models.model-files.files", &columns, read.len())
        .state(&mut state.files)
        .standard_rows()
        .max_height(FILE_LIST_HEIGHT)
        .show(ui, |index| rows[index].clone());
    let selected = response
        .clicked
        .or_else(|| state.files.selected_row())
        .unwrap_or(0)
        .min(read.len().saturating_sub(1));
    if response.clicked.is_some() {
        state.includes = TableState::default();
    }
    let file = &read[selected];
    band_header(ui, &file_name(&file.path), None);
    let grid = SettingGrid::new(ui, &GRID_LABELS, GRID_LABEL_LEAST);
    // A file handed over by its name alone says no place.
    if file
        .path
        .parent()
        .is_some_and(|folder| !folder.as_os_str().is_empty())
    {
        grid.row(ui, "Location", None, |ui| location(ui, &file.path));
    }
    let read_file = match &file.outcome {
        Ok(read) => read,
        Err(_) => {
            if let Some(refused) = &refusals[selected] {
                problem_rows(ui, &[(None, None, refused.clone())]);
            }
            return;
        }
    };
    match (&read_file.veriloga, &read_file.library) {
        (Some(closure), _) => {
            veriloga_rows(ui, &grid, state, selected, file, closure, writable, plan);
            veriloga_sections(ui, state, closure, refusals[selected].as_deref());
        }
        (None, Some(library)) => {
            if let Some(refused) = &refusals[selected] {
                problem_rows(ui, &[(None, None, refused.clone())]);
            } else if can_link(library)
                && let Some(copy) = state.copied.get_mut(selected)
            {
                let mut choice = usize::from(!*copy);
                grid.row(
                    ui,
                    "Keep",
                    Some("A copy moves with the project; a link reads the file where it is."),
                    |ui| {
                        let width = grid.control_width(ui);
                        ui.allocate_ui_with_layout(
                            egui::vec2(width, Tokens::get(ui.ctx()).metrics.ctl_h),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.set_width(width);
                                if segmented(
                                    ui,
                                    "models.model-files.keep",
                                    &["Copy into project", "Link by path"],
                                    &mut choice,
                                    SegmentedWidth::Equal,
                                ) {
                                    *copy = choice == 0;
                                }
                            },
                        );
                    },
                );
            }
            model_sections(ui, &read_file.contents);
        }
        (None, None) => {}
    }
}

/// The selected Verilog-A file's rows: the library its cells are made in,
/// and the cells.
#[allow(clippy::too_many_arguments)]
fn veriloga_rows(
    ui: &mut Ui,
    grid: &SettingGrid,
    state: &mut ModelFilesState,
    selected: usize,
    file: &ModelFileRead,
    closure: &ImportClosure,
    writable: &[String],
    plan: &CellPlan<'_>,
) {
    let Some(library) = state.libraries.get_mut(selected) else {
        return;
    };
    grid.row(
        ui,
        "Library",
        Some("The design library its cells are made in."),
        |ui| {
            let width = grid.control_width(ui);
            if let Some(index) = select(
                ui,
                "models.model-files.library",
                "Library",
                library,
                writable,
                width,
            ) && let Some(chosen) = writable.get(index)
            {
                library.clone_from(chosen);
            }
        },
    );
    let Ok(modules) = &closure.modules else {
        return;
    };
    let cells = plan(library, &file_name(&file.path), modules);
    grid.row(ui, "Creates", None, |ui| {
        let t = Tokens::get(ui.ctx());
        let mut job = egui::text::LayoutJob::default();
        for (index, cell) in cells.iter().enumerate() {
            if index > 0 {
                job.append(", ", 0.0, text_format(sans(), t.color.text_dim));
            }
            job.append(&cell.cell, 0.0, text_format(mono(), t.color.text));
            if cell.cell != cell.module {
                job.append(
                    &format!(" for module {}", cell.module),
                    0.0,
                    text_format(sans(), t.color.text_dim),
                );
            }
            if !cell.new {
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

/// The selected Verilog-A file's includes, each with where it comes from,
/// and why the file is not added when it is not.
fn veriloga_sections(
    ui: &mut Ui,
    state: &mut ModelFilesState,
    closure: &ImportClosure,
    refused: Option<&str>,
) {
    if !closure.files.is_empty() {
        band_header(ui, "Includes", Some(&closure.files.len().to_string()));
        let columns = [Column::name("File", 200.0), Column::reading("From", 300.0)];
        DataTable::new("models.model-files.includes", &columns, closure.files.len())
            .state(&mut state.includes)
            .standard_rows()
            .max_height(INCLUDE_LIST_HEIGHT)
            .show(ui, |index| {
                let file = &closure.files[index];
                let from = |words: String| Cell::runs(vec![TextRun::Muted(words)]);
                match &file.include {
                    ImportedInclude::Found => vec![
                        Cell::text(file.path.clone()),
                        from("Beside the file".to_owned()),
                    ],
                    ImportedInclude::BuiltIn => vec![
                        Cell::text(file.path.clone()),
                        from("Supplied by RSpice".to_owned()),
                    ],
                    ImportedInclude::Missing { included_by } => vec![
                        missing_include(&file.path),
                        from(format!("Not found; {included_by} includes it")),
                    ],
                }
            });
    }
    if let Some(refused) = refused {
        band_header(ui, "Not added", None);
        problem_rows(ui, &[(None, None, refused.to_owned())]);
    }
}

/// What a model file holds, a band for each kind: its sections, models and
/// subcircuits as lists of names, the files it reads as a tree, and each
/// definition a run passes over with where it is and why.
fn model_sections(ui: &mut Ui, contents: &ModelFileContents) {
    if !contents.sections.is_empty() {
        band_header(ui, "Sections", Some(&contents.sections.len().to_string()));
        name_grid(
            ui,
            &contents
                .sections
                .iter()
                .map(|section| (section.as_str(), None))
                .collect::<Vec<_>>(),
        );
    }
    if !contents.models.is_empty() {
        band_header(ui, "Models", Some(&contents.models.len().to_string()));
        name_grid(
            ui,
            &contents
                .models
                .iter()
                .map(|(name, model_type)| (name.as_str(), Some(model_type.display_name())))
                .collect::<Vec<_>>(),
        );
    }
    if !contents.subcircuits.is_empty() {
        band_header(
            ui,
            "Subcircuits",
            Some(&contents.subcircuits.len().to_string()),
        );
        name_grid(
            ui,
            &contents
                .subcircuits
                .iter()
                .map(|name| (name.as_str(), None))
                .collect::<Vec<_>>(),
        );
    }
    if !contents.includes.is_empty() {
        band_header(ui, "Reads", Some(&contents.includes.len().to_string()));
        include_tree(ui, &contents.includes);
    }
    if !contents.skipped.is_empty() {
        band_header(ui, "Skipped", Some(&contents.skipped.len().to_string()));
        problem_rows(
            ui,
            &contents
                .skipped
                .iter()
                .map(|skipped| {
                    let place = skipped.line.map(|line| match &skipped.file {
                        Some(file) => format!("{}:{line}", file_name(file)),
                        None => format!("line {line}"),
                    });
                    (skipped.name.clone(), place, sentence(&skipped.reason))
                })
                .collect::<Vec<_>>(),
        );
    }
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

fn note_font() -> egui::FontId {
    theme::sans(tokens::FS_0, FontWeight::Regular)
}

fn text_format(font: egui::FontId, color: egui::Color32) -> egui::TextFormat {
    egui::TextFormat {
        font_id: font,
        color,
        valign: egui::Align::Center,
        ..Default::default()
    }
}

fn text_width(ui: &Ui, text: &str, font: &egui::FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::WHITE)
        .size()
        .x
}

/// The file's folder muted and its name in the primary text, shortened from
/// the front when the column cannot hold it; whole on hover.
fn location(ui: &mut Ui, path: &Path) {
    let t = Tokens::get(ui.ctx());
    let whole = display_source_path(path);
    let shown = elide_path_front(ui, &whole, &sans(), ui.available_width());
    let name = file_name(path);
    let folder = shown.strip_suffix(&name).unwrap_or(&shown).to_owned();
    let mut job = egui::text::LayoutJob::default();
    job.append(&folder, 0.0, text_format(sans(), t.color.text_dim));
    job.append(&name, 0.0, text_format(sans(), t.color.text));
    let response = setting_value(ui, job);
    if shown != whole {
        response.on_hover_text(whole);
    }
}

/// Names in as many equal columns as the sheet holds, read down each column
/// then across: each in mono, with a muted note after it where it has one.
fn name_grid(ui: &mut Ui, items: &[(&str, Option<&str>)]) {
    let t = Tokens::get(ui.ctx());
    let row = t.metrics.grid_row_h;
    let widest = items
        .iter()
        .map(|(name, note)| {
            text_width(ui, name, &mono())
                + note.map_or(0.0, |note| NOTE_GAP + text_width(ui, note, &note_font()))
        })
        .fold(0.0, f32::max);
    let room = (ui.available_width() - 2.0 * DIALOG_BODY_INSET).max(1.0);
    let columns = (((room + COLUMN_GAP) / (widest + COLUMN_GAP)).floor() as usize)
        .clamp(1, items.len().max(1));
    let share = room / columns as f32;
    let lines = items.len().div_ceil(columns);
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(
            ui.available_width(),
            lines as f32 * row + 2.0 * tokens::SP_3,
        ),
        egui::Sense::hover(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Label,
            true,
            items
                .iter()
                .map(|(name, _)| *name)
                .collect::<Vec<_>>()
                .join(", "),
        )
    });
    let painter = ui.painter().with_clip_rect(rect);
    for (index, (name, note)) in items.iter().enumerate() {
        let (column, line) = (index / lines, index % lines);
        let left = rect.left() + DIALOG_BODY_INSET + column as f32 * share;
        let middle = rect.top() + tokens::SP_3 + (line as f32 + 0.5) * row;
        let room = share - COLUMN_GAP;
        let shown = elide_text(ui, name, &mono(), room);
        let drawn = painter.text(
            egui::pos2(left, middle),
            egui::Align2::LEFT_CENTER,
            &shown,
            mono(),
            t.color.text,
        );
        if let Some(note) = note {
            let room = room - drawn.width() - NOTE_GAP;
            if room > 0.0 {
                painter.text(
                    egui::pos2(drawn.right() + NOTE_GAP, middle),
                    egui::Align2::LEFT_CENTER,
                    elide_text(ui, note, &note_font(), room),
                    note_font(),
                    t.color.text_dim,
                );
            }
        }
    }
}

/// The files a model file reads, each under the file that names it: its
/// name, and its folder muted after it.
fn include_tree(ui: &mut Ui, includes: &[(usize, PathBuf)]) {
    let t = Tokens::get(ui.ctx());
    let row = t.metrics.grid_row_h;
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(
            ui.available_width(),
            includes.len() as f32 * row + 2.0 * tokens::SP_3,
        ),
        egui::Sense::hover(),
    );
    let painter = ui.painter().with_clip_rect(rect);
    for (line, (depth, path)) in includes.iter().enumerate() {
        let left =
            rect.left() + DIALOG_BODY_INSET + depth.saturating_sub(1) as f32 * INCLUDE_INDENT;
        let middle = rect.top() + tokens::SP_3 + (line as f32 + 0.5) * row;
        let drawn = painter.text(
            egui::pos2(left, middle),
            egui::Align2::LEFT_CENTER,
            file_name(path),
            sans(),
            t.color.text,
        );
        if let Some(folder) = path.parent() {
            let room = rect.right() - DIALOG_BODY_INSET - drawn.right() - NOTE_GAP;
            if room > 0.0 {
                painter.text(
                    egui::pos2(drawn.right() + NOTE_GAP, middle),
                    egui::Align2::LEFT_CENTER,
                    elide_path_front(ui, &display_source_path(folder), &note_font(), room),
                    note_font(),
                    t.color.text_dim,
                );
            }
        }
    }
}

/// Problems a run or the sheet has with the file, one a line: the warning
/// mark, the definition's name, where it is muted, and the reason in the
/// warning tone, wrapped to the sheet.
fn problem_rows(ui: &mut Ui, problems: &[(Option<String>, Option<String>, String)]) {
    let t = Tokens::get(ui.ctx());
    let row = t.metrics.grid_row_h;
    let name_width = problems
        .iter()
        .filter_map(|(name, ..)| name.as_deref())
        .map(|name| text_width(ui, name, &mono()))
        .fold(0.0, f32::max);
    let place_width = problems
        .iter()
        .filter_map(|(_, place, _)| place.as_deref())
        .map(|place| text_width(ui, place, &sans()))
        .fold(0.0, f32::max);
    let column = |width: f32| if width > 0.0 { width + COLUMN_GAP } else { 0.0 };
    let mark_left = DIALOG_BODY_INSET;
    let name_left = mark_left + PROBLEM_MARK_ADVANCE;
    let place_left = name_left + column(name_width);
    let reason_left = place_left + column(place_width);
    let reason_width = (ui.available_width() - reason_left - DIALOG_BODY_INSET).max(80.0);
    ui.add_space(tokens::SP_3);
    for (name, place, reason) in problems {
        let galley = ui
            .painter()
            .layout(reason.clone(), sans(), t.color.warn, reason_width);
        let height = galley.size().y.max(row);
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), height),
            egui::Sense::hover(),
        );
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Label,
                true,
                Problem::Warning.announce(reason),
            )
        });
        let first_line = rect.top() + row * 0.5;
        paint_problem_mark(
            ui.painter(),
            egui::Rect::from_center_size(
                egui::pos2(
                    rect.left() + mark_left + PROBLEM_MARK_SIDE * 0.5,
                    first_line,
                ),
                egui::Vec2::splat(PROBLEM_MARK_SIDE),
            ),
            Problem::Warning,
        );
        if let Some(name) = name {
            ui.painter().text(
                egui::pos2(rect.left() + name_left, first_line),
                egui::Align2::LEFT_CENTER,
                name,
                mono(),
                t.color.text,
            );
        }
        if let Some(place) = place {
            ui.painter().text(
                egui::pos2(rect.left() + place_left, first_line),
                egui::Align2::LEFT_CENTER,
                place,
                sans(),
                t.color.text_dim,
            );
        }
        let top = first_line - galley.rows.first().map_or(row, |line| line.height()) * 0.5;
        ui.painter().galley(
            egui::pos2(rect.left() + reason_left, top),
            galley,
            t.color.warn,
        );
    }
    ui.add_space(tokens::SP_3);
}

/// Add every file the sheet read into the project, each as a model library
/// of its own, and say which were not added and why.
fn add_read_files(cx: &mut Cx<'_, ModelsFeature>) {
    let Some(read) = cx.state.model_files.read.take() else {
        return;
    };
    cx.state.model_files.handed = None;
    let copied = std::mem::take(&mut cx.state.model_files.copied);
    let libraries = std::mem::take(&mut cx.state.model_files.libraries);
    let writable = writable_libraries(cx.model);
    let mut added = Vec::new();
    let mut veriloga = Vec::new();
    let refusals = refusals(&read, &writable);
    for (index, (file, refused)) in read.into_iter().zip(refusals).enumerate() {
        let name = file_name(&file.path);
        if let Some(refused) = refused {
            cx.model.record(
                LogSeverity::Warning,
                LogSource::Studio,
                format!("{name} was not added. {refused}"),
            );
            continue;
        }
        // A file that was not read has its refusal.
        let Ok(read) = file.outcome else {
            continue;
        };
        let Some(library) = read.library else {
            veriloga.push(VerilogAFileToImport {
                path: file.path,
                library: libraries.get(index).cloned().unwrap_or_default(),
                handed_sources: read.handed_sources,
            });
            continue;
        };
        let library_name = library.name.clone();
        let copy = copied.get(index).copied().unwrap_or(false) && can_link(&library);
        let mut candidate = cx.model.model_library_manager.clone();
        candidate.add_library(library);
        if copy && let Err(error) = candidate.copy_library_into_project(&library_name) {
            cx.model.record(
                LogSeverity::Warning,
                LogSource::Studio,
                format!("{name} was not added: {error}"),
            );
            continue;
        }
        let published = if cx.platform.project_lifecycle.is_open() {
            publish_model_library_candidate(
                cx.model,
                candidate,
                &library_name,
                format!("add model file {}", display_source_path(&file.path)),
            )
            .map(|_| ())
        } else {
            cx.model.model_library_manager = candidate;
            Ok(())
        };
        match published {
            Ok(()) => added.push(name),
            Err(error) => {
                cx.model.record(
                    LogSeverity::Warning,
                    LogSource::Studio,
                    format!("{name} was not added: {error}"),
                );
            }
        }
    }
    if !veriloga.is_empty() {
        cx.wb.outbox.push(ImportVerilogAFiles { files: veriloga });
    }
    if !added.is_empty() {
        let receipt = format!("Added {}.", added.join(", "));
        cx.model
            .record(LogSeverity::Info, LogSource::Studio, receipt.clone());
        cx.wb.prompt(receipt);
    }
}
