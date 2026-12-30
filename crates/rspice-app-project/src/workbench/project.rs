//! The project feature: the Project workspace, with its Library Manager,
//! and the project launcher.
//!
//! What the workspace keeps between frames is declared here, beneath the
//! session aggregate that holds the project slot and the wire that persists
//! it, so both name it without reaching up into the surfaces.

pub mod commands;
pub mod configuration_state;
pub(crate) mod dependency_status;
pub mod health;
pub mod library_dialogs;
mod new_project;
pub mod properties;
mod read_only_notice;
pub mod workspace_state;

pub use dependency_status::{DependencyKind, DependencyLibrary};
use std::borrow::Cow;

use rspice_app_state::veriloga_library::builtin_veriloga_model;

use crate::state::ViewType;
use crate::state::command_catalog::CommandKey;
use crate::workbench::app::dialogs::project::configuration::{
    ConfigurationTransaction, commit_configuration,
};
use crate::workbench::app::dialogs::project::configuration_dialogs::{
    ConfigurationDialogParts, render_configuration_dialog,
};
use crate::workbench::app_state::{Model, PlatformState};
use crate::workbench::docks::inspector::project::{ProjectInspector, ProjectInspectorAction};
use crate::workbench::framework::command_registry::{CommandAvailability, CommandSpec, ids};
use crate::workbench::framework::dialogs::DialogKey;
use crate::workbench::framework::feature::{
    CommandSet, Cx, Feature, FeatureDialog, FeatureInspector, FeatureRegistry, NoHandles, Peers,
    Reads, RoutedCommand,
};
use crate::workbench::framework::requests::{FocusProjectLauncherSearch, ProjectFileAction};
use crate::workbench::lifecycle::project_lifecycle::{LifecycleParts, LifecycleView};
use crate::workbench::slots::ProjectState;
use crate::workbench::state::{WorkbenchSession, Workspace};
use crate::workbench::{RouteTransitionSource, SurfaceId, SurfaceRoute};
use commands::ProjectCommand;
use library_dialogs::new_view::{create_symbol_for_drawing, existing_symbol_view};
use library_dialogs::new_view_target;
use workspace_state::{ProjectLauncherFilter, ProjectLauncherPage, ProjectPage};

/// The project feature.
pub struct ProjectFeature;

impl Feature for ProjectFeature {
    type State = ProjectState;
    type Session = WorkbenchSession;
    type Handles = NoHandles;
    /// The Overview offers these, each drawn as the dispatcher answers it.
    const FOREIGN_AVAILABILITY: &'static [CommandKey] = &[
        ids::RUN_SIMULATION,
        ids::OPEN_PROBLEMS,
        ids::open_workspace(Workspace::Simulate),
        ids::open_workspace(Workspace::Results),
        ids::open_workspace(Workspace::Netlist),
        ids::open_workspace(Workspace::Verify),
        ProjectCommand::Page(ProjectPage::Configuration).key(),
        ProjectCommand::Page(ProjectPage::Dependencies).key(),
    ];

    fn register(registry: &mut FeatureRegistry<Self>) {
        registry.commands::<ProjectCommand>();
        registry.routed(ROUTED);
        registry.inspector(FeatureInspector {
            show: show_inspector,
            // What the section holds typed is committed by its own fields as
            // the reader leaves them, so it holds nothing for the shell to
            // commit.
            commit_pending_edit: |_, _| {},
        });
        registry.dialogs(DIALOGS);
    }
}

/// Undo and Redo on the Configuration page while it has edits not applied:
/// they step those edits one at a time, and never the project past them. And
/// Escape there while a row is selected, which goes back to the
/// configuration.
const ROUTED: &[RoutedCommand<ProjectFeature>] = &[
    RoutedCommand {
        key: ids::UNDO,
        takes: |reads| steps_configuration_edits(reads, true),
        enabled: |reads| can_step_configuration_edits(reads, true),
        execute: |cx| step_configuration_edits(cx, true),
    },
    RoutedCommand {
        key: ids::REDO,
        takes: |reads| steps_configuration_edits(reads, false),
        enabled: |reads| can_step_configuration_edits(reads, false),
        execute: |cx| step_configuration_edits(cx, false),
    },
    RoutedCommand {
        key: ids::CANCEL,
        takes: |reads| on_configuration_page(reads) && reads.state.configuration.row.is_some(),
        enabled: |_| true,
        execute: |cx| cx.state.configuration.row = None,
    },
];

