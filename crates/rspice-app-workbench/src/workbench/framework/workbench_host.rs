//! The host the workbench's own containers are drawn for.
//!
//! [`Host`] keys its points and menus by types it leaves to the host. The
//! workbench's containers (the chrome, the docks, the stage, the palette and
//! the framework's dialogs) are drawn for the one host the shell runs, so they
//! name it by the workbench's own keys, and they read and change the session
//! through it rather than through the application that holds the session.

use super::host::{DocumentHost, Host, ProblemsHost};
use crate::diagnostics::LogAnchor;
use crate::state::CellViewRef;
use crate::workbench::app_state::Model;
use crate::workbench::app_state::diagnostic_store::DiagnosticRoute;
use crate::workbench::app_state::diagnostic_store::listing::ListingSource;
use crate::workbench::app_state::waivers::WaiverTarget;
use crate::workbench::layout::LayoutSpec;
use crate::workbench::lifecycle::project_lifecycle::{LifecycleSource, PlatformState};
use crate::workbench::state::workbench_session::WorkspaceDocument;
use crate::workbench::state::{WorkbenchSession, Workspace, WorkspaceDocumentId};

/// A [`Host`] keyed by the workbench's own types, and the session it holds.
///
/// The menus a host hands over are the title bar's own types, which sit above
/// this trait, so the title bar names them where it draws them.
pub trait WorkbenchHost: Host<WorkspaceKey = Workspace, Layout = LayoutSpec> {
    /// The session a container is handed whole, for the pages that draw from
    /// it and change it in the same pass: the console's host, the documents'
    /// host and the project lifecycle's source.
    type Session: ConsoleHost
        + DocumentHost<
            WorkspaceKey = Workspace,
            DocumentId = WorkspaceDocumentId,
            Document = WorkspaceDocument,
        > + LifecycleSource
        + 'static;

    /// The session, for a page drawn from it.
    fn session(&self) -> &Self::Session;

    /// The session, for a page that changes it as it draws.
    fn session_mut(&mut self) -> &mut Self::Session;

    /// The workbench session: what is showing, the docks, drawers and
    /// dialogs around it, and the outbox.
    fn workbench(&self) -> &WorkbenchSession;

    /// The workbench session, to change.
    fn workbench_mut(&mut self) -> &mut WorkbenchSession;

    /// The engineering model: the project, its libraries, the schematic and
    /// the simulation.
    fn model(&self) -> &Model;

    /// The engineering model, to change.
    fn model_mut(&mut self) -> &mut Model;

    /// The platform's record: the project lifecycle and the autosave
    /// preference.
    fn platform(&self) -> &PlatformState;

    /// Whether a run is being prepared, a preflight check or a deck's run,
    /// or a plan's run waits for memory, which the run control offers to
    /// stop.
    fn run_preparing(&self) -> bool;

    /// Whether anything modal the shell lists is open, which owns the
    /// keyboard and the pointer for the frame.
    fn application_modal_open(&self) -> bool;

    /// Project and independent file edits shown by the window title.
    fn title_has_unsaved_work(&self) -> bool;

    /// Whether the device-model editor holds a draft with unsaved changes.
    fn model_draft_unsaved(&self) -> bool;

    /// The configuration whose edits on the Configuration page are not
    /// applied, by name.
    fn unapplied_configuration_edits(&self) -> Option<String>;

    /// Open `reference` as the design's active view.
    fn open_cell_view(&mut self, reference: CellViewRef);

    /// Show `model` from `library` in the Models workspace's catalog.
    fn show_catalog_model(&mut self, library: &str, model: String);

    /// Show the waveform `waveform` of analysis `analysis` of retained run
    /// `run` in the Results workspace.
    fn show_signal(&mut self, run: usize, analysis: usize, waveform: usize);

    /// Open `recent`, a file from the recent-files list, asking first about
    /// unsaved changes as opening any file does.
    fn open_recent_file(&mut self, recent: crate::services::recent_files::RecentFile);
}

/// The session the console's pages draw from: the model, the workbench
/// session with the Problems page's own view, and the shell's answers for a
/// log line's anchor and a finding's waiver.
pub trait ConsoleHost: ProblemsHost + ListingSource {
    /// The engineering model the log and the findings belong to.
    fn model(&self) -> &Model;

    /// The engineering model, to change.
    fn model_mut(&mut self) -> &mut Model;

    /// The workbench session: the console's views, the open documents, the
    /// prompt and the toasts.
    fn workbench(&self) -> &WorkbenchSession;

    /// The workbench session, to change.
    fn workbench_mut(&mut self) -> &mut WorkbenchSession;

    /// Leave the console for whatever `anchor` names.
    fn jump_to_log_anchor(&mut self, anchor: LogAnchor);

    /// Why a line carrying `anchor` cannot be followed, or `None` if it can.
    fn log_anchor_refusal(&self, anchor: &LogAnchor) -> Option<String>;

    /// Why a finding carrying `route`, a route that is not an anchor, cannot
    /// be followed now, or `None` if it can: what it names has gone since the
    /// finding was made, or cannot be changed here. Asked before the row is
    /// drawn, so the row is drawn as no jump and says why.
    fn diagnostic_route_refusal(&self, route: &DiagnosticRoute) -> Option<String>;

    /// Why the quick fix offered for the netlist finding `finding` cannot be
    /// applied now, or `None` if it can, asked before its menu row is drawn.
    fn quick_fix_refusal(&self, finding: uuid::Uuid) -> Option<String>;

    /// Waive the finding at `target` for `reason`, as an edit of the document
    /// that stores it.
    fn waive_finding(&mut self, target: &WaiverTarget, reason: &str) -> Result<(), String>;

    /// Remove the waiver stored at `target`.
    fn remove_finding_waiver(&mut self, target: &WaiverTarget) -> Result<(), String>;

    /// Whether the dock offers its Cursors page: while a sheet with cursors
    /// is shown.
    fn offers_cursors(&self) -> bool {
        false
    }

    /// Draw the Cursors page.
    fn cursors_page(&mut self, _ui: &mut egui::Ui) {}

    /// Whether the dock offers its Calculator page: while Results is in
    /// front.
    fn offers_calculator(&self) -> bool {
        false
    }

    /// Draw the Calculator page.
    fn calculator_page(&mut self, _ui: &mut egui::Ui) {}

    /// Whether the page in front has a plot of its own for the dock's Plot
    /// page, which then draws it in place of a run's.
    fn offers_page_plot(&self) -> bool {
        false
    }

    /// The state of the result the Plot page draws, when it is one the
    /// reader should notice, for the page's tab to carry.
    fn plot_status(&mut self) -> Option<rspice_results_ui::operational::ResultOperationalStatus> {
        None
    }

    /// Draw the Plot page: its toolbar band, then the retained result's
    /// plot, or the plot the page in front has of its own, flush to the
    /// dock's sides and foot. `run_plan` is what Run plan answers now, for
    /// the Run again the band's state offers.
    fn plot_page(
        &mut self,
        _ui: &mut egui::Ui,
        _run_plan: crate::workbench::framework::command_registry::CommandAvailability,
    ) {
    }

    /// Draw the Measurements page over the shown result; `false` when it
    /// draws none, for the console's own page to stand.
    fn measurements_page(&mut self, _ui: &mut egui::Ui) -> bool {
        false
    }

    /// How many rows the Measurements page draws over the shown result, for
    /// its tab's badge; `None` when it draws none.
    fn measurements_count(&self) -> Option<usize> {
        None
    }
}
