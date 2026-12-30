//! The live session in the window: which project it shares, and what of it
//! goes to the others or comes from the host.
//!
//! The connection and the session's engine run beside the window, in
//! [`crate::services::live_sessions`]. Here, once a frame, the open project
//! meets the engine: the host's changes go in, a guest's project follows, and
//! what only the application can do is asked of it as a [`Step`].

mod changed;
pub(crate) mod documents;
mod guest;
mod host;
mod sheets;
#[cfg(any(test, feature = "test-support"))]
pub mod together;

use std::collections::{HashSet, VecDeque};
use std::sync::mpsc;

use rspice_app_services::workbench::platform::spawn_or_inline;
use rspice_cloud_live::{Point, RunState, Seat, Uuid};
use rspice_design::schematic::clipboard::ClipboardData;

pub use changed::put_changed;
use guest::GuestsProject;
pub(crate) use guest::hosts_results;
use host::HostsProject;

use crate::io::ProjectSnapshot;
use crate::product::ProjectId;
use crate::services::cloud_account::CloudAccountService;
#[cfg(any(test, feature = "test-support"))]
use crate::services::live_sessions::State;
use crate::services::live_sessions::{Ask, Choices, LiveSession, Side};
use crate::state::write_policy::{LiveEditing, OpenedReadOnly};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::PlatformState;
use crate::workbench::app_state::run_preflight::PreflightDialogState;
use crate::workbench::framework::feature::{DesignPort, HostsResult};
use crate::workbench::framework::requests::{GetHostsResult, LiveSheetAction, OpenHostsProject};
use crate::workbench::lifecycle::project_lifecycle::{
    LifecycleSource, LifecycleView, SignalSetSource,
};
use crate::workbench::state::{WorkbenchSession, Workspace};

/// What the cloud feature runs, held by the application beside its state: the
/// account, the live session, and the pages on their way.
pub struct CloudHandles {
    pub account: CloudAccountService,
    pub live: Live,
    pub publishing: crate::workbench::publish::Publishing,
}

/// What a live session reads and writes of the application for one frame.
pub struct OpenProject<'a> {
    pub model: &'a mut Model,
    pub workbench: &'a mut WorkbenchSession,
    pub platform: &'a PlatformState,
    pub presentation: &'a dyn SignalSetSource,
    pub design: &'a dyn DesignPort,
    pub preflight: &'a PreflightDialogState,
}

impl LifecycleSource for OpenProject<'_> {
    fn lifecycle_view(&self) -> LifecycleView<'_> {
        LifecycleView {
            model: &*self.model,
            platform: self.platform,
            workspace: self.workbench.workspace,
            presentation: self.presentation,
        }
    }
}

impl OpenProject<'_> {
    fn shows_design(&self) -> bool {
        self.workbench.workspace == Workspace::Design
    }

    /// Where the pointer is on the sheet that `document` holds.
    fn pointer(&self, document: String) -> Option<Point> {
        #[allow(clippy::cast_possible_truncation, reason = "a pixel more or less")]
        self.design.canvas_hover().map(|(x, y)| Point {
            document,
            x: x as f32,
            y: y as f32,
        })
    }
}

/// What the application does for the live session, in order.
pub enum Step {
    /// Open the host's project. None is open.
    Open {
        project: Box<ProjectSnapshot>,
        access: OpenedReadOnly,
    },
    /// Put the host's project, as it is now, in the place of its earlier
    /// state. The sheets `keep` stay as they are here: the guest edits them,
    /// or they are as the host has them.
    Change {
        project: Box<ProjectSnapshot>,
        access: OpenedReadOnly,
        keep: HashSet<String>,
    },
    ToClipboard(Box<ClipboardData>),
    /// The session is over, and the guest keeps the project as their own.
    Keep,
    /// The session is over, and the host's project goes with it.
    Close,
}

/// The project on this side of the session.
enum Project {
    Hosts(HostsProject),
    Guests(GuestsProject),
}

/// The live session of this window, while there is one.
#[derive(Default)]
pub struct Live {
    session: Option<(LiveSession, Project)>,
    /// This window ended the session it hosts. Nothing more goes out.
    ending: bool,
    /// How the last session ended.
    ended: Option<String>,
    steps: VecDeque<Step>,
}

/// What the window shows of the session's connection and people.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Seen {
    pub seat: Seat,
    pub host: bool,
    pub shows: Option<String>,
}

impl Live {
    pub fn session(&self) -> Option<&LiveSession> {
        self.session.as_ref().map(|(session, _)| session)
    }

    /// The project whose session this window hosts.
    pub fn hosted(&self) -> Option<ProjectId> {
        match &self.session {
            Some((_, Project::Hosts(project))) => Some(project.id()),
            _ => None,
        }
    }

    pub(crate) fn guests(&self) -> Option<&GuestsProject> {
        match &self.session {
            Some((_, Project::Guests(project))) => Some(project),
            _ => None,
        }
    }

