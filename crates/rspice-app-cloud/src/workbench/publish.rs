//! Publishing: from the menu to the link.
//!
//! What a project's page is made from is read once, when the window opens.
//! Making the page and sending it run beside everything else, so the window
//! can be closed meanwhile; what the project has to keep of it is written
//! when it is known, or when the project is open again.

mod form;
mod list;
pub(crate) mod open_from_web;
pub(crate) mod pages;
mod preview;
#[cfg(target_arch = "wasm32")]
mod sign_in;
mod window;
pub(crate) mod words;

#[cfg(target_arch = "wasm32")]
pub use open_from_web::take_link_from_address;
pub(crate) use window::show;

use std::collections::BTreeMap;
use std::sync::Arc;

use egui::Context;
use rspice_app_publish::{BuildError, Built, Capture, Contents, Progress, Reads};
use rspice_project::publication::{
    PageChoices, PendingVersion, ProjectPublication, PublishedVersion,
};
use rspice_publication::pack::Packed;

use crate::services::cloud_account::{
    CLOUD_PUBLISHING_FEATURE, CloudAccountService, CloudSessionPhase, CloudSessionSnapshot,
};
use crate::services::preview::{Draft, Preview};
use crate::services::publishing::{Answer, Failure, Found, Order, Page, Sending, Sent, Stage};
use crate::state::write_policy::OpenedReadOnly;
use crate::ui::widgets::{NotificationAction, ToastKind};
use crate::workbench::cloud::CloudFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::ProjectFileAction;
use crate::workbench::lifecycle::project_lifecycle::{self, LifecycleView};

use form::Form;

/// Which of the feature's windows are open.
#[derive(Debug, Clone, Default)]
pub struct PublishWindows {
    pub publish: bool,
    pub pages: bool,
    pub open_from_web: bool,
}

/// What publishing keeps between frames.
#[derive(Default)]
pub struct Publishing {
    /// The page of each project that was asked for, by the project's id.
    works: BTreeMap<String, Work>,
    /// The links that notices open.
    links: Vec<String>,
    pages: pages::Pages,
    /// The project of somebody's page, on its way into RSpice.
    pub web: open_from_web::OpenFromWeb,
    repaint: Option<Context>,
    /// Whether the window of before a sign-in was looked for.
    #[cfg(target_arch = "wasm32")]
    came_back: bool,
}

/// One project's page on its way.
struct Work {
    step: Step,
    /// What the page is made from. It is away while the page is made.
    contents: Option<Contents>,
    form: Option<Form>,
    /// What the project keeps of its page, as it was when the project was
    /// open last.
    kept: ProjectPublication,
    /// What the server knows of the project's page.
    page: Known,
    /// What stands in the way since the last attempt.
    trouble: Option<Trouble>,
    /// The page as it was made last, until the form changes.
    built: Option<Ready>,
    sending: Option<Sending>,
    /// The key of the request on its way that the project was told to keep.
    keeping: Option<String>,
    /// What the project has to keep.
    tell: Vec<Fact>,
}

enum Step {
    /// The window is closed. Only what was filled in is kept.
    Closed,
    /// The project is being read. There is nothing to wait for until its
    /// results are there.
    Reading {
        answer: Option<Answer<Result<Contents, BuildError>>>,
        progress: Arc<Progress>,
        since: crate::time_compat::Instant,
    },
    /// Nothing can be published, and why.
    Nothing(String),
    Form,
    /// The page is being made.
    Making {
        answer: Answer<(Contents, String, Result<Built, BuildError>)>,
        progress: Arc<Progress>,
        then: Then,
    },
    /// The page is made, and goes out when the server has said what it knows
    /// of the page before.
    Made,
    /// The author looks at the page.
    Previewing(Preview),
    Sending,
    Published(Sent),
}

/// What a page is made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Then {
    Send,
    Preview,
}

