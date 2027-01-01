//! The shell's own dialogs: About, the shortcut reference and the Help Center.

/// What the shell keeps open between frames.
#[derive(Debug, Clone, Default)]
pub(crate) struct ShellState {
    /// One Save All can own the open project's canonical file.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) project_save:
        Option<std::rc::Rc<crate::workbench::session::project_transactions::PendingProjectSave>>,
    /// About dialog
    pub about: bool,
    /// Shortcuts help dialog
    pub shortcuts_help: bool,
    /// Shortcuts help filter text — nobody reads 45 unfiltered rows
    pub shortcuts_filter: String,
    /// Versioned help, migration, diagnostics, support, and notices manager.
    pub(crate) help_center: crate::workbench::app::dialogs::help::HelpCenterDialogState,
    /// Flag to signal that application exit has been requested (after confirmation)
    pub(crate) exit_requested: bool,
    /// The close under way was answered: its unsaved work is saved or given
    /// up, so it goes through instead of asking again. Taken back when that
    /// close is called off; what it gave up goes once RSpice really closes.
    pub(crate) exit_answered: bool,
    /// What the host of a live session asked for, which ends the session.
    pub(crate) leaves_live_session:
        Option<crate::workbench::app::project_transactions::LeavesLiveSession>,
    /// The exit was answered while a simulation ran: RSpice stops it and
    /// exits once it has ended and its results so far are kept.
    pub(crate) exit_once_run_stops: bool,
    /// Quitting asks whether to wait for the save copying its results to
    /// another volume, or to quit without saving.
    pub(crate) quit_while_saving: bool,
    /// Quitting asks whether to stop the page that is being published.
    pub(crate) quit_while_publishing: bool,
    /// Quitting waits for a project on its way to the cloud.
    pub(crate) quit_while_sending:
        crate::workbench::app::dialogs::quit_while_sending::QuitWhileSending,
    /// Closing waits while the session's results go into its folder, and
    /// closes once they are there.
    pub(crate) closing_for_session_results: bool,
    /// Whether the focused source editor has keys of this frame still to
    /// apply, which it does as the page draws.
    pub(crate) editor_keys_pending: bool,
    /// The commands raised while the editor's keys were pending, carried out
    /// in the order they were raised once the page has drawn.
    pub(crate) held_commands: Vec<rspice_app_state::state::command_catalog::CommandKey>,
    /// The commands raised while a field was being typed in, carried out in
    /// the order they were raised once the field has let go and its page has
    /// taken what it held.
    pub(crate) field_commands: Vec<rspice_app_state::state::command_catalog::CommandKey>,
    /// The computer shuts down, and the work is written again once the field
    /// being typed in has let go.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) keep_typed_text: bool,
    /// What the last save, or a question before an exit, leaves out: the
    /// sentence that names the field whose text does not read. None when
    /// every field read, and once a command that waits for them all ran.
    pub(crate) left_out: Option<String>,
    /// A deck file opened from disk while it is read away from the frame,
    /// its tab in front saying it is reading.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) opening_deck: Option<crate::workbench::session::deck_transactions::OpeningDeck>,
    /// The form that asks what a schematic being imported leaves open.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) import_form:
        Option<crate::workbench::workflows::foreign_schematic_workflow::question::ImportForm>,
    /// The comparison of the open deck's text, edited back, with the text it
    /// was last saved with.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) saved_text: crate::workbench::session::deck_transactions::SavedTextCompare,
}
