//! Add model file…: the model files an engineer picks or drops, read off the
//! interface thread, listed on one sheet with what each holds, and added to
//! the project's models.
//!
//! The toolbar, the File menu, the palette and a drop on the Models page or
//! the Design canvas all start the same reading. The sheet opens at once and
//! says how many files are read while the reader works; Cancel stops it. Once
//! read, each file shows its models, subcircuits, sections, Verilog-A modules,
//! the files it reads and every definition a run passes over, with its line
//! and why, and whether the project keeps a copy of it or links to it where
//! it is: a file on its own is copied, a process library that reads other
//! files or has sections is linked, and the engineer can say otherwise. Add
//! puts every file that was read into the project.

use std::path::{Path, PathBuf};

use egui::{Context, Ui};

use crate::diagnostics::{LogSeverity, LogSource};
use crate::state::model_library::file_reading::{ModelFileRead, ModelFileReading};
use crate::ui::widgets::table::{Cell, Column, DataTable, TableState};
use crate::ui::widgets::{Dialog, DialogChoice, DialogSize, DialogTransactionTone, choice_row};
use crate::workbench::app_state::design_history::publish_model_library_candidate;
use crate::workbench::design_system::{WorkbenchIcon, empty_state};
use crate::workbench::framework::feature::Cx;
use crate::workbench::models::ModelsFeature;

/// The files a model file is written under, for the picker: SPICE and
/// Spectre model sources, and Verilog-A. The picker offers every file too.
#[cfg(not(target_arch = "wasm32"))]
const MODEL_FILE: crate::io::file_exchange::FileKind = crate::io::file_exchange::FileKind {
    label: "Model file",
    extensions: &[
        "lib", "sub", "mod", "model", "inc", "scs", "ngspice", "sp", "spi", "spice", "cir", "ckt",
        "txt", "va", "vams",
    ],
    subject: "The model file",
    fallback_name: "model file",
};

/// What Add model file… keeps between frames: the reading in flight, then
/// the files it read, until the sheet is closed.
#[derive(Debug, Clone, Default)]
pub struct ModelFilesState {
    /// Add model file… was taken in a browser: its file picker opens at the
    /// next dialog step, which has the context it reads through.
    pub(super) pick_requested: bool,
    reading: Option<ModelFileReading>,
    read: Option<Vec<ModelFileRead>>,
    /// For each file read, whether the project keeps a copy of it.
    copied: Vec<bool>,
    files: TableState,
    contents: TableState,
}

impl ModelFilesState {
    /// Whether the sheet is up: files are being read, or wait to be added.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.reading.is_some() || self.read.is_some()
    }

    /// Whether the files are read and the sheet lists them.
    #[must_use]
    pub const fn is_read(&self) -> bool {
        self.read.is_some()
    }
}

/// One row of a file's contents on the sheet.
struct Held {
    kind: &'static str,
    name: String,
    note: String,
}

impl ModelsFeature {
    /// Add model file…: ask for model files, as many as the engineer picks,
    /// and read them for the sheet. A browser reads them through its own
    /// file picker, at the next dialog step.
    pub(in crate::workbench) fn add_model_files(cx: &mut Cx<'_, ModelsFeature>) {
        #[cfg(target_arch = "wasm32")]
        {
            cx.state.model_files.pick_requested = true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let paths = crate::io::file_exchange::pick_source_paths(MODEL_FILE);
            Self::read_model_files(cx, paths);
        }
    }

    /// Read `paths` for the sheet, off the interface thread: picked, or
    /// dropped on the Models page or the Design canvas. A path with no file
    /// is said at once and not read.
    pub fn read_model_files(cx: &mut Cx<'_, ModelsFeature>, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        if cx.state.model_files.is_open() || cx.state.models_view.model_import_in_progress {
            cx.wb.prompt(super::pdk_workflow::MODEL_OPERATION_RUNNING);
            return;
        }
        if cx.model.safe_mode.project_read_only() {
            cx.wb
                .prompt("Model files cannot be added while the project is open read-only.");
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
        match ModelFileReading::start(paths, cx.model.model_library_manager.clone(), || {}) {
            Ok(reading) => {
                cx.state.model_files.reading = Some(reading);
                cx.state.model_files.files = TableState::default();
            }
            Err(error) => cx.model.report_failure("Model files not read", error),
        }
    }