/// A page ready to be sent.
struct Ready {
    /// The address that the page's own files name.
    slug: String,
    packed: Arc<Packed>,
    entries: BTreeMap<String, rspice_project::publication::PublishedEntry>,
    /// What was ticked and is not on it, until the author was told.
    leaves_out: Option<Trouble>,
    /// It is only to look at: something in the form is still missing.
    is_sketch: bool,
}

/// What the server knows of the page that the project says it is.
enum Known {
    /// It was not asked: nobody is signed in.
    NotAsked,
    Asking(Answer<Result<Found, Failure>>),
    /// The answer to the last request was lost, and the server is asked what
    /// became of it.
    AskingOutcome(Answer<Result<Option<Sent>, Failure>>),
    /// The project was never published.
    New,
    Open(Page),
    Unpublished,
    /// The account has no such page.
    Unknown,
    Removed(Page),
    Unreachable(Failure),
}

/// Why the page was not published.
#[derive(Debug, Clone, PartialEq)]
enum Trouble {
    Build(BuildError),
    /// Something that was ticked shows nothing, or is not in the project
    /// file: each by name, and why.
    LeavesOut {
        page: Vec<(String, String)>,
        project: Vec<(String, String)>,
    },
    /// The page could not be shown before it is published.
    Preview(String),
    /// The server could not be asked about the page before the upload.
    NotReached(Failure),
    Failed(Failure),
    /// The answer to the last request is lost.
    Outcome,
}

/// Something that the project keeps of its page.
#[derive(Debug, Clone, PartialEq)]
enum Fact {
    /// The author sends this.
    Chosen {
        slug: String,
        is_new: bool,
        choices: PageChoices,
    },
    Pending(PendingVersion),
    /// The request on its way published nothing.
    NotPublished,
    Published(PublishedVersion),
}

impl Fact {
    fn write(self, page: &mut ProjectPublication) {
        match self {
            Self::Chosen {
                slug,
                is_new,
                choices,
            } => {
                if is_new {
                    page.forget_page();
                }
                page.slug = Some(slug);
                page.choices = Some(choices);
            }
            // The project was saved as another file meanwhile, and the page
            // stays with the first.
            _ if page.slug.is_none() => {}
            Self::Pending(pending) => page.pending = Some(pending),
            Self::NotPublished => page.pending = None,
            Self::Published(version) => {
                page.pending = None;
                page.version = Some(version);
            }
        }
    }
}

impl Work {
    fn new(step: Step) -> Self {
        Self {
            step,
            contents: None,
            form: None,
            kept: ProjectPublication::default(),
            page: Known::NotAsked,
            trouble: None,
            built: None,
            sending: None,
            keeping: None,
            tell: Vec::new(),
        }
    }

    /// Since when it waits for the results of the project, if it does.
    fn waits(&self) -> Option<crate::time_compat::Instant> {
        match &self.step {
            Step::Reading {
                answer: None,
                since,
                ..
            } => Some(*since),
            _ => None,
        }
    }

    /// Whether the page is being made or sent.
    fn is_under_way(&self) -> bool {
        match self.step {
            Step::Making { then, .. } => then == Then::Send,
            // How it ended is not taken yet, and somebody has to be told.
            Step::Made | Step::Sending => true,
            _ => false,
        }
    }

    /// The form changed, so the page is not what it was.
    fn changed(&mut self) {
        self.built = None;
        self.sending = None;
        if self.trouble != Some(Trouble::Outcome) {
            self.trouble = None;
        }
    }

    /// Forget everything but what was filled in.
    fn close(&mut self) {
        let (form, tell) = (self.form.take(), std::mem::take(&mut self.tell));
        *self = Self::new(Step::Closed);
        self.form = form;
        self.tell = tell;
    }
}

/// The project that is open, by its id.
fn open_project(cx: &Cx<'_, CloudFeature>) -> String {
    cx.model.workspace.content.project.id().to_string()
}

/// The project as a save reads it.
fn lifecycle_view<'a>(cx: &'a Cx<'_, CloudFeature>) -> LifecycleView<'a> {
    LifecycleView {
        model: cx.model,
        platform: cx.platform,
        workspace: cx.wb.workspace,
        presentation: cx.peers.results().saved_presentation(),
    }
}

