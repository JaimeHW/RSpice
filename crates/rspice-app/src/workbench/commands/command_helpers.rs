//! Command-dispatch helpers that apply concrete workbench state transitions.

use super::*;
use crate::workbench::session::project_transactions::go_on_leaving;
use crate::workbench::session::project_transactions::{
    apply_workspace_pruned, void_veriloga_evidence,
};
use rspice_app_code::workbench::code::commands::CodeHandOff;
use rspice_app_code::workbench::documents::source_editing::persist_global_veriloga_library;
use rspice_app_design::workbench::app::actions::workspace::{
    HistoryStepParts, project_step_comes_first, setup_step_comes_first, take_history_step,
};
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_project::workbench::app::dialogs::project::configuration_dialogs::Leaving;
use rspice_app_project::workbench::app::dialogs::project::new_project::NewProjectDialogState;
use rspice_app_project::workbench::project::commands::{ProjectRequest, ReservedLibraryRevision};
use rspice_app_project::workbench::project::workspace_state::ProjectPage;
use rspice_app_state::diagnostics::{LogSeverity, LogSource};
use rspice_app_state::state::ViewType;
use rspice_app_workbench::workbench::framework::command_registry::WorkbenchCommand;
use rspice_app_workbench::workbench::framework::feature::ModelsPort;
use rspice_app_workbench::workbench::framework::requests::ProjectFileAction;

pub(super) fn open_command_palette(state: &mut AppState) {
    let route = rspice_app_workbench::workbench::routing::surface_route::SurfaceRoute::surface(
        rspice_app_workbench::workbench::routing::surface_catalog::SurfaceId::CommandPalette,
    );
    if state.workbench.current_route() != route
        && let Err(error) = state.workbench.navigate(
            route,
            rspice_app_workbench::workbench::routing::navigation::RouteTransitionSource::User,
        )
    {
        state.prompt(format!("The Command Palette could not be opened: {error}"));
        return;
    }
    state.workbench.command_palette.open_routed();
}

pub(super) fn open_help_center(state: &mut AppState, page: crate::workbench::app::HelpCenterPage) {
    let route = rspice_app_workbench::workbench::routing::surface_route::SurfaceRoute::surface(
        rspice_app_workbench::workbench::routing::surface_catalog::SurfaceId::HelpCenter,
    );
    if state.workbench.current_route() != route
        && let Err(error) = state.workbench.navigate(
            route,
            rspice_app_workbench::workbench::routing::navigation::RouteTransitionSource::User,
        )
    {
        state.prompt(format!("The Help Center could not be opened: {error}"));
        return;
    }
    state.shell.help_center.open_routed(page);
}

/// The label Repeat last command's menu row shows right now: it names the
/// command it repeats once one has run.
pub(crate) fn repeat_menu_label(app: &RSpiceApp) -> std::borrow::Cow<'static, str> {
    let label = ShellCommand::RepeatLastCommand.spec().label;
    vocabulary::last_repeatable(app.state.workbench.last_repeatable_command.as_deref())
        .map_or(label.into(), |spec| {
            format!("Repeat {}", lower_first_word(spec.label)).into()
        })
}

/// The label a menu row shows for the routed `command` right now: Undo and
/// Redo name the step they take where the setup's or the drawing's history
/// names it, and every other row reads the label the command declares.
pub(crate) fn workbench_menu_label(
    command: WorkbenchCommand,
    app: &RSpiceApp,
) -> std::borrow::Cow<'static, str> {
    let label = command.declared_spec().label;
    let named = match command {
        WorkbenchCommand::Undo | WorkbenchCommand::Redo
            if app.workbench_command_enabled(command) =>
        {
            let undo = command == WorkbenchCommand::Undo;
            setup_step_name(app, undo)
                .map(|page| format!("{label} {page} edit"))
                .or_else(|| {
                    drawing_step_name(app, undo)
                        .map(|step| format!("{label} {}", lower_first_word(step)))
                })
        }
        _ => None,
    };
    named.map_or(label.into(), Into::into)
}

