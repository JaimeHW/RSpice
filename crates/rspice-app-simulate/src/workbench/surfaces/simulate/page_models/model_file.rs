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
use crate::workbench::simulate::{SimulateFeature, record_plan_refusal};

use super::{ModelBindingAction, apply_model_binding_action};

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
        Err(error) => record_plan_refusal(cx, format!("The model files were not read: {error}")),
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
        if let Err(error) = added {
            record_plan_refusal(cx, format!("{file} was not added: {error}"));
        }
    }
}

/// Publish `library` to the project unless the project already holds it as
/// read, and put it on the test as `purpose` says.
fn add(
    cx: &mut Cx<'_, SimulateFeature>,
    purpose: &Purpose,
    library: ModelLibrary,
) -> Result<(), String> {
    let name = library.name.clone();
    let listed = |cx: &Cx<'_, SimulateFeature>, name: &str| {
        cx.model
            .sim_setup
            .model_bindings
            .iter()
            .any(|binding| binding.library_name.eq_ignore_ascii_case(name))
    };
    let replaces = matches!(purpose, Purpose::Locate(row) if row.eq_ignore_ascii_case(&name));
    if listed(cx, &name) && !replaces {
        let same_file = cx
            .model
            .model_library_manager
            .get_library(&name)
            .is_some_and(|held| held.root_path == library.root_path);
        return Err(if same_file {
            "it is already on the list".to_owned()
        } else {
            format!("a file named {name} is already on the list")
        });
    }
    if cx.model.model_library_manager.get_library(&name) != Some(&library) {
        let mut candidate = cx.model.model_library_manager.clone();
        let path = library
            .root_path
            .as_deref()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        candidate.add_library(library);
        crate::workbench::app_state::design_history::publish_model_library_candidate(
            cx.model,
            candidate,
            &name,
            format!("import model source {path}"),
        )?;
    }
    let before = cx.model.sim_setup.model_bindings.clone();
    let action = match purpose {
        Purpose::Add => ModelBindingAction::Attach(name.clone()),
        Purpose::Locate(row) => ModelBindingAction::Repoint {
            library: row.clone(),
            to: name.clone(),
        },
    };
    apply_model_binding_action(cx, action);
    let landed = cx.model.sim_setup.model_bindings != before
        || matches!(purpose, Purpose::Locate(_)) && listed(cx, &name);
    if landed {
        Ok(())
    } else {
        Err(format!(
            "its library {name} was read, but the test refused it: {}",
            cx.model.analysis_lifecycle_status.message()
        ))
    }
}