/// Whether the account can publish, as far as the application knows.
fn can_publish(account: &CloudSessionSnapshot) -> bool {
    is_signed_in(account)
        && (account.features.iter()).any(|feature| feature == CLOUD_PUBLISHING_FEATURE)
}

/// Whether somebody is signed in. The application knows who it was the last
/// time before the server has answered.
fn is_signed_in(account: &CloudSessionSnapshot) -> bool {
    account.signed_in()
        || (account.phase == CloudSessionPhase::Bootstrapping && account.principal.is_some())
}

/// Open the Publish window for the project.
pub(crate) fn open(cx: &mut Cx<'_, CloudFeature>) {
    let project = open_project(cx);
    cx.state.windows.publish = true;
    cx.own.account.read_account();
    let known = cx.own.publishing.works.get(&project);
    if known.is_some_and(|work| !matches!(work.step, Step::Closed | Step::Nothing(_))) {
        return;
    }
    let since = crate::time_compat::Instant::now();
    let mut work = Work::new(read_project(cx, since));
    if let Some(before) = cx.own.publishing.works.remove(&project) {
        work.form = before.form;
        work.tell = before.tell;
    }
    cx.own.publishing.works.insert(project, work);
}

/// Begin to read the open project.
fn read_project(cx: &Cx<'_, CloudFeature>, since: crate::time_compat::Instant) -> Step {
    if let Some(OpenedReadOnly::LiveSession { host, .. }) = &cx.model.safe_mode.opened_read_only {
        return Step::Nothing(format!(
            "This is {host}\u{2019}s project, and only {host} can publish it."
        ));
    }
    let progress = Arc::new(Progress::default());
    if samples_are_coming(cx) {
        return Step::Reading {
            answer: None,
            progress,
            since,
        };
    }
    let capture = Capture::of(Reads {
        project: &lifecycle_view(cx),
        results: cx.peers.results(),
        labels: cx.peers.design().parameter_labels(),
    });
    match capture {
        Err(error) => Step::Nothing(error.to_string()),
        Ok(capture) => {
            let reading = Arc::clone(&progress);
            let repaint = cx.own.publishing.repaint.clone();
            Step::Reading {
                answer: Some(Answer::of(repaint, move || async move {
                    capture.open(&reading).await
                })),
                progress,
                since,
            }
        }
    }
}

/// Whether the project is open and its results are still being fetched. Only a
/// browser opens a project that way.
fn samples_are_coming(cx: &Cx<'_, CloudFeature>) -> bool {
    #[cfg(target_arch = "wasm32")]
    return rspice_app_state::state::run_store::browser::is_loading(&cx.model.simulation);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = cx;
        false
    }
}

/// Take what the threads beside the window finished. Runs every frame.
pub(crate) fn poll(cx: &mut Cx<'_, CloudFeature>, ctx: &Context) {
    if let Some(link) = cx.own.publishing.web.links().take() {
        open_from_web::open_link(cx, link);
    }
    #[cfg(target_arch = "wasm32")]
    sign_in::come_back(cx);
    let open_id = open_project(cx);
    let is_shown = cx.state.windows.publish;
    if let Some(since) = cx.own.publishing.works.get(&open_id).and_then(Work::waits)
        && !samples_are_coming(cx)
    {
        let step = read_project(cx, since);
        if let Some(work) = cx.own.publishing.works.get_mut(&open_id) {
            work.step = step;
        }
    }
    // A guest in a live session has the host's project under the id that it
    // also has in a file of the guest. A page of the guest is that file's.
    let is_own = !cx.model.safe_mode.hosts_project();
    let ids: Vec<String> = cx.own.publishing.works.keys().cloned().collect();
    for id in ids {
        let is_in_front = id == open_id;
        let is_open = is_in_front && is_own;
        if is_open {
            tell_project(cx, &id);
        }
        poll_work(cx, ctx, &id, is_open, is_in_front && is_shown);
    }
    // What was filled in for a project belongs to its window.
    cx.own.publishing.works.retain(|id, work| {
        *id == open_id || work.is_under_way() || !work.tell.is_empty() || {
            matches!(work.step, Step::Making { .. })
        }
    });
}