/// The name of the step Undo (`undo`) or Redo would take, where that step
/// is the schematic or symbol editor's own: their histories name each step.
/// The netlist page's and the project's histories do not, so a step either
/// of them takes first leaves the row unnamed. A project step older than the
/// drawing's does not: the command takes the drawing's step, and says so. A
/// setup step taken first is [`setup_step_name`]'s to name.
fn drawing_step_name(app: &RSpiceApp, undo: bool) -> Option<&str> {
    let state = &app.state;
    if text_step_comes_first(app, undo)
        || project_step_comes_first(&state.model, &state.design.symbol, direction(undo))
        || setup_step_comes_first(
            &state.model,
            &state.design.symbol,
            state.workbench.workspace,
            direction(undo),
        )
    {
        return None;
    }
    if active_symbol_editor(app) {
        let key = state.model.workspace.content.active_key();
        let history = &state.design.symbol.history;
        return if undo {
            history.undo_step(&key)
        } else {
            history.redo_step(&key)
        };
    }
    if !active_schematic_editor(app) {
        return None;
    }
    let history = state.model.schematic.history();
    let step = if undo {
        history.undo_description()
    } else {
        history.redo_description()
    };
    step.map(str::trim).filter(|step| !step.is_empty())
}

/// The setup page whose edit Undo (`undo`) or Redo would take back in
/// Design, where the newest step across the drawing and the setup is taken
/// and the setup's is the newer. Its history names each step by the page it
/// edited.
fn setup_step_name(app: &RSpiceApp, undo: bool) -> Option<&str> {
    let state = &app.state;
    let model = &state.model;
    if text_step_comes_first(app, undo)
        || !setup_step_comes_first(
            model,
            &state.design.symbol,
            state.workbench.workspace,
            direction(undo),
        )
    {
        return None;
    }
    let page = if undo {
        model.simulation_setup_undo_description()
    } else {
        model.simulation_setup_redo_description()
    };
    page.map(str::trim).filter(|page| !page.is_empty())
}

/// Whether Undo (`undo`) or Redo takes a step of text ahead of the design's
/// histories: the netlist page's, in front with one to take, or the source
/// editor's.
fn text_step_comes_first(app: &RSpiceApp, undo: bool) -> bool {
    let state = &app.state;
    let netlist = netlist_page_is_visible(state)
        && if undo {
            rspice_app_code::workbench::documents::netlist_document::can_undo_netlist_edit(
                &state.code.netlist,
            )
        } else {
            rspice_app_code::workbench::documents::netlist_document::can_redo_netlist_edit(
                &state.code.netlist,
            )
        };
    netlist || state.workbench.active_source_editor.is_some()
}

const fn direction(undo: bool) -> HistoryDirection {
    if undo {
        HistoryDirection::Undo
    } else {
        HistoryDirection::Redo
    }
}

/// `text` to follow a verb mid-sentence: a capitalised first word reads in
/// lower case ("Draw wire" becomes "draw wire"), a name or an acronym keeps
/// its case ("R1", "AC").
fn lower_first_word(text: &str) -> String {
    let first_word = text.split_whitespace().next().unwrap_or_default();
    let mut characters = first_word.chars();
    let capitalised =
        characters.next().is_some_and(char::is_uppercase) && characters.all(char::is_lowercase);
    if !capitalised {
        return text.to_owned();
    }
    let mut characters = text.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_lowercase().chain(characters).collect()
    })
}

/// Whether the netlist document is the thing on screen.
pub(super) fn netlist_page_is_visible(state: &crate::workbench::AppState) -> bool {
    state.workbench.workspace == Workspace::Netlist
}

pub(super) fn activate_workspace(app: &mut RSpiceApp, workspace: Workspace) {
    app.state.workbench.activate(workspace);
}

pub(super) const fn workspace_available(project_open: bool, workspace: Workspace) -> bool {
    workspace.is_available() && (project_open || matches!(workspace, Workspace::Project))
}

