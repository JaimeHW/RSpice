//! Add file…: model files read straight into the project.
//!
//! A simulator's model-library setup takes any file and a section, so an
//! engineer with a vendor's cards or a corpus deck's `.model` lines does not
//! first go through a library manager. Each file is read off the interface
//! thread with the same import the Models workspace runs, published to the
//! project as that workspace publishes it, at the end of the list, where
//! every test reads it. A file with `.lib` sections reads the section its
//! import selects (`tt`, or the first), which the row's Section cell
//! changes. Files are read through the same reader as Add model file….
//! Locate file… is the Models page's Locate…, so it is not here.
//!
//! A file that is not added says why, by name, where a refused plan edit
//! says it: the plan's status, the log and a toast.

use std::path::PathBuf;

use egui::{Context, Id};

use crate::product::ProjectId;
use crate::state::model_library::ModelLibrary;
use crate::state::model_library::file_reading::ModelFileReading;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;

/// The one read in flight, between the press that starts it and the frame
/// that finishes it. Session state of this page's picker, never the
/// project's.
#[derive(Clone)]
struct Reading {
    project: ProjectId,
    files: ModelFileReading,
}

fn slot() -> Id {
    Id::new("simulation.models.from-file")
}

fn current(ctx: &Context) -> Option<Reading> {
    ctx.data(|data| data.get_temp::<Reading>(slot()))
}

/// Why Add file… cannot be taken now, if it cannot.
pub(super) fn unavailable(ctx: &Context) -> Option<&'static str> {
    current(ctx).map(|_| "A model file is being read.")
}

/// What the picker offers.
const MODEL_SOURCE: crate::io::file_exchange::FileKind = crate::io::file_exchange::FileKind {
    label: "SPICE model source",
    extensions: rspice_core::netlist::MODEL_SOURCE_EXTENSIONS,
    subject: "The model file",
    fallback_name: "model file",
};

/// Ask for model files, as many as the reader picks, and start reading them.
pub(super) fn start_add(ctx: &Context, cx: &mut Cx<'_, SimulateFeature>) {
    let paths = crate::io::file_exchange::pick_source_paths(MODEL_SOURCE);
    start(ctx, cx, paths);
}

fn start(ctx: &Context, cx: &mut Cx<'_, SimulateFeature>, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let catalog = cx.model.model_library_manager.clone();
    let repaint = ctx.clone();
    let reader = ModelFileReading::start(paths, catalog, move || repaint.request_repaint());
    match reader {
        Ok(files) => {
            let reading = Reading {
                project: cx.model.workspace.content.project.id(),
                files,
            };
            ctx.data_mut(|data| data.insert_temp(slot(), reading));
        }
        Err(error) => cx
            .model
            .report_failure("Model files not read", error.to_string()),
    }
}

/// Add what a finished read produced, and say why each file it could not
/// add was not added.
pub(super) fn finish_read(ctx: &Context, cx: &mut Cx<'_, SimulateFeature>) {
    let Some(reading) = current(ctx) else {
        return;
    };
    let Some(reads) = reading.files.take() else {
        return;
    };
    ctx.data_mut(|data| data.remove::<Reading>(slot()));
    let same_project = reading.project == cx.model.workspace.content.project.id();
    let mut refused = Vec::new();
    for file in reads {
        let path = file.path;
        let read = file.outcome.and_then(|read| {
            read.library.ok_or_else(|| {
                "a Verilog-A file comes into the project through File > Import".to_owned()
            })
        });
        let file = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let added = if same_project {
            read.and_then(|library| add(cx, library))
        } else {
            Err("the project changed while it was read".to_owned())
        };
        // The file's name leads, as it is written.
        if let Err(error) = added {
            let why = error.trim().trim_end_matches('.');
            refused.push(format!("{file} was not added: {why}."));
        }
    }
    // What a read could not add is known only once it has read, and is one
    // notice for every file it names.
    if !refused.is_empty() {
        let title = if refused.len() == 1 {
            "Model file not added"
        } else {
            "Model files not added"
        };
        cx.model.report_failure(title, refused.join(" "));
    }
}

/// Put `library` in the project, after the other files, where every test
/// reads it.
fn add(cx: &mut Cx<'_, SimulateFeature>, library: ModelLibrary) -> Result<(), String> {
    let name = library.name.clone();
    let manager = &cx.model.model_library_manager;
    if let Some(held) = manager.get_library(&name) {
        return Err(if held.root_path == library.root_path {
            "it is already in the project".to_owned()
        } else {
            format!("a file named {name} is already in the project")
        });
    }
    let path = library
        .root_path
        .as_deref()
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let mut candidate = manager.clone();
    candidate.add_library(library);
    crate::workbench::app_state::design_history::publish_model_library_candidate(
        cx.model,
        candidate,
        &name,
        format!("import model source {path}"),
    )?;
    cx.state.models.show_library(name);
    Ok(())
}