/// Write what the project has to keep of its page. A project that is saved
/// stays saved.
fn tell_project(cx: &mut Cx<'_, CloudFeature>, id: &str) {
    let has_news = |cx: &Cx<'_, CloudFeature>| {
        (cx.own.publishing.works.get(id)).is_some_and(|work| !work.tell.is_empty())
    };
    if !has_news(cx) || project_lifecycle::operation_in_progress(cx.platform) {
        return;
    }
    let keeps_saved = is_saved(cx);
    let Some(work) = cx.own.publishing.works.get_mut(id) else {
        return;
    };
    let content = &cx.model.workspace.content;
    let mut page = content.publication.clone();
    for fact in std::mem::take(&mut work.tell) {
        fact.write(&mut page);
    }
    if page != content.publication {
        cx.model.workspace.content.set_publication(page);
        if keeps_saved {
            cx.wb.outbox.push(ProjectFileAction::Save);
        }
    }
}

/// Whether everything of the project is in its file. A browser asks for a
/// place to save to, so there the project only counts as changed.
fn is_saved(cx: &Cx<'_, CloudFeature>) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = cx;
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        project_lifecycle::canonical_native_path(cx.platform).is_some()
            && !project_lifecycle::has_unsaved_changes(&lifecycle_view(cx))
    }
}

fn poll_work(
    cx: &mut Cx<'_, CloudFeature>,
    ctx: &Context,
    id: &str,
    is_open: bool,
    is_shown: bool,
) {
    let saving = project_lifecycle::operation_in_progress(cx.platform);
    let Some(work) = cx.own.publishing.works.get_mut(id) else {
        return;
    };
    let account = &cx.own.account;
    if is_open && work.kept != cx.model.workspace.content.publication {
        work.kept = cx.model.workspace.content.publication.clone();
        // What the project is still to be told holds already.
        for fact in &work.tell {
            fact.clone().write(&mut work.kept);
        }
    }
    work.ask(account);
    let was_under_way = work.is_under_way();
    match &work.step {
        Step::Reading { answer, .. } => {
            if let Some(read) = answer.as_ref().and_then(Answer::take) {
                work.read(read, account.snapshot());
            }
        }
        Step::Making { answer, then, .. } => {
            let then = *then;
            if let Some((contents, slug, built)) = answer.take() {
                work.contents = Some(contents);
                work.made(ctx, account, slug, built, then);
            }
        }
        _ => {}
    }
    if matches!(work.step, Step::Made) {
        work.send(ctx, account);
    }
    if let Some(sending) = work
        .sending
        .clone()
        .filter(|_| matches!(work.step, Step::Sending))
    {
        work.follow(&sending, is_open, saving);
    }
    let ended = was_under_way && !work.is_under_way();
    if ended {
        // How the attempt before it ended is no news any more.
        cx.wb.toasts.withdraw(notices_about(id));
        if !is_shown {
            say_end(cx, ctx, id, is_open);
        }
    }
}

/// What the notices on how the publishing of the page `id` ended are about.
fn notices_about(id: &str) -> egui::Id {
    egui::Id::new(("published page", id))
}

