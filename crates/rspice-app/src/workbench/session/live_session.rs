//! What the shell does for a live session. It opens the host's project, puts
//! each change of it in place, and lets go of it when the session is over. It
//! asks the host before the project that the session shares goes.

use std::collections::HashMap;

use egui::Context;

use rspice_app_cloud::workbench::live_session::{Live, OpenProject, Step, put_changed};
use rspice_app_project::workbench::workflows::project_workflow::ProjectLoadOrigin;
use rspice_app_services::io::ProjectSnapshot;
use rspice_app_services::workbench::lifecycle::project_lifecycle::{
    self, ProjectCloseDestination, ProjectLifecycleError,
};
use rspice_app_state::product::{ProjectId, TransactionId};
use rspice_app_state::state::write_policy::{LiveEditing, OpenedReadOnly};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::ui::theme::{self, FontWeight};
use rspice_app_workbench::ui::tokens::{self, Tokens};
use rspice_app_workbench::ui::widgets::{Dialog, DialogChoice, DialogSize};
use rspice_app_workbench::workbench::app::dialogs::confirmation_state::ConfirmationAction;
use rspice_app_workbench::workbench::framework::requests;
use rspice_design::schematic::change::Pages;

use super::project_transactions::{go_on_leaving, lifecycle_error, request_example};
use crate::workbench::RSpiceApp;
use crate::workbench::app::project_transactions::{LeavesLiveSession, hold_before_leaving};
use crate::workbench::app_state::AppState;
use crate::workbench::menu_bar::request_exit;

impl RSpiceApp {
    /// Meet the live session for this frame, and do what it asks for.
    pub(crate) fn pump_live_session(&mut self) {
        let (state, live) = (&mut self.state, &mut self.cloud.live);
        let on_screen = live.on_screen.take();
        live.pump(&mut OpenProject {
            model: &mut state.model,
            workbench: &mut state.workbench,
            platform: &state.platform,
            presentation: &*state.results.results,
            design: &*state.design,
            preflight: &state.runs.preflight,
            on_screen,
            holds: Vec::new(),
        });
        while let Some(step) = live.next_step() {
            if let Err(NotYet(step)) = take_step(state, live, step) {
                live.put_back(step);
                break;
            }
        }
    }

    /// Close what is open to make room for the project of the live session's
    /// host, with the questions Close project asks.
    pub(crate) fn close_for_hosts_project(&mut self) {
        let state = &mut self.state;
        if state.platform.project_lifecycle.is_open() || state.external_work() {
            state.request_close(ProjectCloseDestination::HostsProject);
        } else {
            state.workbench.outbox.push(requests::OpenHostsProject);
        }
    }
}

/// A step that something under way holds up, such as a run.
struct NotYet(Step);

fn take_step(state: &mut AppState, live: &mut Live, step: Step) -> Result<(), NotYet> {
    let running = state.model.simulation.execution.has_active_execution();
    match step {
        Step::Open { project, access } => {
            match project_lifecycle::begin_project_replacement(state) {
                Ok(transaction) => {
                    live.settled(open_hosts_project(state, *project, access, transaction));
                }
                Err(
                    ProjectLifecycleError::ActiveRun | ProjectLifecycleError::TransactionInProgress,
                ) => return Err(NotYet(Step::Open { project, access })),
                Err(error) => {
                    lifecycle_error(state, error, "The host\u{2019}s project did not open");
                    live.settled(None);
                }
            }
        }
        Step::Change {
            project,
            access,
            keep,
        } => {
            let changed = change_hosts_project(state, *project, access, &keep);
            if let Err(why) = &changed {
                log::warn!("A change of the host's project was not taken over: {why}");
            }
            live.settled(changed.ok());
        }
        Step::ToClipboard(circuit) => state.design.schematic_clipboard = *circuit,
        Step::Keep if running => return Err(NotYet(Step::Keep)),
        Step::Keep => {
            let project = &mut state.model.workspace.content.project;
            *project = project.fork_copy();
            project_lifecycle::hold_as_never_saved(state);
        }
        Step::Close if running => {
            let simulation = &mut state.model.simulation;
            simulation.execution.trigger_simulation = false;
            if simulation.can_request_abort_active_run()
                && let Err(error) = simulation.request_abort_active_run()
            {
                log::warn!("The run in the host's project was not stopped: {error}");
            }
            return Err(NotYet(Step::Close));
        }
        Step::Close => {
            state.close_project_discard(ProjectCloseDestination::EmptyWorkbench);
        }
    }
    Ok(())
}

