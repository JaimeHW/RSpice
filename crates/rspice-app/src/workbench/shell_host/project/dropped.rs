//! A file dropped on the window opens through the route File > Open takes
//! for it, wherever it lands: the launcher, the landing or any workspace. A
//! project opens with the review of the unsaved work it would replace; a
//! schematic opens on the start screen or comes into the open project as a
//! cell view; a SPICE deck opens as a netlist project or comes into the open
//! one; a Verilog-A source comes into the open project as cells, through the
//! import, on any page, and is never opened as a deck. A deck on the Netlist
//! page is left to that page. Model files dropped on the Models
//! page or the Design canvas are read for Add model file…, and one dropped
//! on its sheet joins the files there.

use std::path::Path;

use egui::Context;
use rspice_app_code::workbench::code::commands::{DroppedFile, SourceRequest};

use crate::workbench::RSpiceApp;
use crate::workbench::shell_host::project::launcher::dismiss_launcher;
use rspice_app_models::workbench::models::ModelsFeature;
use rspice_app_state::state::model_library::file_reading::HandedModelFiles;
use rspice_app_state::workbench::workspace::Workspace;

/// What a dropped file is, by its extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dropped {
    Project,
    Schematic,
    Deck,
    /// A Verilog, Verilog-A or Verilog-AMS source: the import makes cells of
    /// it.
    VerilogA,
    /// Nothing the shell opens: a page may take it.
    Other,
}

impl Dropped {
    /// Whether the file may be a model file: a deck is one where model files
    /// are dropped, and so is a Verilog-A source, which Add model files
    /// makes cells of.
    const fn may_hold_models(self) -> bool {
        matches!(self, Self::Deck | Self::VerilogA | Self::Other)
    }
}

fn kind_of(file: &DroppedFile) -> Dropped {
    let extension = Path::new(&name_of(file))
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("rspiceproj") => Dropped::Project,
        Some("rsch") => Dropped::Schematic,
        Some("cir" | "sp" | "spice" | "net" | "ckt") => Dropped::Deck,
        _ if rspice_app_state::state::ViewType::of_hdl_root(&name_of(file)).is_some() => {
            Dropped::VerilogA
        }
        _ => Dropped::Other,
    }
}

/// The dropped file's name: the one the drop carries, else its path's.
fn name_of(file: &DroppedFile) -> String {
    (!file.name.trim().is_empty())
        .then(|| file.name.clone())
        .or_else(|| {
            file.path
                .as_deref()
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_default()
}

/// Native egui drops give an absolute path. Keep it for the normal file
/// workflow, including its checks and background reads. A name-only handle
/// supplies its own bytes, as in a replay of a browser drop.
#[cfg(not(target_arch = "wasm32"))]
fn take_drop(ctx: &Context) -> Vec<DroppedFile> {
    ctx.input_mut(|input| std::mem::take(&mut input.raw.dropped_files))
        .into_iter()
        .map(|handle| {
            let path = handle.path();
            if path.is_absolute() {
                DroppedFile {
                    path: Some(path.to_owned()),
                    name: String::new(),
                    bytes: None,
                }
            } else {
                DroppedFile {
                    path: None,
                    name: path.to_string_lossy().into_owned(),
                    bytes: handle.bytes().ok().map(Into::into),
                }
            }
        })
        .collect()
}

/// A browser exposes the handles together but the bytes arrive later. Keep
/// one batch intact so a Verilog-A root and its includes reach one import.
/// Deliver batches in drop order, even if a later read finishes first.
#[cfg(target_arch = "wasm32")]
fn take_drop(ctx: &Context) -> Vec<DroppedFile> {
    use std::collections::VecDeque;
    use std::sync::{Arc, OnceLock};

    type Pending = VecDeque<Arc<OnceLock<Vec<DroppedFile>>>>;
    let id = egui::Id::new("rspice.browser.drops");
    let handles = ctx.input_mut(|input| std::mem::take(&mut input.raw.dropped_files));
    if !handles.is_empty() {
        let slot = Arc::new(OnceLock::new());
        ctx.data_mut(|data| {
            data.get_temp_mut_or_default::<Pending>(id)
                .push_back(slot.clone())
        });
        let ctx = ctx.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let mut files = Vec::with_capacity(handles.len());
            for handle in handles {
                files.push(DroppedFile {
                    path: None,
                    name: handle.path().to_string_lossy().into_owned(),
                    bytes: handle.bytes_async().await.ok().map(Into::into),
                });
            }
            let _ = slot.set(files);
            ctx.request_repaint();
        });
    }
    let (files, more) = ctx
        .data_mut(|data| {
            let pending = data.get_temp_mut_or_default::<Pending>(id);
            let ready = pending.front()?.get()?.clone();
            pending.pop_front();
            Some((
                ready,
                pending.front().is_some_and(|next| next.get().is_some()),
            ))
        })
        .unwrap_or_default();
    if more {
        ctx.request_repaint();
    }
    files
}