/// Say how a page ended whose window is closed.
fn say_end(cx: &mut Cx<'_, CloudFeature>, ctx: &Context, id: &str, is_open: bool) {
    let publishing = &mut cx.own.publishing;
    let Some(work) = publishing.works.get_mut(id) else {
        return;
    };
    let title = work.title();
    match &work.step {
        Step::Published(sent) => {
            let page = publishing.links.len();
            publishing.links.push(sent.url.clone());
            cx.wb.toasts.notify_with_action(
                ctx,
                ToastKind::Success,
                "Published",
                format!("“{title}”, version {}", sent.version),
                NotificationAction::OpenPublishedPage { page },
            );
            work.close();
        }
        _ => {
            let Some(why) = work.trouble.as_ref().map(window::trouble_words) else {
                return;
            };
            cx.wb.toasts.notify_outcome(
                ctx,
                ToastKind::Error,
                format!("“{title}” was not published"),
                why,
                is_open.then_some(NotificationAction::ShowPublishing),
                Some(notices_about(id)),
            );
        }
    }
}

impl Work {
    /// Have the project keep `fact`, now or when it is open again.
    fn tell(&mut self, fact: Fact) {
        fact.clone().write(&mut self.kept);
        self.tell.push(fact);
    }

    /// What notices call the page.
    fn title(&self) -> String {
        (self.form.as_ref()).map_or_else(String::new, |form| form.choices.title.trim().to_owned())
    }

    /// The version that the project knows.
    fn known_version(&self) -> u32 {
        let version = self.kept.version.as_ref();
        version.map_or(0, |version| version.number)
    }

    /// Ask the server for the project's page, once somebody is signed in.
    fn ask(&mut self, account: &CloudAccountService) {
        match &self.page {
            Known::NotAsked => {
                if matches!(self.step, Step::Closed | Step::Nothing(_)) {
                    return;
                }
                let Some(slug) = self.kept.slug.clone() else {
                    self.page = Known::New;
                    return;
                };
                let Some(server) = account
                    .server()
                    .filter(|_| is_signed_in(account.snapshot()))
                else {
                    return;
                };
                self.page = match self.kept.pending.clone() {
                    Some(pending) => Known::AskingOutcome(
                        server.beside(async move |server| server.outcome_of(&slug, &pending).await),
                    ),
                    None => {
                        Known::Asking(server.beside(async move |server| server.find(&slug).await))
                    }
                };
            }
            Known::Asking(answer) => {
                if let Some(found) = answer.take() {
                    self.page = match found {
                        Ok(Found::Open(page)) => {
                            if let Some(form) = &mut self.form {
                                form.server_says(page.listed);
                            }
                            Known::Open(page)
                        }
                        Ok(Found::Unpublished) => Known::Unpublished,
                        // The first upload did not get as far as a page.
                        Ok(Found::Unknown) if self.kept.version.is_none() => Known::New,
                        Ok(Found::Unknown) => Known::Unknown,
                        Ok(Found::Removed(page)) => Known::Removed(page),
                        Err(failure) => Known::Unreachable(failure),
                    };
                }
            }
            Known::AskingOutcome(answer) => {
                if let Some(outcome) = answer.take() {
                    match (outcome, self.kept.pending.clone()) {
                        (Ok(Some(sent)), Some(pending)) => {
                            self.tell(Fact::Published(PublishedVersion {
                                number: sent.version,
                                entries: pending.entries,
                            }));
                            self.page = Known::NotAsked;
                            self.trouble = None;
                            self.step = Step::Published(sent);
                        }
                        (Ok(_), _) => {
                            self.tell(Fact::NotPublished);
                            self.page = Known::NotAsked;
                        }
                        (Err(failure), _) => self.page = Known::Unreachable(failure),
                    }
                }
            }
            _ => {}
        }
    }

    /// The project is read.
    fn read(&mut self, read: Result<Contents, BuildError>, account: &CloudSessionSnapshot) {
        let contents = match read {
            Ok(contents) => contents,
            Err(BuildError::Cancelled) => return self.close(),
            Err(error) => {
                self.step = Step::Nothing(error.to_string());
                return;
            }
        };
        match Form::new(&contents, self.form.take(), account) {
            Some(mut form) => {
                if let Known::Open(page) = &self.page {
                    form.server_says(page.listed);
                }
                self.form = Some(form);
                self.contents = Some(contents);
                self.step = Step::Form;
            }
            None => {
                self.step = Step::Nothing(
                    "This project is empty. Draw a schematic or open a netlist first.".to_owned(),
                );
            }
        }
    }

