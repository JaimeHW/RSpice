//! The application data.
//!
//! [`AppState`] is everything a session owns and everything a workflow reads:
//! the design, the simulation, the document engines' session state, and the
//! dialogs' visibility. It is deliberately separate from
//! [`RSpiceApp`](crate::workbench::app::RSpiceApp), which owns the frame loop
//! and drives this state — a module that needs to read or mutate the session
//! should depend on the data, not on the application root.
//!
//! Behaviour that queries a specific concern lives with that concern, as an
//! `impl AppState` block in the owning module (netlist run gating in
//! `documents::netlist_document`, modal arbitration in
//! `workflows::project_workflow`). Only accessors over this struct's own
//! fields are defined here.

mod design_access;
#[cfg(test)]
mod design_test_support;
mod execution_context;
mod full_screen;
#[cfg(test)]
mod modal_gate_tests;
mod model_access;
mod run_access;
use rspice_app_runs::workbench::app_state::run_preflight;
mod schematic_drag;
pub(crate) mod services_access;
pub(crate) mod session;
#[cfg(test)]
mod stack_budget;
mod transaction;

use crate::workbench::slots::ShellState;
use rspice_app_cloud::workbench::slots::cloud::CloudState;
use rspice_app_code::workbench::slots::code::SourceState;
use rspice_app_design::workbench::slots::design::DesignState;
use rspice_app_hardcopy::workbench::slots::hardcopy::HardcopyState;
use rspice_app_models::workbench::slots::models::ModelsState;
use rspice_app_project::workbench::slots::project::ProjectState;
use rspice_app_results::workbench::documents::result_document::{ResultsParts, ResultsReads};
use rspice_app_results::workbench::slots::results::ResultsState;
use rspice_app_runs::workbench::slots::runs::RunsState;
use rspice_app_services::services::recent_files::RecentKind;
use rspice_app_services::workbench::slots::platform::remember_recent_file;
#[cfg(test)]
use rspice_app_services::workbench::slots::platform::trim_recent_files;
use rspice_app_settings::workbench::app_state::session::preferences_file::PreferencesFileParts;
use rspice_app_settings::workbench::app_state::session::shortcut_library::ShortcutLibraryParts;
use rspice_app_settings::workbench::slots::settings::SettingsState;
use rspice_app_sheets::workbench::slots::sheets::SheetsState;
use rspice_app_simulate::workbench::slots::simulate::SimulateState;
use rspice_app_state::state::notices::NoticeKind;
use rspice_app_state::state::{RunEvent, RunEventSink};

use rspice_app_state::workbench::app_state::model::Model;
// The platform services' own state, which they name beside the model.
use rspice_app_services::workbench::slots::platform::PlatformState;

/// Main application state container
#[derive(Clone)]
pub struct AppState {
    /// The shared project model: the design, its simulation and checks, the
    /// libraries, and the evidence two or more features read. Inline, so the
    /// state moves at the size it had before these fields were gathered.
    pub(crate) model: Model,
    /// The shell's own dialogs. Inline: a few flags and a filter.
    pub(crate) shell: ShellState,
    /// The platform services' runtime state.
    pub(crate) platform: Box<PlatformState>,
    /// What each feature keeps open between frames: its dialogs and the
    /// drafts they edit. Boxed, so a moved state carries a pointer per
    /// feature rather than every feature's dialogs.
    pub(crate) design: Box<DesignState>,
    pub(crate) code: Box<SourceState>,
    pub(crate) simulate: Box<SimulateState>,
    pub(crate) project: Box<ProjectState>,
    pub(crate) results: Box<ResultsState>,
    pub(crate) hardcopy: Box<HardcopyState>,
    pub(crate) settings: Box<SettingsState>,
    pub(crate) cloud: Box<CloudState>,
    pub(crate) sheets: Box<SheetsState>,
    pub(crate) models: Box<ModelsState>,
    /// What watching the simulations in flight keeps between frames.
    pub(crate) runs: Box<RunsState>,
    /// Canonical workbench navigation and responsive layout state.
    pub(crate) workbench:
        Box<rspice_app_workbench::workbench::state::workbench_session::WorkbenchSession>,
    /// Runtime-only chord/prefix authority. Partial sequences are never
    /// serialized or restored across application sessions.
    pub(crate) shortcut_resolver:
        rspice_app_workbench::workbench::app_state::session::shortcuts::ShortcutResolverState,
}

