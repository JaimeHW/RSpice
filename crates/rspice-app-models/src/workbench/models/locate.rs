//! Locate…: one of the project's model files pointed at the file where it
//! now is.
//!
//! The Models page's Locate…, Simulate's Locate file… and Project >
//! Dependencies' Change… all come here, so a file is located the same way
//! whichever of them is pressed. The file chosen is read off the interface
//! thread under the library's own name and in its place in the project's
//! order, whatever the file is called, so every model a part binds to it and
//! every section a test chose of it still finds it. The project takes it as
//! one step of Undo.
//!
//! A foundry kit moves as a tree. When other linked files the project cannot
//! find where it read them are where the same move puts them, a question
//! offers to locate them too, as one more step of Undo.

use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use egui::{Context, RichText, Ui};

use crate::diagnostics::{LogSeverity, LogSource};
use crate::product::ProjectId;
use crate::state::model_library::{ModelLibraryManager, ModelSourceAuthority};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{Dialog, DialogChoice, DialogSize};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::publish_model_library_set_candidate;
use crate::workbench::design_system::{Fact, fact_rows};
use crate::workbench::framework::feature::Cx;
use crate::workbench::models::ModelsFeature;

/// What Locate… keeps between frames: the read in flight, then the question
/// about the other files the same move found.
#[derive(Debug, Clone, Default)]
pub struct LocateState {
    reading: Option<Reading>,
    offer: Option<Offer>,
}

impl LocateState {
    /// Whether the question about the other files is up.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.offer.is_some()
    }

    /// Whether a file is being read for Locate….
    #[must_use]
    pub const fn is_reading(&self) -> bool {
        self.reading.is_some()
    }
}

/// What the read answers: the project's model files with every file read
/// where it now is, or why not.
type Answer = Arc<Mutex<Option<Result<ModelLibraryManager, String>>>>;

/// One library and the file it is pointed at.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Move {
    library: String,
    /// Where the project read it before, when it was read from a file.
    from: Option<PathBuf>,
    to: PathBuf,
}

/// A read in flight, and what it was started against: a project or a
/// catalogue that moved since takes nothing from it.
#[derive(Debug, Clone)]
struct Reading {
    moves: Vec<Move>,
    /// The files are the question's: located the same way as one before
    /// them, so no question follows them.
    followed: bool,
    project: ProjectId,
    revision: u64,
    catalog: [u64; 2],
    answer: Answer,
}

/// The other files the same move found: the file located, the folder it
/// left, the folder that took its place, and each file found there.
#[derive(Debug, Clone)]
struct Offer {
    /// The name of the located file where the project read it before.
    located: String,
    from: PathBuf,
    to: PathBuf,
    moves: Vec<Move>,
}

impl ModelsFeature {
    /// Locate… for the project's model file `library`: ask where the file
    /// is now, and read it from there. Why it cannot be located is said on
    /// the status bar.
    pub fn locate_model_file(cx: &mut Cx<'_, ModelsFeature>, library: &str) {
        if let Some(refusal) = cx.model.model_file_locate_refusal(library) {
            cx.wb.prompt(refusal);
            return;
        }
        if cx.state.locate.is_reading()
            || cx.state.models_view.model_import_in_progress
            || cx.state.model_files.is_open()
        {
            cx.wb.prompt(super::pdk_workflow::MODEL_OPERATION_RUNNING);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(to) =
                crate::io::file_exchange::pick_source_path(super::model_files::MODEL_FILE)
            else {
                return;
            };
            if let Some(held) = cx
                .model
                .model_library_manager
                .lookup_order()
                .into_iter()
                .find(|held| held.name != library && held.root_path.as_deref() == Some(&to))
            {
                cx.wb.prompt(format!(
                    "{} is already in the project as {}.",
                    file_name(&to),
                    held.name
                ));
                return;
            }
            let from = cx
                .model
                .model_library_manager
                .get_library(library)
                .and_then(|held| held.root_path.clone());
            start(
                cx,
                vec![Move {
                    library: library.to_owned(),
                    from,
                    to,
                }],
                false,
            );
        }
    }