pub(super) fn active_symbol_editor(app: &RSpiceApp) -> bool {
    matches!(
        app.state.workbench.workspace,
        Workspace::Design | Workspace::Models
    ) && app.state.model.workspace.content.active_view_type()
        == Some(rspice_app_state::state::ViewType::Symbol)
}

pub(in crate::workbench) fn active_schematic_editor(app: &RSpiceApp) -> bool {
    app.state.workbench.workspace == Workspace::Design
        && matches!(
            app.state.model.workspace.content.active_view_type(),
            Some(
                rspice_app_state::state::ViewType::Schematic
                    | rspice_app_state::state::ViewType::Testbench
            )
        )
}

/// Take a history step `direction`: the netlist page's own, which the code
/// feature takes in its context, where that page is in front with a step to
/// take that way; otherwise the design feature's, routed. What either raised
/// is answered as the step returns, as a feature's command has what it
/// raised answered.
// Interim: until code takes a part in Undo and Redo.
pub(super) fn history_command(app: &mut RSpiceApp, direction: HistoryDirection) {
    if netlist_history_steps(&app.state, direction) {
        take_history_step(
            app,
            app_history_parts,
            Some(RSpiceApp::take_netlist_history_step),
            direction,
        );
    } else {
        app.route_command_key(match direction {
            HistoryDirection::Undo => ids::UNDO,
            HistoryDirection::Redo => ids::REDO,
        });
    }
    app.after_contribution();
}

/// Whether the netlist page is in front with a step of its own history to
/// take `direction`: the history the shell steps itself. Not while the plot
/// holds the keyboard, whose Undo steps the plot's view.
pub(super) fn netlist_history_steps(
    state: &crate::workbench::AppState,
    direction: HistoryDirection,
) -> bool {
    !state.workbench.plot_holds_keys()
        && netlist_page_is_visible(state)
        && match direction {
            HistoryDirection::Undo => {
                rspice_app_code::workbench::documents::netlist_document::can_undo_netlist_edit(
                    &state.code.netlist,
                )
            }
            HistoryDirection::Redo => {
                rspice_app_code::workbench::documents::netlist_document::can_redo_netlist_edit(
                    &state.code.netlist,
                )
            }
        }
}

/// What a history step the shell takes reads and writes of the application.
fn app_history_parts(app: &mut RSpiceApp) -> HistoryStepParts<'_> {
    HistoryStepParts {
        design: app.state.design.history_parts(&app.state.model),
        model: &mut app.state.model,
        wb: &mut app.state.workbench,
        runs: &mut app.state.runs,
        run_controller: &mut app.simulation_controller,
        selected_model: ModelsPort::selected_model(&*app.state.models),
    }
}

pub(in crate::workbench) fn file_action(app: &mut RSpiceApp, action: FileMenuAction) {
    dispatch_file_menu_action(&mut app.state, action, app.file_workflow_io.as_ref());
}

/// Carry out the project feature's file command `action` through the shell's
/// file workflow, as its File menu row does.
pub(in crate::workbench) fn run_project_file_action(
    app: &mut RSpiceApp,
    action: ProjectFileAction,
) {
    file_action(
        app,
        match action {
            ProjectFileAction::NewProject => FileMenuAction::NewProject,
            ProjectFileAction::OpenProject => FileMenuAction::OpenProject,
            ProjectFileAction::OpenSchematic => FileMenuAction::Open,
            ProjectFileAction::Save => FileMenuAction::Save,
            ProjectFileAction::SaveAs => FileMenuAction::SaveProjectAs,
            ProjectFileAction::SaveCopy => FileMenuAction::SaveProjectCopy,
            ProjectFileAction::PackWithResults => FileMenuAction::PackProjectWithResults,
            ProjectFileAction::SaveAll => FileMenuAction::SaveAll,
            ProjectFileAction::CloseProject => FileMenuAction::CloseProject,
        },
    );
}