    /// Make the page of the form.
    fn make(&mut self, ctx: &Context, then: Then) {
        let slug = self.address();
        let (Some(contents), Some(form)) = (self.contents.take(), &self.form) else {
            return;
        };
        let mut choices = form.for_page();
        if then == Then::Preview {
            for (text, blank) in [
                (&mut choices.title, "Untitled"),
                (&mut choices.author, "Author"),
            ] {
                if text.trim().is_empty() {
                    blank.clone_into(text);
                }
            }
        }
        let progress = Arc::new(Progress::default());
        let making = Arc::clone(&progress);
        self.trouble = None;
        self.sending = None;
        self.built = None;
        self.step = Step::Making {
            answer: Answer::of(Some(ctx.clone()), move || async move {
                let built = contents.build(&choices, Some(&slug), &making).await;
                (contents, slug, built)
            }),
            progress,
            then,
        };
    }

    /// The address of the page that is published next.
    fn address(&self) -> String {
        let fresh = || (self.form.as_ref()).map_or_else(String::new, |form| form.new_slug.clone());
        match &self.page {
            Known::Open(_) if self.wants_new_page() => fresh(),
            Known::Open(page) => page.slug.clone(),
            Known::Unpublished | Known::Unknown | Known::Removed(_) => fresh(),
            _ => self.kept.slug.clone().unwrap_or_else(fresh),
        }
    }

    /// Whether the author wants a page of its own for a project that has one.
    fn wants_new_page(&self) -> bool {
        self.form.as_ref().is_some_and(|form| form.is_new_page)
    }

    /// The page is made.
    fn made(
        &mut self,
        ctx: &Context,
        account: &CloudAccountService,
        slug: String,
        built: Result<Built, BuildError>,
        then: Then,
    ) {
        match built {
            Ok(built) => {
                let leaves_out = !(built.left_out.is_empty() && built.not_in_project.is_empty());
                self.built = Some(Ready {
                    slug,
                    packed: Arc::new(built.packed),
                    entries: built.entries,
                    leaves_out: leaves_out.then_some(Trouble::LeavesOut {
                        page: built.left_out,
                        project: built.not_in_project,
                    }),
                    is_sketch: then == Then::Preview
                        && (self.form.as_ref()).is_none_or(|form| form.missing().is_some()),
                });
                self.step = Step::Form;
                match then {
                    Then::Send => self.publish(ctx),
                    Then::Preview => self.preview(ctx, account),
                }
            }
            Err(BuildError::Cancelled) => self.step = Step::Form,
            Err(error) => {
                log::warn!("the page was not made: {error:?}");
                if let (BuildError::TooLarge { each, .. }, Some(form), Some(contents)) =
                    (&error, &mut self.form, &self.contents)
                {
                    form.sizes.extend(each.clone());
                    form.refresh(contents);
                }
                self.trouble = Some(Trouble::Build(error));
                self.step = Step::Form;
            }
        }
    }

    /// Publish the form: make the page first where it is not made yet.
    fn publish(&mut self, ctx: &Context) {
        self.trouble = None;
        match self.sending.as_ref().filter(|sending| sending.goes_on()) {
            Some(sending) => {
                sending.go();
                self.step = Step::Sending;
            }
            None => match self.built.as_mut().filter(|built| !built.is_sketch) {
                Some(built) => match built.leaves_out.take() {
                    Some(leaves_out) => {
                        self.trouble = Some(leaves_out);
                        self.step = Step::Form;
                    }
                    None => self.step = Step::Made,
                },
                None => self.make(ctx, Then::Send),
            },
        }
    }