    pub(crate) fn ended(&self) -> Option<&str> {
        self.ended.as_deref()
    }

    pub(crate) fn forget_ended(&mut self) {
        self.ended = None;
    }

    pub(crate) fn start(
        &mut self,
        account: &CloudAccountService,
        choices: Choices,
        project: ProjectId,
    ) {
        if let Some(connector) = account.live_connector() {
            self.hold(
                LiveSession::start(connector, choices),
                Project::Hosts(HostsProject::new(project)),
            );
        }
    }

    pub(crate) fn join(&mut self, account: &CloudAccountService, code: String) {
        if let Some(connector) = account.live_connector() {
            self.hold(
                LiveSession::join(connector, code),
                Project::Guests(GuestsProject::new()),
            );
        }
    }

    fn hold(&mut self, session: LiveSession, project: Project) {
        self.ended = None;
        self.ending = false;
        self.session = Some((session, project));
    }

    /// A session in `state`, to draw a window in a state that takes a server
    /// to reach.
    #[cfg(any(test, feature = "test-support"))]
    pub fn stand(&mut self, state: State, project: ProjectId) {
        let side = if state.hosting {
            Project::Hosts(HostsProject::new(project))
        } else {
            Project::Guests(GuestsProject::new())
        };
        self.hold(LiveSession::standing(state), side);
    }

    /// End the session when this window hosts it, and leave it otherwise.
    pub fn finish(&mut self) {
        if let Some((session, project)) = &self.session {
            session.finish();
            self.ending = matches!(project, Project::Hosts(_));
        }
    }

    /// [`Self::finish`] before the program goes, waiting a moment for the
    /// server to hear of it.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn finish_now(&mut self) {
        if let Some((mut session, _)) = self.session.take() {
            session.finish_now();
        }
    }

    pub(crate) fn ask(&self, ask: Ask) {
        if let Some((session, _)) = &self.session {
            session.ask(ask);
        }
    }

    pub(crate) fn ask_to_run(&mut self) {
        if let Some((session, Project::Guests(project))) = &mut self.session {
            project.ask_to_run(session);
        }
    }

    /// Answer a guest who asked for a run. After a yes, the caller starts it.
    pub(crate) fn answer_run(&mut self, seat: Seat, yes: bool, model: &Model) {
        if let Some((session, Project::Hosts(project))) = &mut self.session {
            session.with(|state, _| {
                if let Some(Side::Host(host)) = &mut state.side {
                    host.answer_run(seat, yes);
                }
            });
            if yes {
                project.run_begins(model);
            }
        }
    }

    /// Get a result of the host that is too large to come by itself.
    pub(crate) fn get(&self, document: &str) {
        if let Some((session, _)) = &self.session {
            session.with(|state, _| {
                if let Some(Side::Guest(guest)) = &mut state.side {
                    guest.get(document);
                }
            });
        }
    }

    /// The results of the host that are not in the open project yet.
    pub(crate) fn hosts_results(&self) -> Vec<HostsResult> {
        match &self.session {
            Some((session, Project::Guests(project))) if project.is_open() => {
                hosts_results(&session.state())
            }
            _ => Vec::new(),
        }
    }

    /// Meet the open project for this frame. What the application is to do
    /// about it is in [`Self::next_step`].
    pub fn pump(&mut self, open: &mut OpenProject<'_>) {
        let action = open.workbench.outbox.take::<LiveSheetAction>();
        let opens = open.workbench.outbox.take::<OpenHostsProject>().is_some();
        if let Some(GetHostsResult(document)) = open.workbench.outbox.take() {
            self.get(&document);
        }
        let Some((session, project)) = &mut self.session else {
            return;
        };
        if let Some(why) = session.over() {
            self.end(open, &why);
            return;
        }
        if session.state().side.is_none() {
            return;
        }
        match project {
            Project::Hosts(_) if self.ending => {
                open.model.set_live_editing(LiveEditing::default());
            }
            Project::Hosts(project) => {
                if let Some(LiveSheetAction::TakeOver(view)) = action {
                    project.take_over(session, &view);
                }
                if project.pump(session, open).is_err() {
                    open.model.set_live_editing(LiveEditing::default());
                    session.finish();
                    self.ending = true;
                }
            }
            Project::Guests(project) => {
                match action {
                    Some(LiveSheetAction::Edit(view)) => project.edit(session, &view),
                    Some(LiveSheetAction::Done(view)) => project.done(&view),
                    _ => {}
                }
                if opens {
                    project.show();
                }
                project.pump(session, open, &mut self.steps);
            }
        }
    }

    pub fn next_step(&mut self) -> Option<Step> {
        self.steps.pop_front()
    }

    /// The application cannot do `step` yet. It comes again.
    pub fn put_back(&mut self, step: Step) {
        self.steps.push_front(step);
    }

    /// The application opened or changed the host's project, now `open`, or
    /// could not.
    pub fn settled(&mut self, open: Option<ProjectId>) {
        if let Some((_, Project::Guests(project))) = &mut self.session {
            project.settled(open);
        }
    }

    fn end(&mut self, open: &mut OpenProject<'_>, why: &str) {
        let Some((session, project)) = self.session.take() else {
            return;
        };
        self.ended = Some(why.to_owned());
        let Project::Guests(project) = project else {
            open.model.set_live_editing(LiveEditing::default());
            open.workbench.prompt(why);
            return;
        };
        if !project.is_open() {
            open.workbench.prompt(why);
            return;
        }
        let what = if session.guests_keep_copy() {
            self.steps.push_back(Step::Keep);
            "The project stays open as a copy of your own. Save it to keep it.".to_owned()
        } else {
            let host = session.host();
            let leftover = project.leftover(&session, open);
            let lost = leftover.is_some();
            self.steps.extend(leftover.map(Step::ToClipboard));
            self.steps.push_back(Step::Close);
            let closed =
                format!("{host} does not let guests keep a copy, so the project is closed.");
            if lost {
                format!(
                    "{closed} What you drew last did not reach {host}. It is on the clipboard as \
                     a circuit."
                )
            } else {
                closed
            }
        };
        open.model.set_live_editing(LiveEditing::default());
        open.model
            .report_warning("The live session is over", format!("{why} {what}"));
    }

    /// Who is connected, this window excepted, and which sheet they look at.
    pub(crate) fn seen(&self) -> Vec<Seen> {
        let Some((session, _)) = &self.session else {
            return Vec::new();
        };
        let state = session.state();
        let people: Vec<_> = match &state.side {
            Some(Side::Host(host)) => host.people().collect(),
            Some(Side::Guest(guest)) => guest.people().collect(),
            None => Vec::new(),
        };
        people
            .into_iter()
            .map(|person| Seen {
                seat: person.seat,
                host: person.role == rspice_cloud_live::LiveRole::Hosts,
                shows: person.looks_at.as_deref().and_then(sheet_title),
            })
            .collect()
    }

    /// The pointers of the others on the sheet under the key `view`.
    pub(crate) fn pointers(&self, view: &str) -> Vec<(Uuid, String, f32, f32)> {
        let Some((session, _)) = &self.session else {
            return Vec::new();
        };
        let document = documents::sheet_name(view);
        let state = session.state();
        let name = |account| {
            let facts = state.facts.as_ref()?;
            facts.name(account).map(str::to_owned)
        };
        let people: Vec<_> = match &state.side {
            Some(Side::Host(host)) => host.people().collect(),
            Some(Side::Guest(guest)) => guest.people().collect(),
            None => Vec::new(),
        };
        people
            .into_iter()
            .filter_map(|person| {
                let at = person.cursor.as_ref()?;
                (at.document == document && at.x.is_finite() && at.y.is_finite()).then(|| {
                    let name = name(person.seat.account).unwrap_or_default();
                    (person.seat.app, name, at.x, at.y)
                })
            })
            .collect()
    }
}