/// Carry out what the source feature handed back from a request because it
/// reaches past the feature's context, as the shell's table did in place:
/// open a deck or import a Verilog-A file through the file workflow,
/// import an LTspice or QSPICE schematic, show the selected instance in the
/// generated deck, open the symbol of the module the Verilog-A view
/// compiles, create the drafted device or the imported cells and open them
/// in Design, open a placed instance of the cell, and open the deck dropped
/// on the Netlist page.
pub(in crate::workbench) fn carry_out_code_hand_off(app: &mut RSpiceApp, hand_off: CodeHandOff) {
    match hand_off {
        CodeHandOff::OpenNetlist => file_action(app, FileMenuAction::OpenNetlist),
        CodeHandOff::NewDeck => {
            app.state.new_deck();
        }
        CodeHandOff::SaveDeckAs => {
            app.state.save_deck_as();
        }
        CodeHandOff::SaveNetlistAsDeck => {
            app.state.save_generated_as_deck();
        }
        CodeHandOff::ExportDeck => {
            app.state.export_stored_deck(false);
        }
        CodeHandOff::ExportDeckFiles => {
            app.state.export_stored_deck(true);
        }
        CodeHandOff::ImportVerilogA => file_action(app, FileMenuAction::ImportVerilogA),
        CodeHandOff::ImportLtspiceSchematic => {
            import_foreign_schematic(app, rspice_design::foreign_schematic::ForeignTool::Ltspice)
        }
        CodeHandOff::ImportQspiceSchematic => {
            import_foreign_schematic(app, rspice_design::foreign_schematic::ForeignTool::Qspice)
        }
        CodeHandOff::ImportKicadSchematic => {
            import_foreign_schematic(app, rspice_design::foreign_schematic::ForeignTool::Kicad)
        }
        CodeHandOff::ShowInNetlist => app.state.show_selected_instance_in_netlist(),
        CodeHandOff::VerilogAOpenSymbol => {
            activate_workspace(app, Workspace::Design);
            crate::workbench::app::code_adapters::open_veriloga_symbol(&mut app.state);
        }
        CodeHandOff::CreateVerilogADevice => {
            if let Err(error) = app.commit_new_veriloga_device() {
                app.state.code.new_veriloga_device.error = Some(error);
            }
        }
        CodeHandOff::ImportVerilogACells => {
            if let Err(error) = app.commit_veriloga_import()
                && let Some(form) = app.state.code.source_editing.veriloga.import_form.as_mut()
            {
                form.error = Some(error);
            }
        }
        CodeHandOff::OpenCellInstance(usage) => {
            // The schematic that holds the instance comes to the front in
            // Design, and only then is the instance selected and centred: its
            // id names an instance in that schematic and nowhere else. A
            // schematic that cannot be opened has said why on the status bar.
            app.state.open_workspace_view(usage.schematic.clone());
            if app.state.model.workspace.content.active_view == usage.schematic {
                // A line generated before the instance was deleted still
                // names it: the schematic opens and says so, rather than
                // selecting an id nothing on it carries.
                let placed = app
                    .state
                    .model
                    .schematic
                    .document()
                    .components
                    .iter()
                    .any(|component| component.id == usage.component_id);
                if placed {
                    rspice_app_workbench::workbench::app::reveal::placed_instance_in(
                        &mut app.state.model,
                        &mut app.state.workbench,
                        None,
                        usage.component_id,
                    );
                } else {
                    activate_workspace(app, Workspace::Design);
                    app.state.prompt(format!(
                        "{} is not on {} any more.",
                        usage.instance, usage.schematic.cell
                    ));
                }
            }
        }
        CodeHandOff::ShowNetInSchematic { schematic, net } => {
            // As an instance: the schematic first, then the net on it. A
            // net the drawing no longer has is said, not silently missed.
            app.state.open_workspace_view(schematic.clone());
            if app.state.model.workspace.content.active_view == schematic
                && !rspice_app_workbench::workbench::app::reveal::named_net_in(
                    &mut app.state.model,
                    &mut app.state.workbench,
                    &net,
                )
            {
                app.state
                    .prompt(format!("Net {net} is not on {} any more.", schematic.cell));
            }
        }
        CodeHandOff::OpenDroppedDeck(dropped) => {
            let new_project = !app.state.platform.project_lifecycle.is_open();
            app.state.open_dropped_deck(&dropped, new_project);
        }
        CodeHandOff::AddDeckFile(request) => {
            let (Ok(said) | Err(said)) = app.state.add_deck_file(request);
            if !said.is_empty() {
                app.state.prompt(said);
            }
        }
        // A run that needs more memory than is free may take the machine
        // down with it: the work it could lose is kept before it starts.
        CodeHandOff::RunAnyway => {
            rspice_app_services::workbench::app_state::session::autosave::write_now(
                &mut app.state,
                None,
            );
        }
    }
}

