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

use egui::{Context, DroppedFile};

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

/// Open what was dropped on the window this frame, if the shell opens it,
/// before any page draws: a page that takes drops never sees a project or a
/// schematic as one of its own files.
pub(crate) fn open_dropped_file(ctx: &Context, app: &mut RSpiceApp) {
    let dropped = ctx.input(|input| input.raw.dropped_files.clone());
    if dropped.is_empty() {
        return;
    }
    let kinds: Vec<Dropped> = dropped.iter().map(kind_of).collect();
    if app.state.models.model_files.takes_dropped_files() {
        // A browser hands over the files of one drop one at a time, so the
        // rest of it arrive while the sheet of the first is up.
        if kinds.iter().all(|kind| kind.may_hold_models()) {
            read_model_files(ctx, app, &dropped);
        }
        return;
    }
    if app.state.application_modal_open() {
        return;
    }
    let project_open = app.state.platform.project_lifecycle.is_open();
    let start_screen = !project_open || app.state.project.project_launcher_open;
    if !start_screen && model_files_dropped(ctx, app, &dropped, &kinds) {
        return;
    }
    // A Verilog-A source becomes cells of the open project wherever it is
    // dropped, with the files dropped beside it, which it may include; it is
    // never a deck, on the Netlist page or anywhere else.
    if !start_screen && kinds.contains(&Dropped::VerilogA) {
        ctx.input_mut(|input| input.raw.dropped_files.clear());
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
fn model_files_dropped(
    ctx: &Context,
    app: &mut RSpiceApp,
    dropped: &[DroppedFile],
    kinds: &[Dropped],
) -> bool {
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
        read_model_files(ctx, app, dropped);
    }
    taken
}

/// Read the files of a drop for Add model file…: those on this computer
/// where they are, and those that came with no place, as every file dropped
/// on a browser's page does, from what the drop handed over.
fn read_model_files(ctx: &Context, app: &mut RSpiceApp, dropped: &[DroppedFile]) {
    // From here the drop is the sheet's, and no page reads it.
    ctx.input_mut(|input| input.raw.dropped_files.clear());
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