    /// Show the page as other people will see it.
    fn preview(&mut self, ctx: &Context, account: &CloudAccountService) {
        let address = self.address();
        let Some(built) = self.built.as_ref().filter(|built| built.slug == address) else {
            return self.make(ctx, Then::Preview);
        };
        let (Some(form), Some(server)) = (&self.form, account.server()) else {
            return;
        };
        let after = self.published_after();
        let now = crate::time_compat::checked_unix_time_ms().unwrap_or(0) / 1000;
        let draft = Draft {
            packed: Arc::clone(&built.packed),
            slug: address,
            version: rspice_publication::page::Version {
                number: after + 1,
                published: i64::try_from(now).unwrap_or(0),
                changes: match after {
                    0 => String::new(),
                    _ => form.what_changed.trim().to_owned(),
                },
                removed: false,
            },
            listed: form.listed == 1,
            origin: server.origin().to_owned(),
        };
        match Preview::show(draft) {
            Ok(preview) => {
                #[cfg(not(target_arch = "wasm32"))]
                ctx.open_url(egui::OpenUrl::new_tab(preview.url()));
                self.step = Step::Previewing(preview);
            }
            Err(error) => {
                self.trouble = Some(Trouble::Preview(error.to_string()));
                self.step = Step::Form;
            }
        }
    }

    /// The newest version that the next one comes after, as far as it is
    /// known, or 0 for a new page.
    fn published_after(&self) -> u32 {
        match &self.page {
            Known::Open(_) if self.wants_new_page() => 0,
            Known::Open(page) => page.newest_number().max(self.known_version()),
            Known::Unpublished | Known::Unknown | Known::Removed(_) | Known::New => 0,
            _ => self.known_version(),
        }
    }

    /// Send the page that is made, once the server has said what it knows of
    /// the page before.
    fn send(&mut self, ctx: &Context, account: &CloudAccountService) {
        let slug = self.address();
        let (Some(built), Some(form)) = (&self.built, &self.form) else {
            self.step = Step::Form;
            return;
        };
        let after = match &self.page {
            Known::Asking(_) | Known::AskingOutcome(_) | Known::NotAsked => {
                if is_signed_in(account.snapshot()) {
                    return;
                }
                self.step = Step::Form;
                return;
            }
            Known::Unreachable(failure) => {
                self.trouble = Some(Trouble::NotReached(failure.clone()));
                self.page = Known::NotAsked;
                self.step = Step::Form;
                return;
            }
            Known::Open(_) if form.is_new_page => None,
            Known::Open(page) => {
                let newest = page.newest_number();
                // A version that the author has not seen is shown first.
                if newest > form.seen {
                    self.step = Step::Form;
                    return;
                }
                Some(newest)
            }
            Known::New | Known::Unpublished | Known::Unknown | Known::Removed(_) => None,
        };
        let Some(server) = account.server() else {
            self.step = Step::Form;
            return;
        };
        if built.slug != slug {
            return self.make(ctx, Then::Send);
        }
        let chosen = Fact::Chosen {
            slug: slug.clone(),
            is_new: after.is_none(),
            choices: form.choices.clone(),
        };
        self.keeping = None;
        self.sending = Some(Sending::start(
            server.clone(),
            Order {
                slug,
                after,
                listed: form.listed == 1,
                what_changed: match after {
                    Some(_) => form.what_changed.trim().to_owned(),
                    None => String::new(),
                },
                packed: Arc::clone(&built.packed),
                entries: built.entries.clone(),
            },
        ));
        self.tell(chosen);
        self.step = Step::Sending;
    }