/// Carry out what the project feature handed over, as the feature did in
/// place: the Configurations command, opening the selected view where it is
/// edited, and what a library catalog change or a created or deleted
/// cell or view left outside the model, each with the revision it reserved,
/// in the order the change once did it.
pub(in crate::workbench) fn answer_project_request(app: &mut RSpiceApp, request: ProjectRequest) {
    match request {
        ProjectRequest::ConfigurationSets => {
            app.execute_command_key(ShellCommand::ConfigurationSets.key())
        }
        ProjectRequest::OpenView(reference, view_type) => {
            app.state.open_workspace_view(reference.clone());
            // Opened from the project, a view is opened to edit, though it
            // was last open as a read-only reference.
            let content = &mut app.state.model.workspace.content;
            if content.active_view == reference {
                content.set_active_read_only_reference(false);
            }
            // Source views are cell views too: Design shows a Verilog-A module's
            // editor and states what a SPICE or Verilog view is bound to.
            let workspace = match view_type {
                ViewType::Config => {
                    app.state.project.project_page = ProjectPage::Configuration;
                    Workspace::Project
                }
                _ => Workspace::Design,
            };
            app.execute_command_key(ShellCommand::OpenWorkspace(workspace).key());
        }
        ProjectRequest::OpenViewReadOnly(reference) => {
            app.state.open_workspace_view(reference.clone());
            let content = &mut app.state.model.workspace.content;
            if content.active_view == reference {
                content.set_active_read_only_reference(true);
            }
            app.execute_command_key(ShellCommand::OpenWorkspace(Workspace::Design).key());
        }
        ProjectRequest::SaveMigrationCopy => {
            let saved = app.state.save_project_copy();
            if saved {
                app.state.record(
                    LogSeverity::Info,
                    LogSource::Studio,
                    "Saved a migration copy that keeps the current technology; no technology was attached.",
                );
            }
        }
        ProjectRequest::OpenRootAndCheck(root) => {
            app.state.open_workspace_view(root);
            app.execute_command_key(ShellCommand::OpenWorkspace(Workspace::Design).key());
            let check = DesignCommand::CheckDesign.key();
            if app.command_key_enabled(check) {
                app.execute_command_key(check);
            }
        }
        ProjectRequest::CatalogChanged {
            pruned,
            mutation,
            notice,
        } => {
            apply_workspace_pruned(&mut app.state, pruned);
            if let Some(mutation) = mutation {
                publish_reserved_revision(app, mutation);
            }
            app.state
                .record(LogSeverity::Info, LogSource::Studio, notice);
        }
        ProjectRequest::CellViewsCreated {
            schematics,
            mutation,
            notice,
            open,
            veriloga,
            persist_global_veriloga,
        } => {
            let seeded = app.state.new_schematic_document();
            for reference in schematics {
                app.state
                    .model
                    .workspace
                    .insert_schematic_editor(reference.key(), seeded.clone());
            }
            publish_reserved_revision(app, mutation);
            app.state
                .record(LogSeverity::Info, LogSource::Studio, notice);
            if let Some(view) = open {
                app.state.open_workspace_view(view);
            }
            if let Some((view, receipt)) = veriloga.map(|seeded| *seeded)
                && app.state.model.workspace.content.active_view == view
            {
                app.state.workbench.activate(Workspace::Design);
                app.state.code.source_editing.veriloga.receipt = Some(receipt);
            }
            if persist_global_veriloga {
                persist_global_veriloga_library(&mut app.state.model);
            }
        }
        ProjectRequest::ViewOpened {
            mutation,
            view,
            veriloga,
            notice,
            persist_global_veriloga,
        } => {
            publish_reserved_revision(app, mutation);
            app.state.open_workspace_view(view);
            if let Some(receipt) = veriloga {
                app.state.workbench.activate(Workspace::Design);
                app.state.code.source_editing.veriloga.receipt = Some(*receipt);
            }
            app.state
                .record(LogSeverity::Info, LogSource::Studio, notice);
            if persist_global_veriloga {
                persist_global_veriloga_library(&mut app.state.model);
            }
        }
        ProjectRequest::CellOrViewDeleted {
            removed_sources,
            pruned,
            mutation,
            remove_placements,
            notice,
            persist_global_veriloga,
        } => {
            void_veriloga_evidence(&mut app.state, &removed_sources);
            for pruned in pruned {
                apply_workspace_pruned(&mut app.state, pruned);
            }
            for target in remove_placements {
                app.state.model.remove_deleted_master_placements(
                    target.library(),
                    target.cell(),
                    target.view(),
                    &target.display_path(),
                );
            }
            publish_reserved_revision(app, mutation);
            app.state
                .record(LogSeverity::Info, LogSource::Studio, notice);
            if persist_global_veriloga {
                persist_global_veriloga_library(&mut app.state.model);
            }
        }
        ProjectRequest::CreateProject => {
            let dialog = app.state.project.new_project.clone();
            match app.state.create_reviewed_project(&dialog) {
                Ok(()) => app.state.project.new_project = NewProjectDialogState::default(),
                Err(error) => app.state.project.new_project.error = Some(error),
            }
        }
        ProjectRequest::OpenCreateHierarchy => {
            rspice_app_design::workbench::app::dialogs::hierarchy::create::open_create_hierarchy_dialog(
                &mut app.state.design.create_hierarchy,
                &app.state.model,
                &mut app.state.workbench,
            );
        }
        ProjectRequest::CommitCheckAndSave => app.commit_check_and_save(),
        ProjectRequest::OpenAnyway => {
            crate::workbench::app_state::services_access::open_anyway(&mut app.state);
        }
        ProjectRequest::GoOnLeaving { action, recent } => {
            if let Some((action, path, kind)) =
                go_on_leaving(&mut app.state, Leaving { action, recent })
            {
                app.execute_pending_action(action, path, kind, None);
            }
        }
    }
}

/// Publish the revision a catalog change reserved, once what the change
/// left outside the model has been carried out.
fn publish_reserved_revision(app: &mut RSpiceApp, mutation: ReservedLibraryRevision) {
    let mutation = mutation.take();
    debug_assert!(
        mutation.is_some(),
        "a reserved revision is published once, by the answer"
    );
    if let Some(mutation) = mutation {
        app.state.model.publish_project_library_mutation(mutation);
    }
}

/// Imports an LTspice or QSPICE schematic, asking for the file.
pub(in crate::workbench) fn import_foreign_schematic(
    app: &mut RSpiceApp,
    tool: rspice_design::foreign_schematic::ForeignTool,
) {
    #[cfg(not(target_arch = "wasm32"))]
    crate::workbench::workflows::foreign_schematic_workflow::import_foreign_schematic_with_dialog(
        app, tool,
    );
    #[cfg(target_arch = "wasm32")]
    {
        let _ = tool;
        if let Some(refusal) =
            rspice_app_services::workbench::slots::platform::foreign_import_refusal_in(
                &app.state.model,
                &app.state.platform,
            )
        {
            app.state
                .prompt(format!("The schematic cannot be imported: {refusal}."));
        }
    }
}