fn on_configuration_page(reads: &Reads<'_, ProjectFeature>) -> bool {
    reads.wb.workspace == Workspace::Project
        && reads.state.project_page == ProjectPage::Configuration
}

fn steps_configuration_edits(reads: &Reads<'_, ProjectFeature>, undo: bool) -> bool {
    on_configuration_page(reads)
        && reads
            .state
            .configuration
            .takes_step(&reads.model.workspace.content.configuration_sets, undo)
}

fn can_step_configuration_edits(reads: &Reads<'_, ProjectFeature>, undo: bool) -> bool {
    !reads.model.safe_mode.project_read_only()
        && reads
            .state
            .configuration
            .can_step(&reads.model.workspace.content.configuration_sets, undo)
}

fn step_configuration_edits(cx: &mut Cx<'_, ProjectFeature>, undo: bool) {
    let catalog = &cx.model.workspace.content.configuration_sets;
    cx.state.configuration.step(catalog, undo);
}

/// The dialog steps the feature draws, under the keys the shell's dialog
/// order lists them by, in that order: New project, the configuration
/// dialogs, New Cell, New View, Copy Cell, Rename Cell, the deletion review and the staged
/// deletion. Then the library and view membership dialogs the Library
/// surface draws, which hold a modal gate while open. Each is open while its
/// form is. The staged deletion draws nothing, so nothing of it is ever open.
/// Last come the launcher and the examples browser. Their steps only hold the gate, in the order the
/// shell's modal-only list names them, and each is drawn where its work is.
const DIALOGS: &[FeatureDialog<ProjectFeature>] = &[
    FeatureDialog {
        key: DialogKey("project.new_project"),
        is_open: |project| project.new_project.open,
        render: ProjectFeature::render_new_project_dialog,
    },
    FeatureDialog {
        key: DialogKey("project.configuration"),
        is_open: |project| {
            project.configuration_dialog.is_open()
                || project.configuration_dialog.leaving.is_some()
                || project.configuration.pending_selection.is_some()
        },
        render: ProjectFeature::render_configuration_dialog,
    },
    FeatureDialog {
        key: DialogKey("project.new_cell"),
        is_open: |project| project.new_cell_dialog,
        render: ProjectFeature::process_new_cell_dialog,
    },
    FeatureDialog {
        key: DialogKey("project.new_view"),
        is_open: |project| project.new_view_dialog,
        render: ProjectFeature::process_new_view_dialog,
    },
    FeatureDialog {
        key: DialogKey("project.copy_cell"),
        is_open: |project| project.copy_cell_dialog,
        render: ProjectFeature::process_copy_cell_dialog,
    },
    FeatureDialog {
        key: DialogKey("project.rename_cell"),
        is_open: |project| project.rename_cell_dialog,
        render: ProjectFeature::process_rename_cell_dialog,
    },
    FeatureDialog {
        key: DialogKey("project.library_transfer"),
        is_open: |project| project.library_transfer.is_open(),
        render: ProjectFeature::process_library_transfer_dialog,
    },
    FeatureDialog {
        key: DialogKey("project.library_properties"),
        is_open: |project| project.library_properties.is_open(),
        render: ProjectFeature::process_library_properties_dialog,
    },
    FeatureDialog {
        key: DialogKey("project.library_deletion_review"),
        is_open: |project| project.library_deletion_review.target.is_some(),
        render: ProjectFeature::process_library_deletion_review_dialog,
    },
    FeatureDialog {
        key: DialogKey("project.library_files"),
        is_open: |project| project.library_files.is_open(),
        render: ProjectFeature::process_library_files_dialog,
    },
    FeatureDialog {
        key: DialogKey("project.pending_library_deletions"),
        is_open: |_| false,
        render: |cx, _| ProjectFeature::process_pending_library_deletions(cx),
    },
    FeatureDialog {
        key: DialogKey("project.new_library"),
        is_open: |project| project.new_library_dialog,
        render: ProjectFeature::process_new_library_dialog,
    },
    FeatureDialog {
        key: DialogKey("project.rename_library"),
        is_open: |project| project.rename_library_dialog,
        render: ProjectFeature::process_rename_library_dialog,
    },
    FeatureDialog {
        key: DialogKey("project.delete_library"),
        is_open: |project| project.delete_library_dialog,
        render: ProjectFeature::process_delete_library_dialog,
    },
    FeatureDialog {
        key: DialogKey("project.rename_view"),
        is_open: |project| project.rename_view_dialog,
        render: ProjectFeature::process_rename_view_dialog,
    },
    FeatureDialog {
        key: DialogKey("project.launcher"),
        is_open: |project| project.project_launcher_open,
        // The frame draws it through the shell host's launcher
        // composition.
        render: |_, _| {},
    },
    FeatureDialog {
        key: DialogKey("project.examples"),
        is_open: |project| project.examples_selection.is_some(),
        // The frame's examples composition draws it.
        render: |_, _| {},
    },
];