    /// Take a finished read into the project, and ask about the other files
    /// the same move found while the question is up.
    pub(in crate::workbench) fn show_locate(cx: &mut Cx<'_, ModelsFeature>, ctx: &Context) {
        take_read(cx, ctx);
        show_offer(cx, ctx);
    }
}

/// Read every file of `moves` off the interface thread.
fn start(cx: &mut Cx<'_, ModelsFeature>, moves: Vec<Move>, followed: bool) {
    let mut candidate = cx.model.model_library_manager.clone();
    let answer = Answer::default();
    let slot = Arc::clone(&answer);
    let reads = moves.clone();
    rspice_app_services::workbench::platform::spawn_or_inline(move || {
        let read = reads
            .iter()
            .try_for_each(|each| {
                candidate
                    .read_library_file_as(&each.library, &each.to, None)
                    .map_err(|error| {
                        let why = error.trim().trim_end_matches('.');
                        format!("{} was not located: {why}.", file_name(&each.to))
                    })
            })
            .map(|()| candidate);
        if let Ok(mut slot) = slot.lock() {
            *slot = Some(read);
        }
    });
    cx.state.locate.reading = Some(Reading {
        moves,
        followed,
        project: cx.model.workspace.content.project.id(),
        revision: cx.model.workspace.content.project.revision().get(),
        catalog: cx.model.model_library_manager.content_stamp(),
        answer,
    });
}

/// Put what a finished read produced in the project, as one step of Undo,
/// or say why not; then find the other files the same move puts where they
/// now are.
fn take_read(cx: &mut Cx<'_, ModelsFeature>, ctx: &Context) {
    let Some(reading) = &cx.state.locate.reading else {
        return;
    };
    let answer = reading.answer.lock().ok().and_then(|mut slot| slot.take());
    let Some(answer) = answer else {
        // The answer arrives without a pointer moving.
        ctx.request_repaint_after(std::time::Duration::from_millis(50));
        return;
    };
    let Some(reading) = cx.state.locate.reading.take() else {
        return;
    };
    let title = if reading.moves.len() == 1 {
        "Model file not located"
    } else {
        "Model files not located"
    };
    let current = reading.project == cx.model.workspace.content.project.id()
        && reading.revision == cx.model.workspace.content.project.revision().get()
        && reading.catalog == cx.model.model_library_manager.content_stamp();
    if !current {
        cx.model.report_failure(
            title,
            "The project changed while the file was read, so nothing was changed.",
        );
        return;
    }
    let candidate = match answer {
        Ok(candidate) => candidate,
        Err(error) => {
            cx.model.report_failure(title, error);
            return;
        }
    };
    let (said, step) = match reading.moves.as_slice() {
        [one] => (
            format!("Located {} at {}.", one.library, shown(&one.to)),
            format!("locate model file {}", one.library),
        ),
        many => (
            format!("Located {} model files.", many.len()),
            format!("locate {} model files", many.len()),
        ),
    };
    let published = if cx.platform.project_lifecycle.is_open() {
        publish_model_library_set_candidate(cx.model, candidate, step).map(|_| ())
    } else {
        cx.model.model_library_manager = candidate;
        Ok(())
    };
    if let Err(error) = published {
        cx.model.report_failure(title, error);
        return;
    }
    cx.model
        .record(LogSeverity::Info, LogSource::Studio, said.clone());
    cx.wb.prompt(said);
    // Locating is an event: what the files hold on disk is looked at again
    // now, so every place that lists them says where they stand.
    cx.model.look_at_model_files();
    if !reading.followed
        && let [one] = reading.moves.as_slice()
        && let Some(from) = &one.from
    {
        cx.state.locate.offer = offer(cx.model, &one.library, from, &one.to);
    }
}

