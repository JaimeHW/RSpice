//! The live session in the window: which project it shares, and what of it
//! goes to the others or comes from the host.
//!
//! The connection and the session's engine run beside the window, in
//! [`crate::services::live_sessions`]. Here, once a frame, the open project
//! meets the engine: the host's changes go in, a guest's project follows, and
//! what only the application can do is asked of it as a [`Step`].

mod changed;
pub(crate) mod documents;
mod follow;
mod guest;
mod guests_sheet;
mod holding;
mod host;
mod people;
mod sheets;
#[cfg(any(test, feature = "test-support"))]
pub mod together;
mod whereabouts;

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc;

use rspice_app_services::workbench::platform::spawn_or_inline;
use rspice_cloud_live::{Person, RunState, Seat, Uuid};
pub use rspice_cloud_live::{Point, View};
use rspice_design::schematic::change::Pages;
use rspice_design::schematic::clipboard::ClipboardData;

pub use changed::put_changed;
use follow::Following;
pub use follow::{Followed, OnScreen, Stand};
use guest::GuestsProject;
pub(crate) use guest::hosts_results;
use holding::{Held, Holding};
use host::HostsProject;
pub(crate) use people::Member;
use people::People;
pub use whereabouts::selection_of;
use whereabouts::{page_name, says};

use crate::io::ProjectSnapshot;
use crate::product::ProjectId;
use crate::services::cloud_account::CloudAccountService;
#[cfg(any(test, feature = "test-support"))]
use crate::services::live_sessions::State;
use crate::services::live_sessions::{Ask, Choices, LiveSession, Side};
use crate::services::server::beside;
use crate::state::SheetId;
use crate::state::write_policy::{LiveEditing, OpenedReadOnly};
use crate::ui::people::PersonColor;
use crate::workbench::app_state::Model;
use crate::workbench::app_state::PlatformState;
use crate::workbench::app_state::run_preflight::PreflightDialogState;
use crate::workbench::framework::feature::{DesignPort, HostsResult, LivePerson};
use crate::workbench::framework::requests::{GetHostsResult, OpenHostsProject};
use crate::workbench::lifecycle::project_lifecycle::{
    KeptInResultsSource, LifecycleSource, LifecycleView,
};
use crate::workbench::state::{WorkbenchSession, Workspace};

/// What the cloud feature runs, held by the application beside its state: the
/// account, the live session, the pages on their way, and the projects in the
/// cloud.
pub struct CloudHandles {
    pub account: CloudAccountService,
    pub live: Live,
    pub publishing: crate::workbench::publish::Publishing,
    pub saves: crate::workbench::saves::Saves,
}

/// What a live session reads and writes of the application for one frame.
pub struct OpenProject<'a> {
    pub model: &'a mut Model,
    pub workbench: &'a mut WorkbenchSession,
    pub platform: &'a PlatformState,
    pub presentation: &'a dyn KeptInResultsSource,
    pub design: &'a dyn DesignPort,
    pub preflight: &'a PreflightDialogState,
    /// What the window shows, for the others to see and to follow.
    pub on_screen: Option<OnScreen>,
    /// The objects that this person is changing at the moment.
    pub holds: Vec<u64>,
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
}

/// What the application does for the live session, in order.
pub enum Step {
    /// Open the host's project. None is open.
    Open {
        project: Box<ProjectSnapshot>,
        access: OpenedReadOnly,
    },
    /// Put the host's project, as it is now, in the place of its earlier
    /// state. The sheets `keep` stay as they are here, with their objects on
    /// these pages: they follow the host change by change.
    Change {
        project: Box<ProjectSnapshot>,
        access: OpenedReadOnly,
        keep: HashMap<String, Pages>,
    },
    ToClipboard(Box<ClipboardData>),
    /// The session is over, and the guest keeps the project as their own.
    Keep,
    /// The session is over, and the host's project goes with it.
    Close,
}