impl ProjectFeature {
    /// Open the reviewed transaction that renames, copies, moves or deletes
    /// cell `cell` of `library`, wherever the reader asked for it: the same
    /// dialogs the Library page opens, or a notice says why not.
    pub fn cell_housekeeping(
        cx: &mut Cx<'_, Self>,
        library: &str,
        cell: &str,
        action: crate::workbench::framework::requests::CellHousekeepingAction,
    ) {
        use crate::workbench::framework::requests::CellHousekeepingAction as Action;
        let opened = match action {
            Action::Rename => cx.state.open_rename_cell_dialog(cx.model, library, cell),
            Action::Copy => cx.state.open_copy_cell_dialog(cx.model, library, cell),
            Action::Move => cx.state.open_move_cell_dialog(cx.model, library, cell),
            Action::Delete => cx
                .state
                .open_library_cell_deletion_review(cx.model, library, cell),
        };
        if let Err(refusal) = opened {
            cx.wb.prompt_warning(refusal);
        }
    }

    /// Commit `transaction` over the Configuration page, the model and the
    /// run tier a committed change voids, and keep its refusal, if any, for
    /// the page to state.
    pub(in crate::workbench) fn commit_configuration(
        cx: &mut Cx<'_, Self>,
        transaction: ConfigurationTransaction,
    ) {
        let refusal = commit_configuration(
            &mut cx.state.configuration,
            cx.model,
            cx.runs,
            cx.handles.run_controller,
            transaction,
        )
        .err();
        cx.state.configuration.refusal = refusal;
    }

    /// Draw the configuration dialogs over what the feature's context lends
    /// them. Going on leaving the project once its configuration edits are
    /// settled is asked of the shell, which carries it out as they return.
    pub(in crate::workbench) fn render_configuration_dialog(
        cx: &mut Cx<'_, Self>,
        ctx: &egui::Context,
    ) {
        let project = &mut *cx.state;
        render_configuration_dialog(
            &mut ConfigurationDialogParts {
                dialogs: &mut project.configuration_dialog,
                configuration: &mut project.configuration,
                project_page: &mut project.project_page,
                model: &mut *cx.model,
                platform: &*cx.platform,
                wb: &mut *cx.wb,
                runs: &mut *cx.runs,
                run_controller: &mut *cx.handles.run_controller,
            },
            ctx,
        );
    }
}

/// The project as the lifecycle reads it, from the parts of the project
/// feature's context it reads: the model, the platform state, the workspace
/// in front and the results workspace's saved presentation.
pub(in crate::workbench) fn lifecycle_view<'a>(
    model: &'a Model,
    platform: &'a PlatformState,
    wb: &WorkbenchSession,
    peers: &'a Peers<'_>,
) -> LifecycleView<'a> {
    LifecycleView {
        model,
        platform,
        workspace: wb.workspace,
        presentation: peers.results().saved_presentation(),
    }
}