/// Open the project of the host. Returns which one it is once it is open.
fn open_hosts_project(
    state: &mut AppState,
    project: ProjectSnapshot,
    access: OpenedReadOnly,
    transaction: TransactionId,
) -> Option<ProjectId> {
    let host = match &access {
        OpenedReadOnly::LiveSession { host, .. } => host.clone(),
        _ => String::new(),
    };
    let origin = ProjectLoadOrigin::LiveSession(&host);
    if !state.apply_loaded_project_authorized(project, origin, None, transaction) {
        return None;
    }
    state.model.set_opened_read_only(Some(access));
    state.workbench.activate(Workspace::Design);
    Some(state.model.workspace.content.project.id())
}

/// Put `project`, a later state of the host's project that is open, in its
/// place.
fn change_hosts_project(
    state: &mut AppState,
    project: ProjectSnapshot,
    access: OpenedReadOnly,
    keep: &HashMap<String, Pages>,
) -> Result<ProjectId, String> {
    let mut candidate = state.clone();
    put_changed(&mut candidate.model, project, access, keep)?;
    candidate.restore_active_schematic_from_workspace();
    project_lifecycle::refresh_registry(&mut candidate).map_err(|error| error.to_string())?;
    state.commit_candidate(candidate);
    Ok(state.model.workspace.content.project.id())
}

/// What the host is asked before the project that the session shares goes:
/// whether the session ends, or the project stays open.
impl RSpiceApp {
    pub(in crate::workbench) fn render_leave_live_session_dialog(&mut self, ctx: &Context) {
        let Some(leaves) = &self.state.shell.leaves_live_session else {
            return;
        };
        let action = match leaves {
            LeavesLiveSession::To(leaving) => leaving.action,
            LeavesLiveSession::Example(_) => ConfirmationAction::ProjectNew,
        };
        let project = self.state.model.workspace.content.project.display_name();
        let (what, end, stay) = match action {
            ConfirmationAction::Exit => (
                "It ends for everybody when RSpice closes.",
                "End session and exit",
                "Keep RSpice open",
            ),
            ConfirmationAction::CloseProject(_) => (
                "It ends for everybody when you close the project.",
                "End session",
                "Keep the project open",
            ),
            _ => (
                "It ends for everybody when you open another project.",
                "End session",
                "Keep this project open",
            ),
        };
        let sentence = format!("You share {project} in a live session. {what}");
        let choice = Dialog::new("End the live session?", end)
            .description(sentence.as_str())
            .size(DialogSize::Confirmation)
            .secondary(stay)
            .show(ctx, |ui| {
                let t = Tokens::get(ui.ctx());
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(sentence.as_str())
                            .font(theme::sans(tokens::FS_2, FontWeight::Regular))
                            .color(t.color.text),
                    )
                    .wrap(),
                );
            });
        if choice != DialogChoice::None {
            self.answer_leave_live_session(choice == DialogChoice::Primary);
        }
    }

    /// End the session and go on with what was asked for, or keep both the
    /// session and the project.
    pub(crate) fn answer_leave_live_session(&mut self, end: bool) {
        let Some(leaves) = self.state.shell.leaves_live_session.take_if(|_| end) else {
            self.state.shell.leaves_live_session = None;
            self.cloud.publishing.web.take();
            return;
        };
        self.cloud.live.finish();
        let state = &mut self.state;
        state.model.set_live_editing(LiveEditing::default());
        let leaving = match leaves {
            LeavesLiveSession::Example(example) => return request_example(state, example),
            LeavesLiveSession::To(leaving) => leaving,
        };
        match leaving.action {
            ConfirmationAction::Exit => request_exit(state),
            ConfirmationAction::CloseProject(destination) => {
                state.request_close(destination);
            }
            _ if hold_before_leaving(state, leaving.action, leaving.recent.clone()) => {}
            _ => {
                if let Some((action, path, kind)) = go_on_leaving(state, leaving) {
                    self.execute_pending_action(action, path, kind, None);
                }
            }
        }
    }
}