/// The cell whose drawing `document` holds.
fn sheet_title(document: &str) -> Option<String> {
    documents::sheet_of(document).map(documents::sheet_title)
}

/// Something that takes a while, done beside the window.
struct Work<T>(mpsc::Receiver<T>);

impl<T: Send + 'static> Work<T> {
    /// Start `work`, and draw the window again once it is done.
    fn start(repaint: Option<egui::Context>, work: impl FnOnce() -> T + Send + 'static) -> Self {
        let (done, received) = mpsc::channel();
        spawn_or_inline(move || {
            let _ = done.send(work());
            if let Some(repaint) = repaint {
                repaint.request_repaint();
            }
        });
        Self(received)
    }

    /// `None` while it is not finished, `Some(None)` when it broke off.
    fn finished(&self) -> Option<Option<T>> {
        match self.0.try_recv() {
            Ok(value) => Some(Some(value)),
            Err(mpsc::TryRecvError::Disconnected) => Some(None),
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }
}

/// How the run on `host`'s computer stands, as the guest reads it.
pub(crate) fn describe_run(run: &RunState, host: &str) -> String {
    match run {
        RunState::Checking => {
            format!("{host}\u{2019}s computer checks the project before the run.")
        }
        RunState::Held => {
            format!("The run waits for {host}, because it needs much memory or disk space.")
        }
        RunState::NotStarted { .. } => "The run did not start.".to_owned(),
        RunState::Running { fraction, doing } if doing.is_empty() => {
            format!("The simulation runs: {:.0} %.", fraction * 100.0)
        }
        RunState::Running { fraction, doing } => {
            format!("The simulation runs: {doing} ({:.0} %).", fraction * 100.0)
        }
        RunState::Finished => "The last run finished.".to_owned(),
        RunState::Stopped => "The last run was stopped.".to_owned(),
        RunState::Failed { .. } => "The last run failed.".to_owned(),
    }
}