/// The project where the lifecycle changes it, from the same parts as
/// [`lifecycle_view`], the model and the platform state lent mutably.
pub(in crate::workbench) fn lifecycle_parts<'a>(
    model: &'a mut Model,
    platform: &'a mut PlatformState,
    wb: &WorkbenchSession,
    peers: &'a Peers<'_>,
) -> LifecycleParts<'a> {
    LifecycleParts {
        model,
        platform,
        workspace: wb.workspace,
        presentation: peers.results().saved_presentation(),
    }
}

/// The Project workspace's inspector: the page in front, over the feature's
/// state and the model, with what the design checks read of the other
/// features and the project as its lifecycle reads it. What the reader asked
/// of it is raised once it has drawn: a command, a configuration to use for
/// runs, which the feature commits in place so the Configuration page states
/// a refusal in the same frame, or what only the shell carries out.
fn show_inspector(cx: &mut Cx<'_, ProjectFeature>, ui: &mut egui::Ui) {
    let model = &*cx.model;
    let library_shown =
        crate::workbench::surfaces::project::library::shown_selection(model, cx.state);
    let focus_name = std::mem::take(&mut cx.state.focus_project_name);
    let project = &mut *cx.state;
    let action = crate::workbench::docks::inspector::project::project(
        ui,
        &mut ProjectInspector {
            page: project.project_page,
            configuration: &mut project.configuration,
            dependency_selection: &project.project_dependency_selection,
            builtin_library_open: project.builtin_models.open,
            builtin_model: project
                .builtin_models
                .model
                .as_deref()
                .and_then(builtin_veriloga_model),
            library_shown,
            model,
            facts: cx.runs.slot_facts(),
            lifecycle: lifecycle_view(model, cx.platform, cx.wb, &cx.peers),
            focus_name,
            deck: model
                .runs_its_deck()
                .then(|| {
                    crate::workbench::surfaces::project::overview::deck_summary(
                        ui.ctx(),
                        model,
                        cx.peers.code(),
                    )
                })
                .flatten(),
        },
    );
    match action {
        Some(ProjectInspectorAction::Execute(key)) => cx.execute(key),
        Some(ProjectInspectorAction::UseForRuns(target)) => {
            ProjectFeature::commit_configuration(cx, ConfigurationTransaction::UseForRuns(target))
        }
        Some(ProjectInspectorAction::Shell(request)) => cx.wb.outbox.push(request),
        Some(ProjectInspectorAction::Properties(edit)) => {
            if let Err(refusal) = properties::apply_project_properties(cx.model, edit) {
                cx.wb.prompt_warning(refusal);
            }
        }
        Some(ProjectInspectorAction::OpenDependency(library)) => {
            crate::workbench::surfaces::project::dependencies::open_dependency(
                ui.ctx(),
                cx,
                &library,
            );
        }
        Some(ProjectInspectorAction::LibraryDescription {
            library,
            cell,
            description,
        }) => {
            let applied = match cell {
                Some(cell) => cx.model.edit_cell_properties(&library, &cell, &description),
                None => {
                    let read_only = cx
                        .model
                        .library_manager
                        .get_library(&library)
                        .is_some_and(|found| found.read_only);
                    cx.model
                        .edit_library_properties(&library, &description, read_only)
                }
            };
            if let Err(refusal) = applied {
                cx.wb.prompt_warning(refusal);
            }
        }
        Some(ProjectInspectorAction::LibraryFile(intent)) => {
            crate::workbench::project::library_dialogs::library_files::run_library_file_intent(
                cx, intent,
            );
        }
        None => {}
    }
}

#[cfg(target_arch = "wasm32")]
impl ProjectFeature {
    /// Take the next project the browser finished reading or promoting, if
    /// any, for the shell to open.
    pub fn poll_browser_project_import(
        cx: &mut Cx<'_, Self>,
    ) -> Option<crate::workbench::workflows::project_workflow::BrowserProjectOpen> {
        crate::workbench::workflows::project_workflow::poll_browser_project_import(
            cx.model,
            cx.platform,
        )
    }
}