impl Default for AppState {
    fn default() -> Self {
        session::state_init::default_app_state()
    }
}

/// The application's viewers are the Results workspace's.
impl RunEventSink for AppState {
    fn apply_run_event(&mut self, event: RunEvent) {
        self.results_parts().apply_run_event(event);
    }
}

impl AppState {
    /// The model's copy of whether a project is open agrees with the project
    /// lifecycle, in debug builds. The frame checks this before it does
    /// anything else, and tests check it after each lifecycle transition.
    pub(crate) fn assert_project_open_fact(&self) {
        debug_assert_eq!(
            self.model.project_open.is_open(),
            self.platform.project_lifecycle.is_open(),
            "the model's project-open fact disagrees with the project lifecycle"
        );
    }

    /// The parts the results workspace's predicates read.
    pub(crate) fn results_reads(&self) -> ResultsReads<'_> {
        self.results.reads(&self.model, &self.workbench)
    }

    /// The parts the results workspace's commands write.
    pub(crate) fn results_parts(&mut self) -> ResultsParts<'_> {
        self.results.parts(
            &mut self.model,
            &mut self.workbench,
            &self.platform,
            &mut self.runs.preflight,
            crate::workbench::commands::vocabulary::command_registry(),
        )
    }

    /// Whether any retained application workflow owns exclusive keyboard and
    /// pointer intent for this frame: anything modal the shell lists is open.
    pub(crate) fn application_modal_open(&self) -> bool {
        rspice_app_workbench::workbench::framework::dialogs::application_modal_open(self)
    }

    /// [`run_preflight::simulation_run_block_reason`] for the session's model.
    pub fn simulation_run_block_reason(&self) -> Option<String> {
        run_preflight::simulation_run_block_reason(&self.model, self.slot_facts())
    }

    /// [`run_preflight::simulation_run_preflight_block_reason`] for the
    /// session's model.
    pub fn simulation_run_preflight_block_reason(&self) -> Option<String> {
        run_preflight::simulation_run_preflight_block_reason(&self.model, self.slot_facts())
    }

    /// [`run_preflight::current_blocking_drc_result`] for the session's model.
    pub fn current_blocking_drc_result(&self) -> Option<&rspice_design::drc::DrcResult> {
        run_preflight::current_blocking_drc_result(&self.model, self.slot_facts())
    }

    /// Whether the Design page has no document to show, in a project that
    /// holds a deck: see
    /// [`Model::is_netlist_first_without_schematic`](rspice_app_state::workbench::app_state::model::Model::is_netlist_first_without_schematic).
    pub(crate) fn is_netlist_first_without_schematic(&self) -> bool {
        self.model.is_netlist_first_without_schematic()
    }

    /// Whether Run runs the project's deck as written, not a plan: see
    /// [`Model::runs_its_deck`](rspice_app_state::workbench::app_state::model::Model::runs_its_deck).
    pub(crate) fn runs_its_deck(&self) -> bool {
        self.model.runs_its_deck()
    }

    /// Whether the deck stands in for `workspace`'s own page: Design while
    /// no schematic is drawn, Simulate while Run runs the deck.
    pub(crate) fn deck_stands_in(
        &self,
        workspace: rspice_app_state::workbench::workspace::Workspace,
    ) -> bool {
        use rspice_app_state::workbench::workspace::Workspace;

        match workspace {
            Workspace::Design => self.is_netlist_first_without_schematic(),
            Workspace::Simulate => self.runs_its_deck(),
            _ => false,
        }
    }

    /// [`request_run_set`](rspice_app_runs::workbench::slots::runs::request_run_set)
    /// for the session's model.
    pub fn request_run_set_simulation(&mut self) {
        rspice_app_runs::workbench::slots::runs::request_run_set(&mut self.model);
    }

    /// Answer the gesture just made, on the status bar.
    ///
    /// For transient feedback: "Renamed R1 to R2.", "Nothing moved." It is
    /// shown until the next prompt replaces it or it expires, and it is never
    /// logged, because it is about the gesture, not an event in the session.
    pub fn prompt(&mut self, text: impl Into<String>) {
        self.workbench.prompt(text);
    }

    /// Say that what the gesture asked for was refused, and why: "The
    /// schematic is read-only.", "Select a retained result first." It is
    /// raised as a warning notice, not put on the status bar.
    pub fn prompt_warning(&mut self, text: impl Into<String>) {
        self.workbench.prompt_warning(text);
    }

    /// Take the step the F6 keys asked for, once every pane has drawn. The
    /// document's own editor or canvas is where a step into the document
    /// lands; in Results each strip's and pane's plot is a stop of its own.
    pub(crate) fn take_pane_focus_step(&mut self, ctx: &egui::Context) {
        let document_control = self
            .workbench
            .active_source_editor
            .map(|editor| editor.id)
            .or_else(|| {
                rspice_app_workbench::workbench::app_state::session::shortcuts::engineering_canvas(
                    ctx,
                    self.workbench.workspace,
                    self.model.workspace.content.active_view_type(),
                )
            });
        let document_stops = match document_control {
            Some(control) => vec![control],
            None if self.workbench.workspace
                == rspice_app_state::workbench::workspace::Workspace::Results =>
            {
                rspice_results_ui::waves::stack::plot_stops(ctx)
            }
            None => Vec::new(),
        };
        self.workbench.pane_focus.apply(ctx, &document_stops);
    }

    /// Close a route-owned transient surface without stranding its canonical
    /// URL. Ordinary opens return to their exact source; a direct deep link
    /// replaces itself with the currently projected primary workspace.
    pub(crate) fn close_route_owned_transient(
        &mut self,
        surface: rspice_app_workbench::workbench::routing::surface_catalog::SurfaceId,
    ) {
        self.workbench.close_route_owned_transient(surface);
    }

    /// [`prompt_text`] for the session.
    #[cfg(test)]
    pub(crate) fn prompt_text(&self) -> Option<&str> {
        prompt_text(&self.workbench)
    }

    /// The notices raised so far, by title and message: those a frame
    /// already drew as toasts, then those still queued, which are taken.
    #[cfg(test)]
    pub(crate) fn raised_notices(&mut self) -> Vec<(String, String)> {
        let mut raised = self
            .workbench
            .toasts
            .queued()
            .iter()
            .map(|toast| (toast.title().to_owned(), toast.message().to_owned()))
            .collect::<Vec<_>>();
        raised.extend(
            self.model
                .notices
                .take()
                .into_iter()
                .map(|notice| (notice.title, notice.detail)),
        );
        raised
    }

    /// Whether a viewer is currently available for activation.
    #[cfg(test)]
    pub fn viewer_is_available(&self, viewer: rspice_app_state::state::ActiveViewer) -> bool {
        self.results_reads().viewer_capability(viewer).available
    }

    /// Record an event in the Console and return its log id.
    ///
    /// Error: something the user asked for, or a background job, failed.
    /// Warning: it completed, but the reader must know something. Info: a
    /// record of what happened. A refusal is never recorded; it is a
    /// [`Self::prompt`].
    pub fn record(
        &mut self,
        severity: rspice_app_state::diagnostics::LogSeverity,
        source: rspice_app_state::diagnostics::LogSource,
        text: impl Into<String>,
    ) -> u64 {
        self.model.record(severity, source, text)
    }

    /// What the preferences file reads and writes, borrowed from this state.
    pub fn preferences_file_parts(&mut self) -> PreferencesFileParts<'_> {
        PreferencesFileParts {
            file: &mut self.settings.preferences_file,
            browser_spoken_feedback: &mut self.settings.browser_spoken_feedback,
            model: &mut self.model,
            workbench: &mut self.workbench,
            platform: &mut self.platform,
        }
    }

    /// What the shortcut library's persistence reads and writes, borrowed
    /// from this state.
    pub(crate) fn shortcut_library_parts(&mut self) -> ShortcutLibraryParts<'_> {
        ShortcutLibraryParts {
            persistence: &mut self.settings.shortcut_library_persistence,
            model: &mut self.model,
            outbox: &mut self.workbench.outbox,
        }
    }

    /// Reset the shortcut resolver if the library in use changed, as the
    /// settings feature asked. The shell takes this straight after each of
    /// its calls that can put a library in use.
    pub fn take_shortcut_resolver_reset(&mut self) {
        rspice_app_workbench::workbench::framework::requests::drain(
            self,
            |state| &mut state.workbench.outbox,
            |state, rspice_app_workbench::workbench::framework::requests::ResetShortcutResolver| {
                state.shortcut_resolver.reset();
            },
        );
    }

    /// Report a failure of something the user asked for: a save, an open, an
    /// export. The Console keeps the line; the toast says it now and offers
    /// that line, so the mirrored copy of it is the same notice, not another.
    pub(crate) fn report_failure(&mut self, title: impl Into<String>, detail: impl Into<String>) {
        self.model.report_failure(title, detail);
    }

    /// [`Self::report_failure`], with the technical cause in the Console
    /// line only.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn report_failure_with_cause(
        &mut self,
        title: impl Into<String>,
        detail: impl Into<String>,
        cause: Option<&str>,
    ) {
        self.model.report_failure_with_cause(title, detail, cause);
    }

    /// [`WorkbenchSession::show_problem_findings`] for the session.
    ///
    /// [`WorkbenchSession::show_problem_findings`]: rspice_app_workbench::workbench::state::workbench_session::WorkbenchSession::show_problem_findings
    // A workbench write the checks ask for; it becomes a request.
    pub(crate) fn show_problem_findings(&mut self) {
        self.workbench.show_problem_findings();
    }

    /// Raise every reported notice as a toast, in the order reported, then
    /// what the last gesture was refused for. What an edit did beside what it
    /// was asked for goes on the status bar.
    ///
    /// The one way a notice reaches the toasts. The shell calls it at the start
    /// of the frame and before anything that shows the toasts or reads what
    /// they hold, so a notice is seen in the frame it would have been seen had
    /// it been toasted when reported; a test that asserts a toast after a
    /// report calls it the same way.
    pub(crate) fn drain_notices(&mut self, ctx: &egui::Context) {
        use rspice_app_state::state::notices::NoticeOffer;
        use rspice_app_workbench::ui::widgets::{NotificationAction, ToastKind};

        if let Some(remark) = self.model.notices.take_remark() {
            self.workbench.prompt(remark);
            ctx.request_repaint();
        }
        for answered in self.model.notices.take_answered() {
            self.workbench.toasts.withdraw(egui::Id::new(answered));
            ctx.request_repaint();
        }
        let notices = self.model.notices.take();
        if !notices.is_empty() {
            ctx.request_repaint();
        }
        for notice in notices {
            let kind = match notice.kind {
                NoticeKind::Error => ToastKind::Error,
                NoticeKind::Warning => ToastKind::Warn,
            };
            let action = match notice.offer {
                NoticeOffer::ShowInConsole => NotificationAction::ShowInConsole {
                    log_id: notice.log_id,
                },
                NoticeOffer::LocateModelFile => NotificationAction::LocateModelFile,
                NoticeOffer::Save => NotificationAction::Save,
                NoticeOffer::ShowInProblems => NotificationAction::ShowInProblems,
            };
            let toasts = &mut self.workbench.toasts;
            match notice.subject {
                Some(subject) => toasts.notify_about(
                    ctx,
                    kind,
                    notice.title,
                    notice.detail,
                    action,
                    egui::Id::new(subject),
                ),
                None => {
                    toasts.notify_with_action(ctx, kind, notice.title, notice.detail, action);
                }
            }
        }
        self.workbench.raise_refusals(ctx);
    }

    pub fn clear_primary_log(&mut self) {
        self.model.log_buffer.clear();
    }

    /// [`remember_recent_file`] for this session's platform state.
    pub(crate) fn remember_recent_file(&mut self, kind: RecentKind, path: &std::path::Path) {
        remember_recent_file(&self.model, &mut self.platform, kind, path);
    }

    /// Whether a schematic edit is under way: an undo step still open, as
    /// while a drag is held, or a copy floating under the pointer. History
    /// waits for either to land or be cancelled.
    pub(crate) fn schematic_edit_in_progress(&self) -> bool {
        self.design.schematic_edit_in_progress(&self.model)
    }
}

