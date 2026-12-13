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
//! Once read, the files are listed in a table, each with what it holds and
//! how the project keeps it, and the selected file's details under it on
//! one grid, as Preferences states its settings: a row for each kind, its
//! sections, models and subcircuits as lists of names, the files it reads as
//! it names them, every definition a run passes over with its line and why,
//! and, for a file that is not added, why not. The sheet is as wide as its
//! table. A model file is copied into the project or linked where it is: a file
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
use crate::ui::panels::elide_path_front;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::{
    CELL_PAD, Cell, Column, DataTable, TABLE_EDGE_INSET, TableState, TextRun,
    fitted_standard_width, scroll_room,
};
use crate::ui::widgets::{
    CheckState, DIALOG_BODY_INSET, Dialog, DialogChoice, DialogHintTone, DialogSize,
    DialogTransactionTone, PROBLEM_MARK_GAP, PROBLEM_MARK_SIDE, Problem, SETTING_CONTROL_WIDTH,
    SETTING_GRID_GAP, SegmentedWidth, band_header, paint_problem_mark, segmented, select,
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
/// The files table's heads, and the label of the row that says how the
/// project keeps the selected file.
const FILE_HEAD: &str = "File";
const HOLDS_HEAD: &str = "What it holds";
const KEPT_HEAD: &str = "Kept as";
/// Every label the selected file's details can have: the label column is
/// as wide as the widest with a count after it, whichever file is selected.
const DETAIL_LABELS: [&str; 11] = [
    "Location",
    "Not added",
    KEPT_HEAD,
    "Library",
    "Creates",
    "Includes",
    "Sections",
    "Models",
    "Subcircuits",
    "Reads",
    "Skipped",
];
/// The widest count the label column holds after a label.
const WIDEST_COUNT: &str = "000";
/// A list of at least this many names says how many after its label.
const COUNTED_FROM: usize = 7;
/// Air between a detail's control and the rules above and below its row.
const CONTROL_CLEAR: f32 = 4.0;
/// Air between a label and the count after it.
const NOTE_GAP: f32 = 6.0;
/// Air between a model's kind and its names.
const KIND_GAP: f32 = 12.0;
/// The surface's border, outside the body its table measures.
const SURFACE_BORDER: f32 = 1.0;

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
        // As wide as its table, measured before it is drawn.
        let measure = probe(ctx, "models.model-files.measure");
        let width = state.read.as_ref().map_or(0.0, |read| {
            let table = file_columns(&measure, &file_rows(state, read, &verdicts)).1;
            let width = sheet_width(&measure, table);
            // A list of names that wraps at that width reads in fewer lines
            // on the widest sheet the size allows.
            if lists_wrap(&measure, read, width) {
                f32::INFINITY
            } else {
                width
            }
        });
        let mut dialog = Dialog::new("Add model files", "Add")
            .description(
                "Each file is listed with what a run reads from it, and the Add button brings \
                 the files into the project.",
            )
            .size(DialogSize::Transaction)
            .width_from_content(width)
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
        } else if verdicts.len() - addable > 1 {
            // A refused file's row says why; how many there are, only the
            // footer can.
            dialog = dialog
                .hint(format!(
                    "{} files cannot be added.",
                    verdicts.len() - addable
                ))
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
        let measure = probe(ctx, "models.model-files.folder-measure");
        let (_, table) = folder_columns(&measure, choice, ticked);
        let pressed = Dialog::new("Add model folder", "Read")
            .description("Tick the model files to add. The files they include come with them.")
            .size(DialogSize::Transaction)
            .width_from_content(sheet_width(&measure, table))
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
    let (columns, _) = folder_columns(ui, choice, ticked);
    // A folder whose model files all sit at its top has no folder to name.
    let nested = columns.len() > 1;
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
            let (folder, name) = split_folder(&files[index]);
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

/// A file of a folder as its folder and its name.
fn split_folder(file: &str) -> (&str, &str) {
    file.rsplit_once('/').unwrap_or(("", file))
}

/// The folder table's columns, each as wide as its widest words, and its
/// width: a Folder column only where a file sits in a subfolder.
fn folder_columns(ui: &Ui, choice: &FolderChoice, ticked: usize) -> (Vec<Column>, f32) {
    let edge = TABLE_EDGE_INSET - CELL_PAD;
    let nested = choice.files.iter().any(|file| file.contains('/'));
    let names = choice
        .files
        .iter()
        .map(|file| Cell::text(split_folder(file).1).check(false))
        .collect::<Vec<_>>();
    let file = fitted_standard_width(ui, FILE_HEAD, &names) + edge;
    // The last column takes what a dialog wider than the table leaves.
    let head = if nested {
        Column::name(FILE_HEAD, file)
    } else {
        Column::reading(FILE_HEAD, file)
    };
    let mut columns = vec![
        head.checks(CheckState::of(ticked, choice.files.len()))
            .unsortable(),
    ];
    let mut width = file + scroll_room(ui);
    if nested {
        let folders = choice
            .files
            .iter()
            .map(|file| Cell::runs(vec![TextRun::Muted(split_folder(file).0.to_owned())]))
            .collect::<Vec<_>>();
        let folder = fitted_standard_width(ui, "Folder", &folders) + edge;
        columns.push(Column::reading("Folder", folder).unsortable());
        width += folder;
    }
    (columns, width)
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

/// The files' rows: each file's name, what it holds and how the project
/// keeps it.
fn file_rows(
    state: &ModelFilesState,
    read: &[ModelFileRead],
    refusals: &[Option<String>],
) -> Vec<Vec<Cell>> {
    read.iter()
        .enumerate()
        .map(|(index, file)| {
            vec![
                Cell::text(file_name(&file.path)),
                Cell::runs(holds(file)),
                kept(state, read, index, refusals[index].is_some()),
            ]
        })
        .collect()
}

/// The files table's columns, each as wide as its widest words, the outer
/// two keeping the table's edge inset; and the table's width, which holds
/// the room its last column keeps for the scroll bar that floats over it.
fn file_columns(ui: &Ui, rows: &[Vec<Cell>]) -> (Vec<Column>, f32) {
    let edge = TABLE_EDGE_INSET - CELL_PAD;
    let fitted = |head: &str, column: usize| {
        fitted_standard_width(ui, head, rows.iter().map(|row| &row[column]))
    };
    let file = fitted(FILE_HEAD, 0) + edge;
    let holds = fitted(HOLDS_HEAD, 1);
    let kept = fitted(KEPT_HEAD, 2) + edge;
    (
        vec![
            Column::name(FILE_HEAD, file),
            // The reading column takes what a sheet wider than its table
            // leaves, so no width stands empty after the last column.
            Column::reading(HOLDS_HEAD, holds),
            Column::words(KEPT_HEAD, kept),
        ],
        file + holds + kept + scroll_room(ui),
    )
}

/// How wide a sheet whose table is `table` wide stands: as wide as the
/// table, and never narrower than a row of its details with a control in
/// it; with its border.
fn sheet_width(ui: &Ui, table: f32) -> f32 {
    let least = Details::new(ui).value_left() + SETTING_CONTROL_WIDTH + DIALOG_BODY_INSET;
    table.max(least).ceil() + 2.0 * SURFACE_BORDER
}

/// Whether any list of names in the details of the files `read` wraps on a
/// sheet `width` wide: its names and the commas between them are wider
/// than the value column.
fn lists_wrap(ui: &Ui, read: &[ModelFileRead], width: f32) -> bool {
    let room = width - 2.0 * SURFACE_BORDER - Details::new(ui).value_left() - DIALOG_BODY_INSET;
    let comma = text_width(ui, ", ", &sans());
    let wraps = |names: &mut dyn Iterator<Item = &str>| {
        let (count, wide) = names.fold((0usize, 0.0), |(count, wide), name| {
            (count + 1, wide + text_width(ui, name, &mono()))
        });
        wide + count.saturating_sub(1) as f32 * comma > room
    };
    read.iter()
        .filter_map(|file| file.outcome.as_ref().ok())
        .any(|read| {
            let contents = &read.contents;
            wraps(&mut contents.sections.iter().map(String::as_str))
                || wraps(&mut contents.subcircuits.iter().map(String::as_str))
                || wraps(&mut contents.models.iter().map(|(name, _)| name.as_str()))
                || wraps(&mut contents.veriloga_modules.iter().map(String::as_str))
        })
}

/// A `Ui` that draws nothing, to measure the sheet's words in before it is
/// drawn.
fn probe(ctx: &Context, id: &str) -> Ui {
    Ui::new(
        ctx.clone(),
        egui::Id::new(id),
        egui::UiBuilder::new()
            .max_rect(ctx.content_rect())
            .invisible(),
    )
}

fn sheet_body(ui: &mut Ui, state: &mut ModelFilesState, writable: &[String], plan: &CellPlan<'_>) {
    let Some(read) = state.read.clone() else {
        return;
    };
    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
    let refusals = refusals(&read, writable);
    let rows = file_rows(state, &read, &refusals);
    let (columns, _) = file_columns(ui, &rows);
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
    let file = &read[selected];
    band_header(ui, &file_name(&file.path), None);
    let mut details = Details::new(ui);
    // A file handed over by its name alone says no place.
    if file
        .path
        .parent()
        .is_some_and(|folder| !folder.as_os_str().is_empty())
    {
        details.location(ui, &file.path);
    }
    if let Some(refused) = &refusals[selected] {
        details.refusal(ui, refused);
    }
    let Ok(read_file) = &file.outcome else {
        return;
    };
    match (&read_file.veriloga, &read_file.library) {
        (Some(closure), _) => {
            veriloga_rows(
                ui,
                &mut details,
                state,
                selected,
                file,
                closure,
                writable,
                plan,
            );
        }
        (None, Some(library)) => {
            if refusals[selected].is_none() {
                kept_row(ui, &mut details, state, selected, library);
            }
            content_rows(ui, &mut details, file, &read_file.contents);
        }
        (None, None) => {}
    }
}

/// How the project keeps the selected model file: the choice of a copy or
/// a link where it can link the file, and otherwise the copy it keeps.
fn kept_row(
    ui: &mut Ui,
    details: &mut Details,
    state: &mut ModelFilesState,
    selected: usize,
    library: &ModelLibrary,
) {
    if can_link(library)
        && let Some(copy) = state.copied.get_mut(selected)
    {
        let mut choice = usize::from(!*copy);
        details.control(
            ui,
            KEPT_HEAD,
            "A copy moves with the project; a link reads the file where it is.",
            |ui| {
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
    } else {
        let t = Tokens::get(ui.ctx());
        let mut job = egui::text::LayoutJob::default();
        job.append(
            "A copy in the project",
            0.0,
            text_format(sans(), t.color.text),
        );
        details.words(ui, KEPT_HEAD, None, None, job);
    }
}

/// The selected Verilog-A file's rows: the library its cells are made in,
/// the cells, and the files it includes.
#[allow(clippy::too_many_arguments)]
fn veriloga_rows(
    ui: &mut Ui,
    details: &mut Details,
    state: &mut ModelFilesState,
    selected: usize,
    file: &ModelFileRead,
    closure: &ImportClosure,
    writable: &[String],
    plan: &CellPlan<'_>,
) {
    let t = Tokens::get(ui.ctx());
    if let Some(library) = state.libraries.get_mut(selected) {
        details.control(
            ui,
            "Library",
            "The design library its cells are made in.",
            |ui| {
                let width = ui.available_width();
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
        if let Ok(modules) = &closure.modules {
            let cells = plan(library, &file_name(&file.path), modules);
            let mut job = egui::text::LayoutJob::default();
            for (index, cell) in cells.iter().enumerate() {
                if index > 0 {
                    job.append(", ", 0.0, text_format(sans(), t.color.text_faint));
                }
                job.append(&cell.cell, 0.0, text_format(mono(), t.color.text));
                if cell.cell != cell.module {
                    job.append(
                        &format!(" for module {}", cell.module),
                        0.0,
                        text_format(sans(), t.color.text_faint),
                    );
                }
                if !cell.new {
                    job.append(
                        ", an existing cell",
                        0.0,
                        text_format(sans(), t.color.text_faint),
                    );
                }
            }
            details.words(ui, "Creates", counted(cells.len()), None, job);
        }
    }
    if !closure.files.is_empty() {
        let mut job = egui::text::LayoutJob::default();
        for (index, include) in closure.files.iter().enumerate() {
            if index > 0 {
                job.append(", ", 0.0, text_format(sans(), t.color.text_faint));
            }
            job.append(&include.path, 0.0, text_format(mono(), t.color.text));
            let note = match &include.include {
                ImportedInclude::Found => None,
                ImportedInclude::BuiltIn => Some(" (built in)"),
                ImportedInclude::Missing { .. } => Some(" (not found)"),
            };
            if let Some(note) = note {
                job.append(note, 0.0, text_format(sans(), t.color.text_faint));
            }
        }
        details.words(ui, "Includes", counted(closure.files.len()), None, job);
    }
}

/// What a model file holds, a row for each kind: its sections, its models
/// by kind and its subcircuits as lists of names, the files it reads as it
/// names them, and each definition a run passes over with where it is and
/// why.
fn content_rows(
    ui: &mut Ui,
    details: &mut Details,
    file: &ModelFileRead,
    contents: &ModelFileContents,
) {
    let t = Tokens::get(ui.ctx());
    if !contents.sections.is_empty() {
        details.words(
            ui,
            "Sections",
            counted(contents.sections.len()),
            None,
            names(&t, &contents.sections),
        );
    }
    if !contents.models.is_empty() {
        details.kinds(
            ui,
            "Models",
            counted(contents.models.len()),
            models(&t, contents),
        );
    }
    if !contents.subcircuits.is_empty() {
        details.words(
            ui,
            "Subcircuits",
            counted(contents.subcircuits.len()),
            None,
            names(&t, &contents.subcircuits),
        );
    }
    if !contents.includes.is_empty() {
        let folder = file.path.parent();
        let reads = contents
            .includes
            .iter()
            .map(|(_, path)| as_named(folder, path))
            .collect::<Vec<_>>();
        details.words(ui, "Reads", counted(reads.len()), None, names(&t, &reads));
    }
    if !contents.skipped.is_empty() {
        let mut job = egui::text::LayoutJob::default();
        for (line, skipped) in contents.skipped.iter().enumerate() {
            if line > 0 {
                job.append("\n", 0.0, text_format(sans(), t.color.text_faint));
            }
            if let Some(name) = &skipped.name {
                job.append(name, 0.0, text_format(mono(), t.color.text));
                job.append("  ", 0.0, text_format(sans(), t.color.text_faint));
            }
            if let Some(at) = skipped.line {
                let place = match &skipped.file {
                    Some(file) => format!("{}:{at}", file_name(file)),
                    None => format!("line {at}"),
                };
                job.append(&place, 0.0, text_format(sans(), t.color.text_faint));
                job.append("  ", 0.0, text_format(sans(), t.color.text_faint));
            }
            job.append(
                &sentence(&skipped.reason),
                0.0,
                text_format(sans(), t.color.text_dim),
            );
        }
        details.words(ui, "Skipped", counted(contents.skipped.len()), None, job);
    }
}

/// How many names a list of `count` says it holds after its label: none
/// for a list read at a glance.
fn counted(count: usize) -> Option<usize> {
    (count >= COUNTED_FROM).then_some(count)
}

/// Names as one list, each in the code face and wrapped where the value
/// column ends.
fn names(t: &Tokens, items: &[String]) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    for (index, name) in items.iter().enumerate() {
        if index > 0 {
            job.append(", ", 0.0, text_format(sans(), t.color.text_faint));
        }
        job.append(name, 0.0, text_format(mono(), t.color.text));
    }
    job
}

/// A file's models by kind, in the order the file first defines one of
/// each: the kind, and its models' names as a list.
fn models(t: &Tokens, contents: &ModelFileContents) -> Vec<(&'static str, egui::text::LayoutJob)> {
    let mut kinds: Vec<(&'static str, Vec<String>)> = Vec::new();
    for (name, kind) in &contents.models {
        let kind = kind.display_name();
        match kinds.iter_mut().find(|(each, _)| *each == kind) {
            Some((_, of_kind)) => of_kind.push(name.clone()),
            None => kinds.push((kind, vec![name.clone()])),
        }
    }
    kinds
        .into_iter()
        .map(|(kind, of_kind)| (kind, names(t, &of_kind)))
        .collect()
}

/// `path` as the file in `folder` that reads it names it: from that
/// folder, in forward slashes; whole where it is somewhere else. A file
/// found on this computer comes back written as the system resolved it
/// (`\\?\C:\...`), so the two are also compared as they read.
fn as_named(folder: Option<&Path>, path: &Path) -> String {
    let Some(folder) = folder else {
        return display_source_path(path);
    };
    if let Ok(relative) = path.strip_prefix(folder) {
        return relative.to_string_lossy().replace('\\', "/");
    }
    let plain = |path: &Path| display_source_path(path).replace('\\', "/");
    let whole = plain(path);
    let folder = plain(folder);
    match whole
        .strip_prefix(folder.trim_end_matches('/'))
        .and_then(|rest| rest.strip_prefix('/'))
    {
        Some(relative) if !relative.is_empty() => relative.to_owned(),
        _ => display_source_path(path),
    }
}

/// The selected file's details, as Preferences states its settings: one
/// label column as wide as the widest label any file's details have, so
/// every value starts at one x whichever file is selected; each row a list
/// row tall, or as tall as its wrapped value; and a rule between rows, from
/// edge to edge. The band over the first row closes it above, and the
/// footer closes the last.
struct Details {
    label_width: f32,
    rows: usize,
}

impl Details {
    fn new(ui: &Ui) -> Self {
        let count = text_width(ui, WIDEST_COUNT, &sans());
        let widest = DETAIL_LABELS
            .iter()
            .map(|label| text_width(ui, label, &sans()) + NOTE_GAP + count)
            .fold(0.0, f32::max);
        Self {
            label_width: widest.ceil(),
            rows: 0,
        }
    }

    /// Where every value starts, from the body's left edge.
    fn value_left(&self) -> f32 {
        DIALOG_BODY_INSET + self.label_width + SETTING_GRID_GAP
    }

    fn value_width(&self, ui: &Ui) -> f32 {
        (ui.available_width() - self.value_left() - DIALOG_BODY_INSET).max(1.0)
    }

    /// One row with `room` of height under its rule: the rule, which the
    /// first row leaves to the band above it, and the label, with `count`
    /// faint after it, centred on the row's first line. Returns the row
    /// under its rule.
    fn frame(
        &mut self,
        ui: &mut Ui,
        label: &str,
        count: Option<usize>,
        room: f32,
        spoken: &str,
    ) -> (egui::Rect, egui::Response) {
        let t = Tokens::get(ui.ctx());
        let rule = if self.rows == 0 { 0.0 } else { 1.0 };
        self.rows += 1;
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), rule + room),
            egui::Sense::hover(),
        );
        let words = format!("{label}: {spoken}");
        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, &words));
        let painter = ui.painter();
        if rule > 0.0 {
            painter.hline(
                rect.x_range(),
                rect.top() + 0.5,
                egui::Stroke::new(1.0, t.color.border),
            );
        }
        let under = egui::Rect::from_min_max(egui::pos2(rect.left(), rect.top() + rule), rect.max);
        let middle = under.top() + line_height(&t) * 0.5;
        let drawn = painter.text(
            egui::pos2(under.left() + DIALOG_BODY_INSET, middle),
            egui::Align2::LEFT_CENTER,
            label,
            sans(),
            t.color.text_dim,
        );
        if let Some(count) = count {
            painter.text(
                egui::pos2(drawn.right() + NOTE_GAP, middle),
                egui::Align2::LEFT_CENTER,
                count.to_string(),
                sans(),
                t.color.text_faint,
            );
        }
        (under, response)
    }

    /// A row whose value is `job`'s words, wrapped to the value column;
    /// behind `mark`, hung in front of the words, where it states a
    /// problem.
    fn words(
        &mut self,
        ui: &mut Ui,
        label: &str,
        count: Option<usize>,
        mark: Option<Problem>,
        mut job: egui::text::LayoutJob,
    ) -> egui::Response {
        let t = Tokens::get(ui.ctx());
        let line = line_height(&t);
        job.wrap.max_width = self.value_width(ui);
        let galley = ui.painter().layout_job(job);
        let first = galley.rows.first().map_or(line, |row| row.height());
        let pad = ((line - first) * 0.5).max(0.0);
        let room = (galley.size().y + 2.0 * pad).max(line);
        let spoken = match mark {
            Some(problem) => problem.announce(galley.text()),
            None => galley.text().to_owned(),
        };
        let (under, response) = self.frame(ui, label, count, room, &spoken);
        let left = under.left() + self.value_left();
        if let Some(problem) = mark {
            paint_problem_mark(
                ui.painter(),
                egui::Rect::from_center_size(
                    egui::pos2(
                        left - PROBLEM_MARK_GAP - PROBLEM_MARK_SIDE * 0.5,
                        under.top() + line * 0.5,
                    ),
                    egui::Vec2::splat(PROBLEM_MARK_SIDE),
                ),
                problem,
            );
        }
        ui.painter()
            .galley(egui::pos2(left, under.top() + pad), galley, t.color.text);
        response
    }

    /// A row whose value is a line for each kind: the kind faint in a
    /// column of its own, and its names wrapped beside it.
    fn kinds(
        &mut self,
        ui: &mut Ui,
        label: &str,
        count: Option<usize>,
        kinds: Vec<(&str, egui::text::LayoutJob)>,
    ) {
        let t = Tokens::get(ui.ctx());
        let line = line_height(&t);
        let column = kinds
            .iter()
            .map(|(kind, _)| text_width(ui, kind, &sans()))
            .fold(0.0, f32::max)
            .ceil()
            + KIND_GAP;
        let width = (self.value_width(ui) - column).max(1.0);
        let galleys = kinds
            .into_iter()
            .map(|(kind, mut job)| {
                job.wrap.max_width = width;
                (kind, ui.painter().layout_job(job))
            })
            .collect::<Vec<_>>();
        let first_line =
            |galley: &egui::Galley| galley.rows.first().map_or(line, |row| row.height());
        let first = galleys
            .first()
            .map_or(line, |(_, galley)| first_line(galley));
        let pad = ((line - first) * 0.5).max(0.0);
        let body: f32 = galleys.iter().map(|(_, galley)| galley.size().y).sum();
        let room = (body + 2.0 * pad).max(line);
        let spoken = galleys
            .iter()
            .map(|(kind, galley)| format!("{kind}: {}", galley.text()))
            .collect::<Vec<_>>()
            .join("; ");
        let (under, _) = self.frame(ui, label, count, room, &spoken);
        let left = under.left() + self.value_left();
        let mut top = under.top() + pad;
        for (kind, galley) in galleys {
            let height = galley.size().y;
            ui.painter().text(
                egui::pos2(left, top + first_line(&galley) * 0.5),
                egui::Align2::LEFT_CENTER,
                kind,
                sans(),
                t.color.text_faint,
            );
            ui.painter()
                .galley(egui::pos2(left + column, top), galley, t.color.text);
            top += height;
        }
    }

    /// A row whose value is the control `control` draws, as wide as the
    /// grid's controls and [`CONTROL_CLEAR`] clear of the rules above and
    /// below it; `help` says what it chooses when the pointer rests on its
    /// label.
    fn control<R>(
        &mut self,
        ui: &mut Ui,
        label: &str,
        help: &str,
        control: impl FnOnce(&mut Ui) -> R,
    ) -> R {
        let t = Tokens::get(ui.ctx());
        let line = line_height(&t);
        let (under, response) = self.frame(ui, label, None, line, help);
        response.on_hover_text(help);
        let height = line - 2.0 * CONTROL_CLEAR;
        let value = egui::Rect::from_min_size(
            egui::pos2(
                under.left() + self.value_left(),
                under.top() + CONTROL_CLEAR,
            ),
            egui::vec2(self.value_width(ui).min(SETTING_CONTROL_WIDTH), height),
        );
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(value)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        child.spacing_mut().interact_size.y = height;
        control(&mut child)
    }

    /// Where the selected file is: its folder muted and its name in the
    /// primary text, shortened from the front when the column cannot hold
    /// it; whole on hover.
    fn location(&mut self, ui: &mut Ui, path: &Path) {
        let t = Tokens::get(ui.ctx());
        let whole = display_source_path(path);
        let shown = elide_path_front(ui, &whole, &sans(), self.value_width(ui));
        let name = file_name(path);
        let folder = shown.strip_suffix(&name).unwrap_or(&shown).to_owned();
        let mut job = egui::text::LayoutJob::default();
        job.append(&folder, 0.0, text_format(sans(), t.color.text_dim));
        job.append(&name, 0.0, text_format(sans(), t.color.text));
        let response = self.words(ui, "Location", None, None, job);
        if shown != whole {
            response.on_hover_text(whole);
        }
    }

    /// Why the selected file is not added, behind the warning's mark.
    fn refusal(&mut self, ui: &mut Ui, refused: &str) {
        let t = Tokens::get(ui.ctx());
        let mut job = egui::text::LayoutJob::default();
        job.append(refused, 0.0, text_format(sans(), t.color.text));
        self.words(ui, "Not added", None, Some(Problem::Warning), job);
    }
}

/// The height of one line of the details: a list row's, less its rule.
fn line_height(t: &Tokens) -> f32 {
    t.metrics.row_h - 1.0
}

fn mono() -> egui::FontId {
    theme::mono(tokens::FS_1, FontWeight::Regular)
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

fn text_width(ui: &Ui, text: &str, font: &egui::FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::WHITE)
        .size()
        .x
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
