//! A file dropped on the window opens through the route File > Open takes
//! for it, wherever it lands: the launcher, the landing or any workspace. A
//! project opens with the review of the unsaved work it would replace; a
//! schematic opens on the start screen or comes into the open project as a
//! cell view; a SPICE deck opens as a netlist project or comes into the open
//! one. What a page takes itself, a Verilog-A source anywhere and a deck on
//! the Netlist page, is left to that page. Model files dropped on the Models
//! page or the Design canvas are read for Add model file….

use std::path::Path;

use egui::{Context, DroppedFile};

use crate::workbench::RSpiceApp;
use crate::workbench::shell_host::project::launcher::dismiss_launcher;
use rspice_app_state::workbench::workspace::Workspace;

/// What a dropped file is, by its extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dropped {
    Project,
    Schematic,
    Deck,
    /// Nothing the shell opens: a page may take it.
    Other,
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

/// Open what was dropped on the window this frame, if the shell opens it,
/// before any page draws: a page that takes drops never sees a project or a
/// schematic as one of its own files.
pub(crate) fn open_dropped_file(ctx: &Context, app: &mut RSpiceApp) {
    let dropped = ctx.input(|input| input.raw.dropped_files.clone());
    if dropped.is_empty() || app.state.application_modal_open() {
        return;
    }
    let kinds: Vec<Dropped> = dropped.iter().map(kind_of).collect();
    let project_open = app.state.platform.project_lifecycle.is_open();
    let start_screen = !project_open || app.state.project.project_launcher_open;
    #[cfg(not(target_arch = "wasm32"))]
    if !start_screen && model_files_dropped(ctx, app, &dropped, &kinds) {
        return;
    }
    if kinds.iter().all(|kind| *kind == Dropped::Other) {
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
    let netlist_page = project_open && app.state.workbench.workspace == Workspace::Netlist;
    if netlist_page
        && kinds
            .iter()
            .all(|kind| matches!(kind, Dropped::Deck | Dropped::Other))
    {
        return;
    }
    // From here the drop is the shell's, and no page reads it.
    ctx.input_mut(|input| input.raw.dropped_files.clear());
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
        Dropped::Other => {}
    }
}

/// The extensions only a model file is written under: a dropped file with
/// one of these is a model file on the Design canvas too, where a deck
/// dropped is a deck.
#[cfg(not(target_arch = "wasm32"))]
const MODEL_FILE_EXTENSIONS: [&str; 7] = ["lib", "sub", "mod", "model", "inc", "scs", "ngspice"];

/// Read model files dropped on the Models page, where every file that is not
/// a project or a schematic is one, or on the Design canvas, where a file
/// written under a model file's extension is one. True when the drop was
/// taken. A Verilog-A source is left to the page that takes it anywhere.
#[cfg(not(target_arch = "wasm32"))]
fn model_files_dropped(
    ctx: &Context,
    app: &mut RSpiceApp,
    dropped: &[DroppedFile],
    kinds: &[Dropped],
) -> bool {
    let extension = |file: &DroppedFile| {
        Path::new(&name_of(file))
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default()
    };
    if dropped
        .iter()
        .any(|file| matches!(extension(file).as_str(), "va" | "vams"))
    {
        return false;
    }
    let taken = match app.state.workbench.workspace {
        Workspace::Models => kinds
            .iter()
            .all(|kind| matches!(kind, Dropped::Deck | Dropped::Other)),
        Workspace::Design => dropped
            .iter()
            .all(|file| MODEL_FILE_EXTENSIONS.contains(&extension(file).as_str())),
        _ => false,
    };
    if !taken {
        return false;
    }
    ctx.input_mut(|input| input.raw.dropped_files.clear());
    let paths = dropped
        .iter()
        .filter_map(|file| file.path.clone())
        .collect();
    rspice_app_models::workbench::models::ModelsFeature::read_model_files(
        &mut crate::workbench::features::cx(app),
        paths,
    );
    true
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