/// Open what was dropped on the window this frame, if the shell opens it,
/// before any page draws: a page that takes drops never sees a project or a
/// schematic as one of its own files.
pub(crate) fn open_dropped_file(ctx: &Context, app: &mut RSpiceApp) {
    let dropped = take_drop(ctx);
    if dropped.is_empty() {
        return;
    }
    let kinds: Vec<Dropped> = dropped.iter().map(kind_of).collect();
    if app.state.models.model_files.takes_dropped_files() {
        if kinds.iter().all(|kind| kind.may_hold_models()) {
            read_model_files(app, &dropped);
        }
        return;
    }
    if app.state.application_modal_open() {
        return;
    }
    let project_open = app.state.platform.project_lifecycle.is_open();
    let start_screen = !project_open || app.state.project.project_launcher_open;
    if !start_screen && model_files_dropped(app, &dropped, &kinds) {
        return;
    }
    // A Verilog-A source becomes cells of the open project wherever it is
    // dropped, with the files dropped beside it, which it may include; it is
    // never a deck, on the Netlist page or anywhere else.
    if !start_screen && kinds.contains(&Dropped::VerilogA) {
        let messages = app.state.workbench.messages();
        let state = &mut app.state;
        rspice_app_code::workbench::surfaces::veriloga::import_dropped_veriloga_files(
            &mut state.model,
            &mut state.code.source_editing.veriloga,
            &dropped,
            messages,
        );
        return;
    }
    // Keep the Netlist page's normal after-draw transaction. A drop is
    // consumed only once, including when a frame needs a second layout pass.
    if !start_screen
        && app.state.workbench.workspace == Workspace::Netlist
        && kinds
            .iter()
            .all(|kind| matches!(kind, Dropped::Deck | Dropped::Other))
    {
        app.state
            .workbench
            .outbox
            .push(SourceRequest::OpenDroppedDeck(dropped));
        return;
    }
    if kinds
        .iter()
        .all(|kind| matches!(kind, Dropped::VerilogA | Dropped::Other))
    {
        // The start screen has no page that takes a file of its own.
        if start_screen {
            app.state.report_failure(
                "File not opened",
                "RSpice opens .rspiceproj projects, .rsch schematics and .cir, .sp, .spice, \
                 .net and .ckt SPICE decks.",
            );
        }
        return;
    }
    let [file] = dropped.as_slice() else {
        app.state.report_failure(
            "Nothing opened",
            "Drop one project, schematic or SPICE deck at a time.",
        );
        return;
    };
    match kinds[0] {
        Dropped::Project => open_project(app, file),
        Dropped::Schematic => open_schematic(app, file),
        Dropped::Deck => open_deck(app, file),
        Dropped::VerilogA | Dropped::Other => {}
    }
}

/// The extensions only a model file is written under: a dropped file with
/// one of these is a model file on the Design canvas too, where a deck
/// dropped is a deck.
const MODEL_FILE_EXTENSIONS: [&str; 7] = ["lib", "sub", "mod", "model", "inc", "scs", "ngspice"];

/// Read model files dropped on the Models page, where every file that is not
/// a project or a schematic is one, or on the Design canvas, where a file
/// written under a model file's extension is one. True when the drop was
/// taken. A Verilog-A source dropped on the canvas is left to the form that
/// imports it.
fn model_files_dropped(app: &mut RSpiceApp, dropped: &[DroppedFile], kinds: &[Dropped]) -> bool {
    let taken = match app.state.workbench.workspace {
        Workspace::Models => kinds.iter().all(|kind| kind.may_hold_models()),
        Workspace::Design => dropped.iter().all(|file| {
            Path::new(&name_of(file))
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    MODEL_FILE_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str())
                })
        }),
        _ => false,
    };
    if taken {
        read_model_files(app, dropped);
    }
    taken
}