/// Open the project launcher on its Projects page, on the launcher's route,
/// with the recovery catalog asked to refresh and the search field asked to
/// take focus.
pub fn open_project_launcher(
    project: &mut ProjectState,
    wb: &mut WorkbenchSession,
    platform: &mut PlatformState,
) {
    let route = SurfaceRoute::surface(SurfaceId::ProjectLauncher);
    if wb.current_route() != route {
        wb.navigate(route, RouteTransitionSource::User);
    }
    project.project_launcher_open = true;
    project.project_launcher_page = ProjectLauncherPage::Projects;
    platform.recovery_catalog.request_refresh();
    wb.outbox.push(FocusProjectLauncherSearch);
}

/// Open the project launcher with every project listed: File ▸ Open recent
/// ends in it, so the launcher it opens is not narrowed again to the recent
/// ones.
fn open_all_projects(
    project: &mut ProjectState,
    wb: &mut WorkbenchSession,
    platform: &mut PlatformState,
) {
    open_project_launcher(project, wb, platform);
    project.project_launcher_filter = ProjectLauncherFilter::All;
}

/// Open New cell on the selected library while it can be written, else on
/// the first library that can, against the catalog revision it opened on.
fn open_new_cell_dialog(project: &mut ProjectState, model: &Model) {
    let selected = model
        .library_manager
        .selected_library
        .as_ref()
        .and_then(|name| {
            model
                .library_manager
                .get_library(name)
                .filter(|library| !library.read_only)
                .map(|library| library.name.clone())
        });
    let target_library = selected.or_else(|| {
        model
            .library_manager
            .libraries_sorted()
            .into_iter()
            .find(|library| !library.read_only)
            .map(|library| library.name.clone())
    });
    let library_revision = model.library_manager.revision();

    project.new_cell_library = target_library.unwrap_or_default();
    project.new_cell_name.clear();
    project.new_cell_description.clear();
    project.new_cell_create_schematic = true;
    project.new_cell_create_symbol = false;
    project.new_cell_create_testbench = false;
    project.new_cell_error = None;
    project.new_cell_library_revision = library_revision;
    project.new_cell_dialog = true;
}

/// Open New View on the cell the command targets; why it cannot open there
/// is stated on the status bar.
fn open_new_view_dialog(project: &mut ProjectState, model: &Model, wb: &mut WorkbenchSession) {
    if let Some((library, cell)) = new_view_target(model)
        && let Err(error) = project.open_new_view_dialog(model, &library, &cell)
    {
        wb.prompt_warning(error);
    }
}

/// Open the symbol of the cell whose schematic is in front, made from that
/// schematic's ports when the cell has none; why it cannot be made is
/// stated on the status bar.
fn create_symbol(model: &mut Model, wb: &mut WorkbenchSession) {
    let drawing = model.workspace.content.active_schematic_reference();
    if let Err(error) = create_symbol_for_drawing(model, wb, &drawing) {
        wb.prompt_warning(error);
    }
}

/// Whether a schematic or testbench is the document in front of the Design
/// workspace. A project opened from a deck that has no schematic drawn shows
/// none: the drawing it keeps underneath is not one to edit.
fn schematic_in_front(reads: &Reads<'_, ProjectFeature>) -> bool {
    reads.wb.workspace == Workspace::Design
        && matches!(
            reads.model.workspace.content.active_view_type(),
            Some(ViewType::Schematic | ViewType::Testbench)
        )
        && !reads.model.is_netlist_first_without_schematic()
}

/// Why a save to where the open project saves, its own file or the
/// browser's, is refused before anything is written, or `None` when it is
/// not: a guest in a live session does not save the host's project, and a
/// project open read-only is not written.
fn in_place_save_refusal(model: &Model) -> Option<Cow<'static, str>> {
    (model.safe_mode.guest_save_refusal(false))
        .or_else(|| model.safe_mode.read_only_summary())
        .map(Cow::Owned)
}

