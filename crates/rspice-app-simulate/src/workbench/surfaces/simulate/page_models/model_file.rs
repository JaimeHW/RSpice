//! Add file… and Locate file…: model files read straight onto the test.
//!
//! A simulator's model-library setup takes any file and a section, so an
//! engineer with a vendor's cards or a corpus deck's `.model` lines does not
//! first go through a library manager. Each file is read off the interface
//! thread with the same import the Models workspace runs, published to the
//! project as that workspace publishes it, and added to the test in the same
//! gesture: at the end of the list for Add file…, in the row's place for
//! Locate file…. A file with `.lib` sections reads the section its import
//! selects (`tt`, or the first), which the row's Section cell changes.
//!
//! A file that is not added says why, by name, where a refused plan edit
//! says it: the plan's status, the log and a toast.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use egui::{Context, Id};

use crate::product::ProjectId;
use crate::state::model_library::ModelLibrary;
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::SimulateFeature;

use super::change_choices;

/// What reading one file produced: the library it became, or why it could
/// not be read.
type Read = (PathBuf, Result<ModelLibrary, String>);

/// What the files read are for.
#[derive(Clone)]
enum Purpose {
    /// Added at the end of the list.
    Add,
    /// The row of this library pointed at the file.
    Locate(String),
}

/// The one read in flight, between the press that starts it and the frame
/// that finishes it. Session state of this page's picker, never the
/// project's.
#[derive(Clone)]
struct Reading {
    purpose: Purpose,
    project: ProjectId,
    outcome: Arc<Mutex<Option<Vec<Read>>>>,
}

fn slot() -> Id {
    Id::new("simulation.models.from-file")
}

fn current(ctx: &Context) -> Option<Reading> {
    ctx.data(|data| data.get_temp::<Reading>(slot()))
}

/// Why Add file… and Locate file… cannot be taken now, if they cannot.
pub(super) fn unavailable(ctx: &Context) -> Option<&'static str> {
    current(ctx).map(|_| "A model file is being read.")
}

/// What the picker offers.
const MODEL_SOURCE: crate::io::file_exchange::FileKind = crate::io::file_exchange::FileKind {
    label: "SPICE model source",
    extensions: crate::state::pdk_config::MODEL_FILE_EXTENSIONS,
    subject: "The model file",
    fallback_name: "model file",
};

/// Ask for model files, as many as the reader picks, and start reading them.
pub(super) fn start_add(ctx: &Context, cx: &mut Cx<'_, SimulateFeature>) {
    let paths = crate::io::file_exchange::pick_source_paths(MODEL_SOURCE);
    start(ctx, cx, Purpose::Add, paths);
}

/// Ask for the file the row of `library` should name, and start reading it.
pub(super) fn start_locate(ctx: &Context, cx: &mut Cx<'_, SimulateFeature>, library: &str) {
    let paths = crate::io::file_exchange::pick_source_path(MODEL_SOURCE)
        .into_iter()
        .collect();
    start(ctx, cx, Purpose::Locate(library.to_owned()), paths);
}

fn start(ctx: &Context, cx: &mut Cx<'_, SimulateFeature>, purpose: Purpose, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let outcome = Arc::new(Mutex::new(None));
    let posted = Arc::clone(&outcome);
    let mut catalog = cx.model.model_library_manager.clone();
    // A row pointed at a file that moved reads it as the same library: the
    // copy it is read into holds no library of that name to clash with.
    if let Purpose::Locate(row) = &purpose {
        catalog.remove_library(row);
    }
    let repaint = ctx.clone();
    let reader = std::thread::Builder::new()
        .name("model-file-import".to_owned())
        .spawn(move || {
            // Each file into its own copy of the catalog, so one that fails
            // leaves nothing of itself in another's.
            let reads = paths
                .into_iter()
                .map(|path| {
                    let mut candidate = catalog.clone();
                    let library = candidate.load_library_file(&path, None).and_then(|name| {
                        candidate
                            .get_library(&name)
                            .cloned()
                            .ok_or_else(|| format!("its library {name} did not load"))
                    });
                    (path, library)
                })
                .collect::<Vec<_>>();
            if let Ok(mut slot) = posted.lock() {
                *slot = Some(reads);
            }
            repaint.request_repaint();
        });
    match reader {
        Ok(_) => {
            let reading = Reading {
                purpose,
                project: cx.model.workspace.content.project.id(),
                outcome,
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
    let Some(reads) = reading.outcome.lock().ok().and_then(|mut slot| slot.take()) else {
        return;
    };
    ctx.data_mut(|data| data.remove::<Reading>(slot()));
    let same_project = reading.project == cx.model.workspace.content.project.id();
    let mut refused = Vec::new();
    for (path, read) in reads {
        let file = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let added = if same_project {
            read.and_then(|library| add(cx, &reading.purpose, library))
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

/// Put `library` in the project as `purpose` says: a new file goes after
/// the others and every test reads it; a located file takes the place of the
/// row it was read for, and the open test's choice for that row follows it.
fn add(
    cx: &mut Cx<'_, SimulateFeature>,
    purpose: &Purpose,
    library: ModelLibrary,
) -> Result<(), String> {
    let name = library.name.clone();
    let manager = &cx.model.model_library_manager;
    match purpose {
        Purpose::Add => {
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
        }
        Purpose::Locate(row) => {
            if !row.eq_ignore_ascii_case(&name) && manager.get_library(&name).is_some() {
                return Err(format!("a file named {name} is already in the project"));
            }
            let place = manager
                .catalog()
                .library_order()
                .iter()
                .position(|listed| listed == row)
                .ok_or_else(|| format!("{row} is no longer in the project"))?;
            let mut candidate = manager.clone();
            candidate.remove_library(row);
            candidate.add_library(library);
            candidate.move_library(&name, place)?;
            crate::workbench::app_state::design_history::publish_model_library_set_candidate(
                cx.model,
                candidate,
                format!("Pointed {row} at {name}."),
            )?;
            if name != *row {
                change_choices(cx, format!("Pointed {row} at {name}."), |choices| {
                    for choice in choices.iter_mut() {
                        if choice.file.eq_ignore_ascii_case(row) {
                            choice.file.clone_from(&name);
                        }
                    }
                });
            }
        }
    }
    cx.state.models.show_library(name);
    Ok(())
}