/// Read the files of a drop for Add model file…: those on this computer
/// where they are, and those that came with no place, as every file dropped
/// on a browser's page does, from what the drop handed over.
fn read_model_files(app: &mut RSpiceApp, dropped: &[DroppedFile]) {
    if let Some(paths) = dropped.iter().map(|file| file.path.clone()).collect() {
        ModelsFeature::read_model_files(&mut crate::workbench::features::cx(app), paths);
        return;
    }
    let (read, unread): (Vec<_>, Vec<_>) = dropped.iter().partition(|file| file.bytes.is_some());
    if !unread.is_empty() {
        let names = unread.into_iter().map(name_of).collect::<Vec<_>>();
        app.state.report_failure(
            "Model file not added",
            format!(
                "The contents of {} did not arrive. Drop the files again.",
                names.join(", ")
            ),
        );
    }
    let handed = read
        .into_iter()
        .filter_map(|file| Some((name_of(file), file.bytes.as_ref()?.to_vec())))
        .collect::<Vec<_>>();
    if !handed.is_empty() {
        ModelsFeature::add_handed_files(
            &mut crate::workbench::features::cx(app),
            HandedModelFiles::dropped(handed),
        );
    }
}

/// A project opens as File > Open recent opens one: its unsaved work
/// reviewed first. In the browser it opens from the bytes the drop handed
/// over, and its first save asks where.
fn open_project(app: &mut RSpiceApp, file: &DroppedFile) {
    #[cfg(not(target_arch = "wasm32"))]
    let (path, unread) = (
        file.path.clone(),
        "The dropped project has no file on this computer to open.",
    );
    #[cfg(target_arch = "wasm32")]
    let (path, unread) = (
        keep_dropped(file),
        "The browser did not hand over the dropped project's contents.",
    );
    let Some(path) = path else {
        app.state.report_failure("Project not opened", unread);
        return;
    };
    if app.found_recent_file(&path) {
        dismiss_launcher(app);
        app.open_recent_file(recent(
            rspice_app_services::services::recent_files::RecentKind::Project,
            path,
        ));
    }
}

/// A schematic comes into the open project as a cell view, as File > Open
/// brings one in; on the start screen it opens as a document of its own,
/// its unsaved work reviewed first.
fn open_schematic(app: &mut RSpiceApp, file: &DroppedFile) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(path) = file.path.clone() else {
            app.state.report_failure(
                "Schematic not opened",
                "The dropped schematic has no file on this computer to open.",
            );
            return;
        };
        if app.state.platform.project_lifecycle.is_open() {
            let (state, io) = (&mut app.state, app.file_workflow_io.as_ref());
            if state.load_schematic_from_path_with_io(&path, io) {
                state.workbench.activate(Workspace::Design);
            }
        } else if app.found_recent_file(&path) {
            dismiss_launcher(app);
            app.open_recent_file(recent(
                rspice_app_services::services::recent_files::RecentKind::Schematic,
                path,
            ));
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let Some(path) = keep_dropped(file) else {
            app.state.report_failure(
                "Schematic not opened",
                "The browser did not hand over the dropped schematic's contents.",
            );
            return;
        };
        if app.state.platform.project_lifecycle.is_open() {
            if let Some(bytes) = crate::workbench::app::actions::file::take_dropped(&path)
                && app.state.open_dropped_schematic(&name_of(file), &bytes)
            {
                app.state.workbench.activate(Workspace::Design);
            }
        } else {
            dismiss_launcher(app);
            app.open_recent_file(recent(
                rspice_app_services::services::recent_files::RecentKind::Schematic,
                path,
            ));
        }
    }
}

/// Keep what the browser handed over for `file` until its open takes it,
/// under a path that names no file: the open reviews unsaved work first, as
/// a recent file's does. `None` when the drop carried no contents.
#[cfg(target_arch = "wasm32")]
fn keep_dropped(file: &DroppedFile) -> Option<std::path::PathBuf> {
    let bytes = file.bytes.clone()?;
    let path = Path::new("dropped").join(name_of(file));
    crate::workbench::app::actions::file::keep_dropped(path.clone(), bytes);
    Some(path)
}

/// A deck opens in the open project, as the Netlist page opens one, or in a
/// new project of its own when it is dropped on the launcher.
fn open_deck(app: &mut RSpiceApp, file: &DroppedFile) {
    let new_project =
        !app.state.platform.project_lifecycle.is_open() || app.state.project.project_launcher_open;
    if app
        .state
        .open_dropped_deck(std::slice::from_ref(file), new_project)
        && new_project
    {
        dismiss_launcher(app);
    }
}

fn recent(
    kind: rspice_app_services::services::recent_files::RecentKind,
    path: std::path::PathBuf,
) -> rspice_app_services::services::recent_files::RecentFile {
    rspice_app_services::services::recent_files::RecentFile {
        kind,
        path,
        opened_at_unix_ms: 0,
        pinned: false,
        missing: false,
    }
}