    /// Follow the page on its way.
    fn follow(&mut self, sending: &Sending, is_open: bool, saving: bool) {
        match sending.stage() {
            Stage::Uploading { .. } | Stage::LastStep => {}
            Stage::Keep(pending) => {
                // Files that the server lost make a new request.
                if self.keeping.as_ref() != Some(&pending.key) {
                    self.keeping = Some(pending.key.clone());
                    self.tell(Fact::Pending(pending));
                } else if !is_open || (self.tell.is_empty() && !saving) {
                    sending.kept();
                }
            }
            Stage::Published(sent) => {
                self.tell(Fact::Published(PublishedVersion {
                    number: sent.version,
                    entries: sending.order().entries.clone(),
                }));
                if let Some(form) = &mut self.form {
                    form.what_changed.clear();
                    form.is_new_page = false;
                }
                self.sending = None;
                self.built = None;
                self.page = Known::NotAsked;
                self.step = Step::Published(sent);
            }
            Stage::Failed(failure) => {
                if self.keeping.take().is_some() {
                    self.tell(Fact::NotPublished);
                }
                // The page is looked at again before the next attempt.
                if matches!(failure, Failure::NewerVersion { .. } | Failure::NotFound) {
                    self.page = Known::NotAsked;
                    self.sending = None;
                }
                self.trouble = Some(Trouble::Failed(failure));
                self.step = Step::Form;
            }
            Stage::Unknown => {
                self.trouble = Some(Trouble::Outcome);
                self.step = Step::Form;
            }
            Stage::Stopped => {
                self.sending = None;
                self.step = Step::Form;
            }
        }
    }
}

impl Publishing {
    /// Publishing that has `repaint` drawn when something beside it ends.
    pub fn new(repaint: Option<Context>) -> Self {
        Self {
            web: open_from_web::OpenFromWeb::new(repaint.clone()),
            repaint,
            ..Self::default()
        }
    }

    /// What the status bar says while a page is on its way.
    pub fn status(&self) -> Option<String> {
        let work = self.works.values().find(|work| work.is_under_way())?;
        Some(match &work.step {
            Step::Making { progress, .. } => {
                format!("Making the page, {} %", percent(progress.fraction()))
            }
            _ => match work.sending.as_ref()?.stage() {
                Stage::Uploading { waiting: true, .. } => "Publishing, no connection".to_owned(),
                Stage::Uploading { sent, total, .. } => {
                    format!("Publishing, {} %", percent(share(sent, total)))
                }
                _ => "Publishing".to_owned(),
            },
        })
    }

    /// Stop every page on its way, for RSpice to close. A request that may
    /// have arrived already is asked about when the project is published
    /// next.
    pub fn stop(&mut self) {
        for work in std::mem::take(&mut self.works).into_values() {
            if let Step::Making { progress, .. } = &work.step {
                progress.cancel();
            }
            if let Some(sending) = &work.sending {
                sending.stop();
            }
        }
    }

    /// Whether closing RSpice would stop a page on its way.
    pub fn is_under_way(&self) -> bool {
        self.works.values().any(Work::is_under_way)
    }

    /// The page that a notice offers to open.
    pub fn link(&self, page: usize) -> Option<&str> {
        self.links.get(page).map(String::as_str)
    }
}

fn percent(share: f32) -> u32 {
    (share.clamp(0.0, 1.0) * 100.0).floor() as u32
}

fn share(part: u64, whole: u64) -> f32 {
    if whole == 0 {
        0.0
    } else {
        (part as f64 / whole as f64) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A project that is closed cannot be told that its last request came to
    /// nothing, and the server is not asked about it again and again.
    #[test]
    fn a_lost_request_of_a_closed_project_is_asked_about_once() {
        let pending = PendingVersion {
            key: "a-key".to_owned(),
            after: Some(2),
            listed: false,
            what_changed: String::new(),
            description: uuid::Uuid::new_v4(),
            parts: Vec::new(),
            entries: BTreeMap::new(),
        };
        let mut work = Work::new(Step::Form);
        work.kept.slug = Some("k7m2p9wr4tsx".to_owned());
        work.kept.pending = Some(pending);
        let answer = Answer::of(None, || async { Ok(None) });
        work.page = Known::AskingOutcome(answer);
        let account = CloudAccountService::unconfigured();
        while matches!(work.page, Known::AskingOutcome(_)) {
            work.ask(&account);
            std::thread::yield_now();
        }
        assert_eq!(work.tell, [Fact::NotPublished]);
        assert_eq!(work.kept.pending, None);
        assert_eq!(work.kept.slug.as_deref(), Some("k7m2p9wr4tsx"));
    }
}
