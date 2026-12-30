//! Whether a command can run right now: the one predicate every menu row,
//! toolbar button, palette entry and shortcut asks before it acts, and the
//! test [`ShellCommand::availability`] builds its reasons on.

use super::*;
use rspice_app_workbench::workbench::framework::feature::held_back;

impl ShellCommand {
    pub fn is_enabled(self, app: &RSpiceApp) -> bool {
        let state = &app.state;
        // The dispatcher's own guards, so what is drawn enabled is what runs.
        if held_back(self.declared_spec().flags, &state.platform).is_some() {
            return false;
        }
        if cfg!(target_arch = "wasm32") && self.needs_desktop_windows() {
            return false;
        }
        match self {
            Self::OpenWorkspace(workspace) => {
                workspace_available(state.platform.project_lifecycle.is_open(), workspace)
            }
            Self::RevertActiveDocument => {
                // A file of a deck on disk in front of the Netlist page
                // reverts on its own, when it holds edits and its file is
                // on disk; anything else reverts with the project.
                #[cfg(not(target_arch = "wasm32"))]
                if state.workbench.workspace == rspice_app_state::workbench::workspace::Workspace::Netlist
                    && let Some((_, file)) =
                        rspice_app_code::workbench::documents::deck_files::discard::front_file(
                            &state.code.netlist,
                        )
                {
                    return rspice_app_code::workbench::documents::deck_files::discard::reverts(file)
                        && !state.model.simulation.execution.has_active_execution();
                }
                state.platform.project_lifecycle.accepted().is_some()
                    && rspice_app_services::workbench::lifecycle::project_lifecycle::active_document_is_dirty(
                        state,
                    )
                    && !state.model.simulation.execution.has_active_execution()
            }
            // Typed into the plot's own window, Close closes that window.
            Self::CloseActiveDocument => {
                state.workbench.drawing_plot_window
                    || rspice_app_services::workbench::lifecycle::project_lifecycle::can_close_active_document(state)
                    || front_closable_tab(state).is_some()
            }
            Self::RepeatLastCommand => {
                active_schematic_editor(app)
                    && vocabulary::last_repeatable(
                        state.workbench.last_repeatable_command.as_deref(),
                    )
                    .is_some_and(|spec| app.command_key_enabled(spec.key))
            }
            Self::ConfigurationSets => state.platform.project_lifecycle.is_open(),
            Self::NewApplicationWindow
            | Self::DetachDocument
            | Self::MoveDocumentToWindow
            | Self::ReattachDocument
            | Self::ConsolidateWindows
            | Self::MonitorRecovery
                if state.application_modal_open() =>
            {
                false
            }
            Self::NewApplicationWindow => true,
            Self::DetachDocument => {
                rspice_app_workbench::workbench::chrome::document_bar::document_descriptors(state)
                    .iter()
                    .any(|document| document.open && document.active)
            }
            Self::MoveDocumentToWindow => {
                state.workbench.window_session.windows().count() > 1
                    && rspice_app_workbench::workbench::chrome::document_bar::document_descriptors(
                        state,
                    )
                    .iter()
                    .any(|document| document.open && document.active)
            }
            Self::ReattachDocument => {
                !state.workbench.window_session.current().is_primary()
                    && rspice_app_workbench::workbench::chrome::document_bar::document_descriptors(
                        state,
                    )
                    .iter()
                    .any(|document| document.open && document.active)
            }
            Self::ConsolidateWindows => state.workbench.window_session.windows().count() > 1,
            Self::MonitorRecovery => {
                state.workbench.window_session.windows().count() > 1
                    || state.workbench.plot_window_open()
            }
            // Where the plot's band offers Pop out: a page that plots in
            // the dock, holding a result, with the plot docked.
            Self::PopOutPlot => {
                !state.workbench.plot_in_window()
                    && state.workbench.offers_plot(
                        state.platform.project_lifecycle.is_open(),
                        state.model.simulation.retained.has_retained_result_dataset(),
                    )
            }
            Self::DockPlot => state.workbench.plot_in_window(),
            Self::PreviousDocument | Self::NextDocument => {
                rspice_app_workbench::workbench::chrome::document_bar::document_descriptors(state)
                    .iter()
                    .filter(|document| document.open)
                    .count()
                    > 1
            }
            Self::CloseOtherDocuments => {
                rspice_app_workbench::workbench::chrome::document_bar::document_descriptors(state)
                    .iter()
                    .any(|document| document.open && document.closable && !document.active)
            }
            Self::CloseAllDocuments => {
                rspice_app_workbench::workbench::chrome::document_bar::document_descriptors(state)
                    .iter()
                    .any(|document| document.open && document.closable)
            }
            // A run's log is a record; only the session's log is cleared.
            Self::ClearConsole => match state.workbench.console_page {
                ConsolePage::Console => {
                    state.workbench.console_view.channel == ConsoleChannel::Session
                        && !state.model.log_buffer.is_empty()
                }
                ConsolePage::Plot
                | ConsolePage::Problems
                | ConsolePage::Measurements
                | ConsolePage::Calculator
                | ConsolePage::Runs
                | ConsolePage::References => false,
            },
            _ => true,
        }
    }

    /// Whether the state this command switches is on right now, for a
    /// command that switches one; `None` for a command that acts once.
    ///
    /// Each reading is the one the command flips, so choosing the row always
    /// turns its mark over.
    pub fn checked(self, app: &RSpiceApp) -> Option<bool> {
        let workbench = &app.state.workbench;
        match self {
            Self::ToggleNavigator => Some(workbench.navigator_visible),
            Self::ToggleInspector => Some(workbench.inspector_visible),
            Self::ToggleConsole => Some(workbench.console_visible),
            Self::ToggleFullScreen => Some(workbench.full_screen_presentation),
            _ => None,
        }
    }
}