/// The project on this side of the session, of which a window has one.
#[allow(clippy::large_enum_variant)]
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
    people: People,
    holding: Holding,
    following: Option<Following>,
    /// What the window shows, for the next [`Self::pump`].
    pub on_screen: Option<OnScreen>,
    /// How often the person here has pressed.
    presses: u32,
    steps: VecDeque<Step>,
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

    /// How the run stands, or how the last one of this session ended.
    pub(crate) fn run(&self) -> Option<&RunState> {
        match &self.session.as_ref()?.1 {
            Project::Hosts(project) => project.run.as_ref(),
            Project::Guests(project) => project.run.as_ref(),
        }
    }

    pub(crate) fn ended(&self) -> Option<&str> {
        self.ended.as_deref()
    }

    pub(crate) fn forget_ended(&mut self) {
        self.ended = None;
    }

    pub(crate) fn start(&mut self, account: &CloudAccountService, choices: Choices, model: &Model) {
        if let Some(connector) = account.live_connector() {
            self.hold(
                LiveSession::start(connector, choices, model.highest_object_id()),
                Project::Hosts(HostsProject::new(model.workspace.content.project.id())),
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
        self.people = People::default();
        self.holding = Holding::default();
        self.following = None;
        self.on_screen = None;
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
        let is_open = project.is_open();
        open.on_screen.take_if(|_| !is_open);
        let held = if is_open {
            (self.holding).meet(open, &session.state(), session.now())
        } else {
            Held::new()
        };
        let mine = open.sheet_on_screen().filter(|_| is_open);
        let mine = says(&open.activity(mine.as_deref()), open.model, is_open);
        (self.people).follow(&session.state(), open.model, is_open, mine);
        if session.state().side.is_none() {
            return;
        }
        // Whoever follows shows what the other one looks at, so two who follow
        // each other stay where they are.
        if let (Some(on_screen), Some(following)) = (&mut open.on_screen, &self.following) {
            if let Some(theirs) = following.shown() {
                on_screen.view = theirs.clone();
            }
            if following.window.is_some() {
                on_screen.window.clone_from(&following.window);
            }
        }
        // An object that was just drawn gets its page with this.
        if let Some(says) = open.model.sync_active_schematic_for_frame() {
            open.workbench.prompt(says);
        }
        match project {
            Project::Hosts(_) if self.ending => alone_again(open.model),
            Project::Hosts(project) => {
                if project.pump(session, open, held).is_err() {
                    alone_again(open.model);
                    session.finish();
                    self.ending = true;
                }
            }
            Project::Guests(project) => {
                if opens {
                    project.show();
                }
                project.pump(session, open, held, &mut self.steps);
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
            if let Some(following) = &mut self.following {
                following.settles();
            }
        }
    }

    fn end(&mut self, open: &mut OpenProject<'_>, why: &str) {
        let Some((session, project)) = self.session.take() else {
            return;
        };
        self.following = None;
        self.ended = Some(why.to_owned());
        let Project::Guests(mut project) = project else {
            alone_again(open.model);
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
            let leftover = project.leftover(open);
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
        alone_again(open.model);
        open.model
            .report_warning("The live session is over", format!("{why} {what}"));
    }

    /// Everybody who has joined or waits to be let in, the host first.
    pub(crate) fn people(&self) -> &[Member] {
        &self.people.members
    }

    /// Show in this window what `account` looks at, from now on.
    pub(crate) fn follow(&mut self, account: Uuid) {
        self.following = Some(Following::new(account));
    }

    pub fn stop_following(&mut self) {
        self.following = None;
    }

    /// Whom this window follows, and whether what they look at is not here
    /// yet.
    pub(crate) fn followed(&self) -> Option<(&Member, bool)> {
        let following = self.following.as_ref()?;
        let member = self
            .people()
            .iter()
            .find(|member| member.account == following.account)?;
        Some((member, following.waits))
    }

    /// Whether this window follows somebody.
    pub const fn follows(&self) -> bool {
        self.following.is_some()
    }

    pub const fn in_session(&self) -> bool {
        self.session.is_some()
    }

    /// The window shows `now` at the end of a frame. The following ends when
    /// it does not stand as it was left.
    pub fn shows(&mut self, mut now: OnScreen) {
        self.following
            .take_if(|following| following.moved(&now.stand));
        self.presses = self.presses.wrapping_add(now.presses);
        now.presses = self.presses;
        self.on_screen = Some(now);
    }

    /// What the window has to show now, because the person whom it follows
    /// looks at it. The following ends when they are gone.
    pub fn next_view(&mut self) -> Option<View> {
        let Some(theirs) = self.their_window(|window| window.view.clone()) else {
            self.following = None;
            return None;
        };
        self.following.as_mut()?.next(&theirs?)
    }

    /// Read the window of the person whom this one follows.
    fn their_window<R>(&self, read: impl FnOnce(&Person) -> R) -> Option<R> {
        let following = self.following.as_ref()?;
        let (session, project) = self.session.as_ref()?;
        let member = (self.people.members.iter())
            .find(|member| member.account == following.account && member.here)?;
        let state = session.state();
        let side = state.side.as_ref().filter(|_| project.is_open())?;
        (people::windows(side).into_iter())
            .find(|window| Some(window.seat) == member.seat)
            .map(read)
    }

    /// How the window of the person who is followed is arranged, and how it
    /// was when this window took that over last.
    pub fn next_window(&mut self) -> Option<(String, Option<String>)> {
        let theirs = self.their_window(|window| window.activity.window.clone())??;
        let following = self.following.as_mut()?;
        let before = following.window.replace(theirs.clone());
        Some((theirs, before))
    }

    /// Where the person who is followed points.
    pub fn their_point(&self) -> Option<Point> {
        self.their_window(|window| window.pointer.clone())?
    }

    /// The colour of the person who is followed, their window, and where they
    /// point in it.
    pub(crate) fn their_pointer(&self) -> Option<(PersonColor, u128, Option<Point>)> {
        let (member, _) = self.followed()?;
        let color = member.color;
        self.their_window(|window| (color, window.seat.app.as_u128(), window.pointer.clone()))
    }

    /// The objects that the person who is followed selected on the drawing
    /// under the key `view`, unless they look at something else.
    pub fn their_selection(&self, view: &str) -> Option<Vec<u64>> {
        let sheet = documents::sheet_name(view);
        self.their_window(|window| {
            let is_there = window.activity.looks_at.as_ref() == Some(&sheet);
            is_there.then(|| window.activity.selected.clone())
        })?
    }

    /// The window stands so once the changes of the others are in. `how` is
    /// how it took what [`Self::next_view`] gave.
    pub fn stands(&mut self, now: Stand, how: Option<Followed>) {
        if how == Some(Followed::Refused) {
            self.following = None;
        }
        if let Some(following) = &mut self.following {
            following.stands(now, how);
        }
    }

    /// The others who look at the drawing under the key `view`, whose page
    /// `page` is in front here.
    pub(crate) fn others_on(&self, view: &str, page: Option<SheetId>) -> Vec<LivePerson> {
        // Before the state is held: this reads it too.
        let followed = self.their_window(|window| window.seat);
        let Some((session, project)) = &self.session else {
            return Vec::new();
        };
        let state = session.state();
        let Some(side) = state.side.as_ref().filter(|_| project.is_open()) else {
            return Vec::new();
        };
        let sheet = documents::sheet_name(view);
        let page = page_name(view, page);
        let windows = people::windows(side);
        (self.people.members.iter())
            .flat_map(|member| {
                let theirs = |window: &&&Person| window.seat.account == member.account;
                (windows.iter().filter(theirs)).map(move |window| (member, *window))
            })
            .filter(|(_, window)| window.activity.looks_at.as_ref() == Some(&sheet))
            .map(|(member, window)| LivePerson {
                window: window.seat.app.as_u128(),
                name: member.name.clone(),
                color: member.color,
                selected: window.activity.selected.clone(),
                holds: window.activity.holds.clone(),
                pointer: (window.pointer.as_ref())
                    .filter(|at| at.document == page && at.x.is_finite() && at.y.is_finite())
                    .map(|at| (at.x, at.y, at.presses)),
                followed: followed == Some(window.seat),
            })
            .collect()
    }

    /// What the session means for drawing at the moment, if that is not as
    /// usual.
    pub(crate) fn drawing_notice(&self) -> Option<&'static str> {
        let (session, project) = self.session.as_ref()?;
        let connected = session.state().side.as_ref()?.connected();
        let me = self.people().iter().find(|member| member.me)?;
        if !project.is_open() {
            None
        } else if !me.host && !me.may_edit {
            Some("View only")
        } else if !connected {
            Some("Not connected. What you draw is sent when you are back.")
        } else {
            None
        }
    }
}

impl Project {
    /// Whether what is open here is the project of the session.
    const fn is_open(&self) -> bool {
        match self {
            Self::Hosts(_) => true,
            Self::Guests(project) => project.is_open(),
        }
    }
}

/// Nobody else is there any more to edit the project with.
fn alone_again(model: &mut Model) {
    model.set_live_editing(LiveEditing::default());
    model.give_ids_from(None, 0);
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

    /// The same for `work` that has to wait for something on its way.
    fn waiting<F>(repaint: Option<egui::Context>, work: impl FnOnce() -> F + Send + 'static) -> Self
    where
        F: Future<Output = T> + 'static,
    {
        let (done, received) = mpsc::channel();
        beside(move || async move {
            let _ = done.send(work().await);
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