/// Why a save to a file the reader picks is refused before the picker
/// opens, or `None` when it is not: what a guest in a live session may not
/// save, as the project itself or as a `copy` of it, or safe mode, which
/// writes nothing. A project another window holds is kept by saving it
/// somewhere else.
fn picked_save_refusal(model: &Model, copy: bool) -> Option<Cow<'static, str>> {
    (model.safe_mode.guest_save_refusal(copy))
        .or_else(|| {
            (model.safe_mode.safe_mode_read_only())
                .then(|| model.safe_mode.read_only_summary())
                .flatten()
        })
        .map(Cow::Owned)
}

/// A command greyed for `reason`: a fixed clause as it is, and one that names
/// the folder or the window that keeps the project read-only as a sentence
/// built at run time.
fn refused(reason: Cow<'static, str>) -> CommandAvailability {
    match reason {
        Cow::Borrowed(reason) => CommandAvailability::Disabled(reason),
        Cow::Owned(reason) => CommandAvailability::refused(reason),
    }
}

/// Whether a pack of the project is being written or opened.
#[cfg(not(target_arch = "wasm32"))]
const fn pack_in_progress(platform: &PlatformState) -> bool {
    platform.project_pack.is_some()
}

/// The browser writes no packs.
#[cfg(target_arch = "wasm32")]
const fn pack_in_progress(_platform: &PlatformState) -> bool {
    false
}

/// Why Create symbol cannot make a symbol for the cell of the schematic in
/// front, or `None` when it can, or when the cell has a symbol to open.
fn create_symbol_refusal(model: &Model) -> Option<Cow<'static, str>> {
    let drawing = model.workspace.content.active_schematic_reference();
    if existing_symbol_view(model, &drawing.library, &drawing.cell).is_some() {
        return None;
    }
    if model
        .library_manager
        .get_library(&drawing.library)
        .is_some_and(|library| library.read_only)
    {
        return Some(Cow::Borrowed(
            "the cell's library is read-only, so no symbol can be made for it",
        ));
    }
    model.safe_mode.read_only_summary().map(Cow::Owned)
}

impl CommandSet for ProjectCommand {
    type Feature = ProjectFeature;
    const REGISTERED: &'static [Self] = &Self::ALL;

    fn spec(self) -> CommandSpec {
        self.declared_spec()
    }

