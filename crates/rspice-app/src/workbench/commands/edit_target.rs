//! The shell's edit target: where each of the workbench's routed commands
//! goes, asked in the order it always has been.
//!
//! Undo and Redo step the netlist page's own history where that page is in
//! front with a step to take, the model's while one is being edited in Models,
//! and the design feature's everywhere else. The edit and view commands go to
//! the part in front that takes them: Results first, then the design feature.
//! Find opens the netlist page's find bar there, the parts' filter in Models,
//! the Navigator's search anywhere else, and in a Verilog-A cell view the
//! source find. Cancel lets go of what the design workspace holds first, then
//! of Results' cursors, and last steps the schematic's interaction back. While
//! the plot holds the keyboard, these commands are the plot's.

use crate::workbench::RSpiceApp;
use rspice_app_code::workbench::code::SourceFeature;
use rspice_app_code::workbench::code::commands::SourceCommand;
use rspice_app_design::workbench::app::actions::workspace::HistoryDirection;
use rspice_app_design::workbench::design::DesignFeature;
use rspice_app_models::workbench::models::ModelsFeature;
use rspice_app_project::workbench::project::ProjectFeature;
use rspice_app_results::workbench::results::ResultsFeature;
use rspice_app_workbench::workbench::framework::command_registry::{
    CommandAvailability, WorkbenchCommand,
};
use rspice_app_workbench::workbench::framework::feature::held_back;
use rspice_app_workbench::workbench::framework::requests::{SourceEditorRequest, StandardCommand};
use rspice_app_workbench::workbench::state::workbench_session::WorkbenchSession;

use super::{
    active_schematic_editor, active_symbol_editor, history_command, netlist_history_steps,
};

/// The request the active source editor takes in `command`'s place, with
/// whether it accepts it: a read-only editor refuses a request that would
/// change its text, Undo and Redo need a step of its history to take, and
/// Cut and Copy need selected text.
/// `None` when no source editor takes the command, as none does while the
/// plot holds the keyboard.
pub(in crate::workbench) fn source_editor_redirect(
    command: WorkbenchCommand,
    workbench: &WorkbenchSession,
) -> Option<(SourceEditorRequest, bool)> {
    if workbench.plot_holds_keys() {
        return None;
    }
    let request = command.source_editor_request()?;
    let editor = workbench.active_source_editor?;
    let accepted = match request {
        SourceEditorRequest::Standard(StandardCommand::Undo) => editor.editable && editor.can_undo,
        SourceEditorRequest::Standard(StandardCommand::Redo) => editor.editable && editor.can_redo,
        SourceEditorRequest::Standard(StandardCommand::Cut) => {
            editor.editable && editor.has_selection
        }
        SourceEditorRequest::Standard(StandardCommand::Copy) => editor.has_selection,
        _ => editor.editable || !request.mutates_source(),
    };
    Some((request, accepted))
}

impl RSpiceApp {
    /// Whether `command` would run if raised now: the dispatcher's own
    /// guards first, so what is drawn enabled is what runs, then the source
    /// editor that takes it in its place, then the part that takes it here.
    pub(in crate::workbench) fn workbench_command_enabled(
        &self,
        command: WorkbenchCommand,
    ) -> bool {
        let state = &self.state;
        if held_back(command.declared_spec().flags, &state.platform).is_some() {
            return false;
        }
        if let Some((_, accepted)) = source_editor_redirect(command, &state.workbench) {
            return accepted;
        }
        match command {
            // The netlist page's own history is the shell's to step; the
            // design feature's part answers for every other.
            WorkbenchCommand::Undo | WorkbenchCommand::Redo => {
                let direction = if command == WorkbenchCommand::Undo {
                    HistoryDirection::Undo
                } else {
                    HistoryDirection::Redo
                };
                (netlist_history_steps(state, direction)
                    && !state.model.safe_mode.project_read_only()
                    && !state.schematic_edit_in_progress())
                    || self.routed_command_key_enabled(command.key()) == Some(true)
            }
            // Whether the part that takes an edit or view command here can
            // carry it out: Results where it is in front, the design feature
            // in a schematic or symbol editor.
            WorkbenchCommand::Cut
            | WorkbenchCommand::Copy
            | WorkbenchCommand::Paste
            | WorkbenchCommand::Duplicate
            | WorkbenchCommand::Delete
            | WorkbenchCommand::SelectAll
            | WorkbenchCommand::DeselectAll
            | WorkbenchCommand::ZoomIn
            | WorkbenchCommand::ZoomOut
            | WorkbenchCommand::ZoomFit
            | WorkbenchCommand::ZoomOneToOne
            | WorkbenchCommand::ZoomToSelection
            | WorkbenchCommand::ZoomBox
            | WorkbenchCommand::ZoomPrevious => {
                self.routed_command_key_enabled(command.key()) == Some(true)
            }
            // Find runs wherever a part answers it, or else searches the
            // source bundle; a part that takes it and refuses it (a symbol,
            // with nothing to find) keeps it off.
            WorkbenchCommand::FindInDesign => {
                self.routed_command_key_enabled(command.key()) != Some(false)
            }
            WorkbenchCommand::Cancel => true,
        }
    }