/// The other linked files the project cannot find where it read them that
/// are where the move from `from` to `to` puts them, if there are any.
fn offer(model: &Model, library: &str, from: &Path, to: &Path) -> Option<Offer> {
    let (old, new) = moved_folders(from, to)?;
    let moves = model
        .model_library_manager
        .lookup_order()
        .into_iter()
        .filter(|other| {
            other.name != library
                && matches!(other.source_authority, ModelSourceAuthority::External)
        })
        .filter_map(|other| {
            let root = other.root_path.as_deref()?;
            let moved = new.join(root.strip_prefix(&old).ok()?);
            (!root.is_file() && moved.is_file()).then(|| Move {
                library: other.name.clone(),
                from: Some(root.to_path_buf()),
                to: moved,
            })
        })
        .collect::<Vec<_>>();
    (!moves.is_empty()).then(|| Offer {
        located: file_name(from),
        from: old,
        to: new,
        moves,
    })
}

/// The move a located file made: the folder its old path left and the one
/// that took its place, found from the folders and name both paths end in,
/// which a kit moved as a tree keeps. A file found under another name moved
/// from its own folder to the new file's.
fn moved_folders(from: &Path, to: &Path) -> Option<(PathBuf, PathBuf)> {
    let old = from.components().collect::<Vec<_>>();
    let new = to.components().collect::<Vec<_>>();
    let shared = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take_while(|(old, new)| old == new)
        .count()
        .max(1);
    let base = |parts: &[Component<'_>]| -> Option<PathBuf> {
        let kept = parts.get(..parts.len().checked_sub(shared)?)?;
        (!kept.is_empty()).then(|| kept.iter().collect())
    };
    let (old, new) = (base(&old)?, base(&new)?);
    (old != new).then_some((old, new))
}

/// The question about the other files the same move found, while it is up.
fn show_offer(cx: &mut Cx<'_, ModelsFeature>, ctx: &Context) {
    let Some(offer) = &cx.state.locate.offer else {
        return;
    };
    let count = offer.moves.len();
    let located = &offer.located;
    let (description, title, primary) = if count == 1 {
        (
            format!(
                "One more model file is missing from the folder {located} was in. A file with \
                 the same name is in its new folder."
            ),
            "Locate another model file",
            "Locate 1 file".to_owned(),
        )
    } else {
        (
            format!(
                "{count} more model files are missing from the folder {located} was in. Files \
                 with the same names are in its new folder."
            ),
            "Locate other model files",
            format!("Locate {count} files"),
        )
    };
    // The move first, then each file and where it is now.
    let found = [
        ("From".to_owned(), shown(&offer.from)),
        ("To".to_owned(), shown(&offer.to)),
    ]
    .into_iter()
    .chain(
        offer
            .moves
            .iter()
            .map(|each| (each.library.clone(), shown(&each.to))),
    )
    .collect::<Vec<_>>();
    let choice = Dialog::new(title, primary)
        .description(description.clone())
        .size(DialogSize::Confirmation)
        .secondary("Cancel")
        .show(ctx, |ui| offer_body(ui, &description, &found));
    match choice {
        DialogChoice::Primary => {
            if let Some(offer) = cx.state.locate.offer.take() {
                start(cx, offer.moves, true);
            }
        }
        DialogChoice::Secondary | DialogChoice::Ghost | DialogChoice::Cancelled => {
            cx.state.locate.offer = None;
        }
        DialogChoice::None => {}
    }
}

/// What the question says, the move, and each file it would locate with
/// where.
fn offer_body(ui: &mut Ui, description: &str, found: &[(String, String)]) {
    let t = Tokens::get(ui.ctx());
    ui.label(
        RichText::new(description)
            .font(theme::sans(tokens::FS_2, FontWeight::Regular))
            .color(t.color.text_dim),
    );
    ui.add_space(tokens::SP_3);
    let facts = found
        .iter()
        .map(|(library, path)| Fact::path(library, path))
        .collect::<Vec<_>>();
    fact_rows(ui, &facts);
}

/// `path` as a reader writes it, without the `\\?\` a Windows path read
/// back from the system carries.
fn shown(path: &Path) -> String {
    let whole = path.display().to_string();
    if let Some(share) = whole.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{share}");
    }
    whole
        .strip_prefix(r"\\?\")
        .map_or_else(|| whole.clone(), str::to_owned)
}

/// The last part of `path`, or all of it when it has none.
fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}
