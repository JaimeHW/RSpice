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
//! Locate… is the Models workspace's, so it is not here. A browser's picker
//! hands over the files themselves, and the project keeps a copy of them.
//!
//! A file that is not added says why, by name, where a refused plan edit
//! says it: the plan's status, the log and a toast.

use crate::diagnostics::display_source_path;
use std::path::Path;

use egui::{Context, Id};

use crate::product::ProjectId;
use crate::state::model_library::ModelLibrary;
use crate::state::model_library::file_reading::ModelFileReading;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;
#[cfg(target_arch = "wasm32")]
use rspice_app_services::workbench::browser::model_files::ModelFilePick;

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

/// A browser's picker, until it hands the files over, and the project they
/// were asked for.
#[cfg(target_arch = "wasm32")]
#[derive(Clone)]
struct Picking {
    project: ProjectId,
    pick: ModelFilePick,
}

#[cfg(target_arch = "wasm32")]
fn picking_slot() -> Id {
    Id::new("simulation.models.from-browser")
}

fn current(ctx: &Context) -> Option<Reading> {
    ctx.data(|data| data.get_temp::<Reading>(slot()))
}

/// Why Add file… cannot be taken now, if it cannot.
pub(super) fn unavailable(ctx: &Context) -> Option<&'static str> {
    current(ctx).map(|_| "A model file is being read.")
}

/// What the picker offers.
#[cfg(not(target_arch = "wasm32"))]
const MODEL_SOURCE: crate::io::file_exchange::FileKind = crate::io::file_exchange::FileKind {
    label: "Model file",
    extensions: rspice_core::netlist::MODEL_SOURCE_EXTENSIONS,
    subject: "The model file",
    fallback_name: "model file",
};

/// Ask for model files, as many as the reader picks, and start reading them.
/// A browser hands them over once its own file picker closes.
pub(super) fn start_add(ctx: &Context, cx: &mut Cx<'_, SimulateFeature>) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let paths = crate::io::file_exchange::pick_source_paths(MODEL_SOURCE);
        if paths.is_empty() {
            return;
        }
        let catalog = cx.model.model_library_manager.clone();
        let repaint = ctx.clone();
        let reading = ModelFileReading::start(paths, catalog, move || repaint.request_repaint());
        keep(ctx, cx, reading);
    }
    #[cfg(target_arch = "wasm32")]
    {
        let picking = Picking {
            project: cx.model.workspace.content.project.id(),
            pick: ModelFilePick::files(rspice_core::netlist::MODEL_SOURCE_EXTENSIONS),
        };
        ctx.data_mut(|data| data.insert_temp(picking_slot(), picking));
    }
}

/// Start reading what the browser's picker handed over, once it has.
#[cfg(target_arch = "wasm32")]
fn read_picked(ctx: &Context, cx: &mut Cx<'_, SimulateFeature>) {
    let Some(picking) = ctx.data(|data| data.get_temp::<Picking>(picking_slot())) else {
        return;
    };
    let Some(picked) = picking.pick.take() else {
        return;
    };
    ctx.data_mut(|data| data.remove::<Picking>(picking_slot()));
    match picked {
        Ok(None) => {}
        Ok(Some(_)) if picking.project != cx.model.workspace.content.project.id() => {
            cx.model.report_failure(
                "Model files not added",
                "The project changed while the files were chosen. Choose them again.",
            );
        }
        Ok(Some(handed)) => {
            let catalog = cx.model.model_library_manager.clone();
            let repaint = ctx.clone();
            let reading = ModelFileReading::start_handed(handed, catalog, move || {
                repaint.request_repaint();
            });
            keep(ctx, cx, reading);
        }
        Err(error) => cx.model.report_failure("Model files not read", error),
    }
}

fn keep(
    ctx: &Context,
    cx: &mut Cx<'_, SimulateFeature>,
    reading: Result<ModelFileReading, String>,
) {
    match reading {
        Ok(files) => {
            let project = cx.model.workspace.content.project.id();
            ctx.data_mut(|data| data.insert_temp(slot(), Reading { project, files }));
        }
        Err(error) => cx.model.report_failure("Model files not read", error),
    }
}

/// Add what a finished read produced, and say why each file it could not
/// add was not added.
pub(super) fn finish_read(ctx: &Context, cx: &mut Cx<'_, SimulateFeature>) {
    #[cfg(target_arch = "wasm32")]
    read_picked(ctx, cx);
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
            read.and_then(|library| add(cx, library, &path))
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

/// Put `library`, read from the file at `path`, in the project, after the
/// other files, where every test reads it.
fn add(cx: &mut Cx<'_, SimulateFeature>, library: ModelLibrary, path: &Path) -> Result<(), String> {
    let name = library.name.clone();
    let manager = &cx.model.model_library_manager;
    if let Some(held) = manager.get_library(&name) {
        return Err(if held.root_path == library.root_path {
            "it is already in the project".to_owned()
        } else {
            format!("a file named {name} is already in the project")
        });
    }
    let mut candidate = manager.clone();
    candidate.add_library(library);
    crate::workbench::app_state::design_history::publish_model_library_candidate(
        cx.model,
        candidate,
        &name,
        format!("add model file {}", display_source_path(path)),
    )?;
    cx.state.models.show_library(name);
    Ok(())
}