    /// Take a finished reading onto the sheet, and draw the sheet while it
    /// is up.
    pub(in crate::workbench) fn show_model_file_sheet(
        cx: &mut Cx<'_, ModelsFeature>,
        ctx: &Context,
    ) {
        if std::mem::take(&mut cx.state.model_files.pick_requested) {
            Self::start_model_source_import(cx, ctx);
        }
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
                        file.outcome
                            .as_ref()
                            .is_ok_and(|read| read.contents.copied_by_default())
                    })
                    .collect();
                // The contents below are the selected file's, so one is.
                state.files.select(0, None);
                state.read = Some(read);
            }
        }
        if !state.is_open() {
            return;
        }
        let progress = state.reading.as_ref().map(ModelFileReading::progress);
        if progress.is_some() {
            // The count moves and the files arrive without a pointer moving.
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        let addable = state
            .read
            .as_ref()
            .is_some_and(|read| read.iter().any(|file| file.outcome.is_ok()));
        let mut dialog = Dialog::new("Add model files", "Add")
            .description(
                "Each file is listed with what a run reads from it, and the Add button brings them into the project.",
            )
            .size(DialogSize::Transaction)
            .primary_enabled(addable)
            .ghost("Cancel");
        if let Some((done, total)) = progress {
            dialog = dialog.transaction_state(
                DialogTransactionTone::Progress,
                "Reading model files",
                format!("{done} of {total} files read."),
            );
        }
        let choice = dialog.show(ctx, |ui| sheet_body(ui, state));
        match choice {
            DialogChoice::Primary => add_read_files(cx),
            DialogChoice::Ghost | DialogChoice::Cancelled => {
                let state = &mut cx.state.model_files;
                if let Some(reading) = state.reading.take() {
                    reading.cancel();
                }
                state.read = None;
            }
            DialogChoice::Secondary | DialogChoice::None => {}
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn counted(count: usize, one: &str, many: &str) -> Option<String> {
    match count {
        0 => None,
        1 => Some(format!("1 {one}")),
        _ => Some(format!("{count} {many}")),
    }
}

/// What a file holds, in a few words, for its row.
fn summary(file: &ModelFileRead) -> String {
    let read = match &file.outcome {
        Ok(read) => read,
        Err(error) => return format!("Not read: {error}"),
    };
    let contents = &read.contents;
    let parts = [
        counted(contents.models.len(), "model", "models"),
        counted(contents.subcircuits.len(), "subcircuit", "subcircuits"),
        counted(contents.sections.len(), "section", "sections"),
        counted(
            contents.veriloga_modules.len(),
            "Verilog-A module",
            "Verilog-A modules",
        ),
        counted(
            contents.skipped.len(),
            "skipped definition",
            "skipped definitions",
        ),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    if parts.is_empty() {
        "Nothing a run reads".to_owned()
    } else {
        parts.join(", ")
    }
}

/// The rows the sheet lists for what `file` holds.
fn held(file: &ModelFileRead) -> Vec<Held> {
    let Ok(read) = &file.outcome else {
        return Vec::new();
    };
    let contents = &read.contents;
    let mut rows = Vec::new();
    rows.extend(contents.sections.iter().map(|section| Held {
        kind: "Section",
        name: section.clone(),
        note: String::new(),
    }));
    rows.extend(contents.models.iter().map(|(name, model_type)| Held {
        kind: "Model",
        name: name.clone(),
        note: model_type.display_name().to_owned(),
    }));
    rows.extend(contents.subcircuits.iter().map(|name| Held {
        kind: "Subcircuit",
        name: name.clone(),
        note: String::new(),
    }));
    rows.extend(contents.veriloga_modules.iter().map(|name| Held {
        kind: "Verilog-A module",
        name: name.clone(),
        note: String::new(),
    }));
    rows.extend(contents.includes.iter().map(|(depth, path)| Held {
        kind: "Reads",
        name: format!(
            "{}{}",
            "  ".repeat(depth.saturating_sub(1)),
            file_name(path)
        ),
        note: path.display().to_string(),
    }));
    rows.extend(contents.skipped.iter().map(|skipped| {
        let place = match (&skipped.file, skipped.line) {
            (Some(file), Some(line)) => format!("{} line {line}: ", file_name(file)),
            (None, Some(line)) => format!("Line {line}: "),
            _ => String::new(),
        };
        Held {
            kind: "Skipped",
            name: skipped
                .name
                .clone()
                .unwrap_or_else(|| "(unnamed)".to_owned()),
            note: format!("{place}{}", skipped.reason),
        }
    }));
    rows
}

fn sheet_body(ui: &mut Ui, state: &mut ModelFilesState) {
    let Some(read) = state.read.as_ref() else {
        empty_state(
            ui,
            WorkbenchIcon::Refresh,
            "No file read yet",
            "Each file is listed here once it is read.",
        );
        return;
    };
    let file_columns = [
        Column::name("File", 180.0),
        Column::reading("Holds", 260.0),
        Column::words("Kept", 150.0),
    ];
    let summaries = read.iter().map(summary).collect::<Vec<_>>();
    let copied = &mut state.copied;
    let response = DataTable::new("models.model-files.files", &file_columns, read.len())
        .state(&mut state.files)
        .standard_rows()
        .max_height(180.0)
        .show(ui, |index| {
            let kept = match &read[index].outcome {
                Ok(file) if file.library.is_some() => {
                    if copied.get(index).copied().unwrap_or(false) {
                        "Copied"
                    } else {
                        "Linked"
                    }
                }
                Ok(_) => "Made into a cell",
                Err(_) => "Not added",
            };
            vec![
                Cell::text(file_name(&read[index].path)),
                Cell::text(summaries[index].clone()),
                Cell::text(kept),
            ]
        });
    let selected = response
        .clicked
        .or_else(|| state.files.selected_row())
        .unwrap_or(0)
        .min(read.len().saturating_sub(1));
    let rows = held(&read[selected]);
    ui.add_space(8.0);
    if read[selected]
        .outcome
        .as_ref()
        .is_ok_and(|file| file.library.is_some())
        && let Some(copy) = copied.get_mut(selected)
    {
        let mut choice = usize::from(!*copy);
        if choice_row(
            ui,
            "Keep",
            &["Copy into project", "Link by path"],
            &mut choice,
        ) {
            *copy = choice == 0;
        }
    }
    if rows.is_empty() {
        empty_state(
            ui,
            WorkbenchIcon::Netlist,
            &file_name(&read[selected].path),
            &summaries[selected],
        );
        return;
    }
    let content_columns = [
        Column::words("Holds", 120.0),
        Column::name("Name", 180.0),
        Column::reading("Notes", 240.0),
    ];
    DataTable::new("models.model-files.contents", &content_columns, rows.len())
        .state(&mut state.contents)
        .standard_rows()
        .max_height(320.0)
        .show(ui, |index| {
            let row = &rows[index];
            vec![
                Cell::text(row.kind),
                Cell::code(row.name.clone()),
                Cell::text(row.note.clone()),
            ]
        });
}

/// Add every file the sheet read into the project, each as a model library
/// of its own, and say which were not added and why.
fn add_read_files(cx: &mut Cx<'_, ModelsFeature>) {
    let Some(read) = cx.state.model_files.read.take() else {
        return;
    };
    let copied = std::mem::take(&mut cx.state.model_files.copied);
    let mut added = Vec::new();
    let mut veriloga = Vec::new();
    for (index, file) in read.into_iter().enumerate() {
        let name = file_name(&file.path);
        let library = match file.outcome {
            Ok(read) => read.library,
            Err(error) => {
                cx.model.record(
                    LogSeverity::Warning,
                    LogSource::Studio,
                    format!("{name} was not added: {error}"),
                );
                continue;
            }
        };
        let Some(library) = library else {
            veriloga.push(file.path);
            continue;
        };
        let library_name = library.name.clone();
        let mut candidate = cx.model.model_library_manager.clone();
        candidate.add_library(library);
        if copied.get(index).copied().unwrap_or(false)
            && let Err(error) = candidate.copy_library_into_project(&library_name)
        {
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
                format!("add model file {}", file.path.display()),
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
        cx.wb
            .outbox
            .push(crate::workbench::framework::requests::ImportVerilogAFiles { files: veriloga });
    }
    if !added.is_empty() {
        let receipt = format!("Added {}.", added.join(", "));
        cx.model
            .record(LogSeverity::Info, LogSource::Studio, receipt.clone());
        cx.state.models_view.action_receipt = Some(Ok(receipt));
    }
}
