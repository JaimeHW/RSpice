//! Replacing what the session executes against.
//!
//! Opening, closing or replacing a design or a project retires everything the
//! previous one left behind: its netlist, runs and results, its findings and
//! the viewers drawn from them. Every feature holds part of that state, so the
//! replacement is one session transaction that clears each part in turn, in
//! a fixed order, within one frame; no frame ever shows two designs' state.

use super::AppState;

impl AppState {
    /// Replace all execution context, including project-owned marker identity,
    /// and state the replacement in the Console.
    ///
    /// The Console carries on across a project switch: it is the session's
    /// log, not the project's. So `announcement`, "Opened project amp (…)",
    /// is where one project's history ends and the next one's begins, and
    /// every replacement passes through here so that each states itself
    /// exactly once however it was reached.
    pub(crate) fn replace_project_execution_context(&mut self, announcement: impl Into<String>) {
        self.clear_design_execution_context();
        self.results.clear_project_scoped(&self.model.preferences);
        self.record(
            rspice_app_state::diagnostics::LogSeverity::Info,
            rspice_app_state::diagnostics::LogSource::Studio,
            announcement,
        );
    }

    /// Clear execution and viewer state tied to the previous design document.
    ///
    /// Use when replacing the active schematic with unrelated design
    /// content. File identity and dirty state are intentionally left to the
    /// caller because open/import/new workflows each own those semantics.
    pub(crate) fn clear_design_execution_context(&mut self) {
        self.model.design_execution_epoch = self.model.design_execution_epoch.wrapping_add(1);
        self.model.workspace.content.decks.clear();
        self.model.workspace.content.decks_dirty = false;
        self.model.simulation = rspice_app_state::state::SimulationState::default();
        // What is said of a save, a deck or a test of this design is about
        // nothing the next one holds.
        self.workbench.toasts.withdraw_every_subject();
        // A notice's "Open in Results", "Open in Verify" or "Show plot" names its run by number, and the new
        // history numbers its runs from one again: kept, the offer would
        // open this design's run of the same number. The other notices stay,
        // as does "Show in Console": the session's log outlives the design.
        self.workbench.toasts.retire_offers(|action| {
            matches!(
                action,
                rspice_app_workbench::ui::widgets::NotificationAction::OpenRunInResults { .. }
                    | rspice_app_workbench::ui::widgets::NotificationAction::OpenRunInVerify { .. }
                    | rspice_app_workbench::ui::widgets::NotificationAction::ShowPlot { .. }
            )
        });
        self.code.netlist = Default::default();
        *self.model.netlist_artifacts = Default::default();
        *self.runs.manual_run = Default::default();
        self.code.source_editing = Default::default();
        self.code.netlist_open_documents.clear();
        self.results.clear_design_scoped(&self.model.preferences);
        self.model.design_checks.drc_results = None;
        self.model.design_checks.drc_checked_version = 0;
        self.model.clear_all_design_checks();
        // The renames a revert would take back and the ports each generated
        // symbol was drawn for belong to the design being replaced, whose
        // symbols the next one does not hold.
        self.model.unsaved_pin_renames.clear();
        self.model.generated_symbol_ports.clear();
        self.model.hand_drawn_symbol_ports.clear();
        // Problems are project-scoped under the source-workspace contract.
        // Clear them in the same transaction as documents and results so a
        // replacement can never render one frame containing two designs'
        // findings. The Console is not cleared: it
        // is the session's chronological record, and keeps the history from
        // before the replacement.
        self.model.diagnostics.clear();
        // The reading position goes with the findings it was read over: a
        // filter carried into another design hides conditions nobody there
        // chose to hide.
        self.workbench.problems_view = Default::default();
        self.results.analysis.clear_specialized_viewer_data();
    }

    /// Restore the signal sets a project saved, when it is opened or its
    /// result history is reverted.
    pub(crate) fn restore_result_signal_sets(
        &mut self,
        signal_sets: Vec<rspice_app_state::state::result_presentation::SignalSet>,
    ) {
        rspice_app_results::workbench::documents::result_document::restore_signal_sets(
            &mut self.results_parts(),
            signal_sets,
        );
    }
}