    /// The launcher, the commands that open or start a project, New cell and
    /// the pages run whenever the shell lets them through. Save needs a
    /// project, a standalone schematic or an edited deck file to write, and
    /// New view a cell in a writable library. Save and Create symbol are
    /// refused while the project cannot be written in
    /// place, and Save as and Save a copy while no copy may be written,
    /// each saying why. The Library page's operations run when the page
    /// could carry them out.
    fn availability(self, reads: &Reads<'_, ProjectFeature>) -> CommandAvailability {
        let open = reads.platform.project_lifecycle.is_open();
        let (enabled, reason) = match self {
            Self::Save if !open => (
                reads.model.schematic.session.current_file.is_some()
                    || reads.platform.browser_schematic_save_name.is_some()
                    || reads.unsaved_files,
                "no project is open",
            ),
            // On the Netlist page Save may write the deck file shown there,
            // which a project kept read-only does not keep from being written.
            Self::Save => match in_place_save_refusal(reads.model) {
                Some(reason) if reads.wb.workspace != Workspace::Netlist => {
                    return refused(reason);
                }
                _ => (true, ""),
            },
            Self::SaveAs | Self::SaveCopy | Self::CloseProject if !open => {
                (false, "no project is open")
            }
            Self::SaveAs | Self::SaveCopy => {
                match picked_save_refusal(reads.model, self == Self::SaveCopy) {
                    Some(reason) => return refused(reason),
                    None => (true, ""),
                }
            }
            Self::CloseProject => (true, ""),
            // A pack holds the project file and the results folder beside it, which only a
            // project saved to a file on this computer has.
            Self::PackWithResults if !open => (false, "no project is open"),
            Self::PackWithResults if pack_in_progress(reads.platform) => {
                (false, "a pack is being written or opened already")
            }
            Self::PackWithResults => (
                cfg!(not(target_arch = "wasm32"))
                    && reads.platform.project_lifecycle.binding().is_some(),
                "save the project to a file first",
            ),
            Self::NewView => (
                new_view_target(reads.model).is_some(),
                "select a cell in a writable library",
            ),
            // A testbench is a cell's stimulus, not its interface.
            Self::CreateSymbol
                if !(schematic_in_front(reads)
                    && open
                    && reads.model.workspace.content.active_view_type()
                        == Some(ViewType::Schematic)) =>
            {
                (false, "open a schematic")
            }
            // A cell that has a symbol opens it, wherever its library is.
            Self::CreateSymbol => match create_symbol_refusal(reads.model) {
                Some(reason) => return refused(reason),
                None => (true, ""),
            },
            Self::Properties => (open, "open a project"),
            Self::Library(command) => {
                use crate::workbench::surfaces::project::library;
                let in_front = library::library_page_in_front(reads.wb.workspace, reads.state);
                match library::command_intent(command, reads.model, reads.state, in_front, open) {
                    Ok(_) => (true, ""),
                    Err(reason) => (false, reason),
                }
            }
            #[cfg(target_arch = "wasm32")]
            Self::OpenProjectCopy => (true, ""),
            Self::ProjectLauncher
            | Self::OpenProject
            | Self::NewProject
            | Self::NewCell
            | Self::OpenSchematic
            | Self::Page(_) => (true, ""),
        };
        if enabled {
            CommandAvailability::Available
        } else {
            CommandAvailability::Disabled(reason)
        }
    }

    /// The file commands are the shell's file workflow's, each raised for
    /// the shell to take as soon as the command returns.
    fn execute(self, cx: &mut Cx<'_, ProjectFeature>) {
        match self {
            Self::ProjectLauncher => open_all_projects(cx.state, cx.wb, cx.platform),

            Self::NewProject => cx.wb.outbox.push(ProjectFileAction::NewProject),
            Self::OpenProject => cx.wb.outbox.push(ProjectFileAction::OpenProject),
            #[cfg(target_arch = "wasm32")]
            Self::OpenProjectCopy => cx.wb.outbox.push(ProjectFileAction::OpenProjectCopy),
            // File Save always persists the project, including incomplete or
            // unvalidated owned netlist work. Publishing a standalone source
            // file is an explicit Netlist-toolbar operation and must never
            // replace project persistence just because that editor is active.
            Self::Save => cx.wb.outbox.push(ProjectFileAction::Save),
            Self::SaveAs => cx.wb.outbox.push(ProjectFileAction::SaveAs),
            Self::SaveCopy => cx.wb.outbox.push(ProjectFileAction::SaveCopy),
            Self::PackWithResults => cx.wb.outbox.push(ProjectFileAction::PackWithResults),
            Self::CloseProject => cx.wb.outbox.push(ProjectFileAction::CloseProject),
            Self::NewCell => open_new_cell_dialog(cx.state, cx.model),
            Self::NewView => open_new_view_dialog(cx.state, cx.model, cx.wb),
            Self::OpenSchematic => cx.wb.outbox.push(ProjectFileAction::OpenSchematic),
            Self::Page(page) => {
                cx.wb.activate(Workspace::Project);
                cx.state.project_page = page;
            }
            Self::CreateSymbol => create_symbol(cx.model, cx.wb),
            // The project's properties are edited in the project inspector,
            // beside the Overview, which selects nothing: the inspector is
            // shown and its Name takes the keys.
            Self::Properties => {
                cx.wb.activate(Workspace::Project);
                cx.state.project_page = ProjectPage::Overview;
                cx.wb.inspector_visible = true;
                cx.state.focus_project_name = true;
            }
            Self::Library(command) => {
                crate::workbench::surfaces::project::library::run_command(cx, command);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