    /// Whether `command` can run here, and why not.
    pub(in crate::workbench) fn workbench_command_availability(
        &self,
        command: WorkbenchCommand,
    ) -> CommandAvailability {
        if let Some(reason) = held_back(command.declared_spec().flags, &self.state.platform) {
            return CommandAvailability::Disabled(reason);
        }
        if self.workbench_command_enabled(command) {
            return CommandAvailability::Available;
        }
        // A read-only document refuses every edit, history included, and
        // says so rather than that there is nothing to undo.
        if let Some(editor) = self.state.workbench.active_source_editor
            && !editor.editable
            && command
                .source_editor_request()
                .is_some_and(SourceEditorRequest::mutates_source)
        {
            return CommandAvailability::Disabled("the document is read-only");
        }
        // Text is cut or copied from a selection, which a source editor
        // holds none of until the reader selects some.
        if self.state.workbench.active_source_editor.is_some()
            && matches!(command, WorkbenchCommand::Cut | WorkbenchCommand::Copy)
        {
            return CommandAvailability::Disabled("nothing is selected");
        }
        // The part that takes the command here and refuses it says why in
        // its own words, as its refusal would.
        if source_editor_redirect(command, &self.state.workbench).is_none()
            && let Some(reason) = self.routed_command_refusal(command.key())
        {
            return CommandAvailability::refused(reason);
        }
        // The library's edit verbs act on the stimuli its list selects.
        if self.state.workbench.workspace
            == rspice_app_state::workbench::workspace::Workspace::Stimulus
        {
            let read_only = self.state.model.stimuli_refusal().is_some();
            match command {
                WorkbenchCommand::Cut | WorkbenchCommand::Duplicate | WorkbenchCommand::Delete
                    if read_only =>
                {
                    return CommandAvailability::Disabled("the project is open read-only");
                }
                WorkbenchCommand::Cut
                | WorkbenchCommand::Copy
                | WorkbenchCommand::Duplicate
                | WorkbenchCommand::Delete => {
                    return CommandAvailability::Disabled("select a stimulus");
                }
                WorkbenchCommand::SelectAll => {
                    return CommandAvailability::Disabled("the library has no stimuli");
                }
                _ => {}
            }
        }
        CommandAvailability::Disabled(match command {
            // A step taken mid-drag would be folded into the drag when it
            // lands, so the history waits for the edit to finish or cancel.
            WorkbenchCommand::Undo | WorkbenchCommand::Redo
                if self.state.schematic_edit_in_progress() =>
            {
                "finish or cancel the edit in progress first"
            }
            WorkbenchCommand::Undo => "nothing to undo",
            WorkbenchCommand::Redo => "nothing to redo",
            WorkbenchCommand::Cut
            | WorkbenchCommand::Copy
            | WorkbenchCommand::Duplicate
            | WorkbenchCommand::Delete => "select an editable object",
            WorkbenchCommand::Paste
                if active_schematic_editor(self) || active_symbol_editor(self) =>
            {
                "the drawing is read-only"
            }
            WorkbenchCommand::Paste => "open a schematic or symbol",
            WorkbenchCommand::DeselectAll | WorkbenchCommand::ZoomToSelection => {
                "nothing is selected"
            }
            WorkbenchCommand::ZoomPrevious
                if !active_schematic_editor(self)
                    && !active_symbol_editor(self)
                    && self.routed_command_key_enabled(command.key()).is_none() =>
            {
                "open a schematic or symbol"
            }
            WorkbenchCommand::ZoomPrevious => "the view has not changed yet",
            WorkbenchCommand::FindInDesign => "a symbol has no instances or nets to find",
            _ => "command is unavailable in this context",
        })
    }

    /// Carry out `command` once the dispatcher's prologue has let it
    /// through, in the part that takes it where the reader is working.
    /// Anywhere no part takes an edit or view command there is nothing to
    /// edit or move, so nothing happens.
    pub(in crate::workbench) fn carry_out_workbench_command(&mut self, command: WorkbenchCommand) {
        let key = command.key();
        match command {
            WorkbenchCommand::Undo => history_command(self, HistoryDirection::Undo),
            WorkbenchCommand::Redo => history_command(self, HistoryDirection::Redo),
            WorkbenchCommand::Cut
            | WorkbenchCommand::Copy
            | WorkbenchCommand::Paste
            | WorkbenchCommand::Duplicate
            | WorkbenchCommand::Delete
            | WorkbenchCommand::SelectAll
            | WorkbenchCommand::DeselectAll
            | WorkbenchCommand::ZoomIn
            | WorkbenchCommand::ZoomOut
            | WorkbenchCommand::ZoomFit
            | WorkbenchCommand::ZoomOneToOne
            | WorkbenchCommand::ZoomToSelection
            | WorkbenchCommand::ZoomBox
            | WorkbenchCommand::ZoomPrevious => {
                self.route_command_key(key);
            }
            // A Verilog-A cell view has no instances or nets to find, so
            // Find searches its source bundle there.
            WorkbenchCommand::FindInDesign => {
                if !self.route_command_key_to::<SourceFeature>(key)
                    && !self.route_command_key_to::<ModelsFeature>(key)
                    && !self.route_command_key_to::<DesignFeature>(key)
                {
                    self.execute_command_key(SourceCommand::FindCodeDocument.key());
                }
            }
            // The plot that holds the keyboard lets go of its own cursors
            // and of nothing the drawing holds.
            WorkbenchCommand::Cancel if self.state.workbench.plot_holds_keys() => {
                self.route_command_key_to::<ResultsFeature>(key);
            }
            WorkbenchCommand::Cancel => {
                if !self.route_command_key_to::<DesignFeature>(key)
                    && !self.route_command_key_to::<ResultsFeature>(key)
                    && !self.route_command_key_to::<ProjectFeature>(key)
                {
                    self.state.model.schematic.cancel_interaction_step();
                }
            }
        }
    }
}