/// What `workbench` last answered a gesture with: its status bar's prompt,
/// else the refusal it raised as a notice.
#[cfg(test)]
pub(crate) fn prompt_text(
    workbench: &rspice_app_workbench::workbench::state::workbench_session::WorkbenchSession,
) -> Option<&str> {
    let refused = || {
        let raised = workbench.toasts.queued().iter().rev();
        raised
            .filter(|toast| toast.message().is_empty())
            .map(|toast| toast.title())
            .next()
    };
    workbench
        .prompt
        .as_ref()
        .map(|prompt| prompt.text.as_str())
        .or_else(refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_project_refresh_keeps_its_pin() {
        let mut state = AppState::default();
        let path = std::path::Path::new("C:/Engineering/afe.rspiceproj");
        state.remember_recent_file(RecentKind::Project, path);
        state.platform.recent_files[0].pinned = true;
        let first_timestamp = state.platform.recent_files[0].opened_at_unix_ms;

        state.remember_recent_file(RecentKind::Project, path);

        let recent = &state.platform.recent_files[0];
        assert!(recent.pinned);
        assert!(recent.opened_at_unix_ms >= first_timestamp);
    }

    /// A pinned project stays on the list however many others are opened
    /// after it, and does not take one of their places.
    #[test]
    fn a_pinned_project_is_never_trimmed_off_the_recent_list() {
        let mut state = AppState::default();
        state.platform.recent_files.clear();
        let listed = state.model.preferences.recent_files_listed();
        let pinned = std::path::Path::new("C:/Engineering/pinned.rspiceproj");
        state.remember_recent_file(RecentKind::Project, pinned);
        state.platform.recent_files[0].pinned = true;
        for index in 0..listed {
            state.remember_recent_file(
                RecentKind::Project,
                &std::path::PathBuf::from(format!("C:/Engineering/{index}.rspiceproj")),
            );
        }

        let projects = &state.platform.recent_files;
        assert!(projects.iter().any(|recent| recent.path == pinned));
        assert_eq!(projects.len(), listed + 1);
    }

    /// The list keeps as many projects as Recent projects listed asks,
    /// newest first, and lowering the count shortens it at once.
    #[test]
    fn the_recent_list_keeps_as_many_projects_as_preferences_ask() {
        let mut state = AppState::default();
        let path =
            |index: usize| std::path::PathBuf::from(format!("C:/Engineering/{index}.rspiceproj"));
        for index in 0..10 {
            state.remember_recent_file(RecentKind::Project, &path(index));
        }
        assert_eq!(
            state.platform.recent_files.len(),
            8,
            "the shipped count is 8"
        );

        state
            .model
            .preferences
            .set_scalar(
                rspice_app_state::workbench::preferences::ScalarPreference::RecentFilesListed,
                12,
            )
            .expect("12 is an offered count");
        for index in 10..20 {
            state.remember_recent_file(RecentKind::Project, &path(index));
        }
        assert_eq!(state.platform.recent_files.len(), 12);

        state
            .model
            .preferences
            .set_scalar(
                rspice_app_state::workbench::preferences::ScalarPreference::RecentFilesListed,
                5,
            )
            .expect("5 is an offered count");
        trim_recent_files(&state.model, &mut state.platform);
        let kept = state
            .platform
            .recent_files
            .iter()
            .map(|recent| recent.path.clone())
            .collect::<Vec<_>>();
        assert_eq!(kept, (15..20).rev().map(path).collect::<Vec<_>>());
    }
}
