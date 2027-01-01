//! A version on its way to this computer, until the project is open.
//!
//! A project that is new here gets its file first and is then opened like any
//! other. A version that goes over the open project waits twice for the
//! application: before anything is asked of the server, so that the person
//! can say what becomes of changes that were not saved, and once all of it is
//! here, so that the open project and its file change together.

use std::path::{Path, PathBuf};

use rspice_app_services::services::recent_files::project_folder;
use rspice_cloud_client::contract::{ProjectFile, ProjectVersion};
use rspice_cloud_live::Uuid;
use rspice_project::lifecycle::ProjectLifecycleError;

#[cfg(target_arch = "wasm32")]
mod browser;

use super::super::{
    Asked, AskedFor, Download, DownloadTrouble, EachSave, Known, NotSent, Question, Sending,
};
use super::super::{Saves, to_cloud};
use super::{lists, note, says, signed_in};
use crate::services::saves::fetching::{Arrived, Fetching, Order, Place, Placed, Trouble, Way};
use crate::services::saves::record::{KnownVersion, Record};
use crate::services::server::{Answer, Failure};
use crate::workbench::cloud::CloudFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::{OpenCloudFile, TakeCloudVersion};
use crate::workbench::lifecycle::project_lifecycle::{self, WorkingStamp};
#[cfg(target_arch = "wasm32")]
use crate::workbench::lifecycle::project_lifecycle::{PersistenceBinding, ReplacedBrowserProject};
use crate::workbench::publish::words::short_date;

/// A version that was asked for.
pub(super) struct Taking {
    project: Uuid,
    /// The name of the project in the cloud.
    name: String,
    goal: Goal,
    step: Step,
    /// What the open project was when the person let it go.
    let_go: Option<WorkingStamp>,
    /// The application took up that the open project has to go.
    is_asked: bool,
}

enum Goal {
    /// The project gets a file on this computer.
    Open,
    /// The version gets a file of its own, which is not in the cloud.
    Copy,
    /// The version goes over the open project, whose file this is.
    Over {
        file: PathBuf,
        /// The version to make the newest first.
        back_to: Option<u32>,
        what: AskedFor,
    },
}

enum Step {
    /// The browser says whether it still has the project.
    #[cfg(target_arch = "wasm32")]
    Looks(PathBuf, Answer<bool>),
    /// The person says what becomes of the open project.
    Asks,
    /// The last Save has to be in the cloud.
    Saves {
        is_asked: bool,
    },
    Restores(Answer<Result<ProjectVersion, Failure>>),
    Comes(Fetching),
    /// Everything is here, and waits for the application to let the open
    /// project go.
    Goes(Fetching),
    /// It goes to its place, which cannot be stopped. Without an answer the
    /// application does it.
    Places(Fetching, Option<Answer<Result<Placed, String>>>),
}

impl Drop for Taking {
    fn drop(&mut self) {
        if let Step::Comes(fetching) | Step::Goes(fetching) | Step::Places(fetching, _) = &self.step
        {
            fetching.stop();
        }
    }
}

/// A version that is here, for the application to put over the open project.
pub struct Coming {
    /// The project file that it replaces.
    pub file: PathBuf,
    arrived: Arrived,
    /// The files this computer had of the version before.
    known: Vec<ProjectFile>,
}

/// A version in the place of the one before, whose files can still come back.
#[must_use = "the files of the version before wait until this is kept or put back"]
pub struct Taken {
    placed: Placed,
    known: Vec<ProjectFile>,
}

impl Coming {
    /// Put the files in their place. A sentence says why it was not done.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn place(self) -> Result<Taken, String> {
        let placed = self.arrived.place()?;
        Ok(Taken {
            placed,
            known: self.known,
        })
    }

    /// Put the version in the place of the open project, which is saved as
    /// `open`. A sentence says why it was not done.
    #[cfg(target_arch = "wasm32")]
    pub async fn place(self, open: PersistenceBinding) -> Result<Taken, String> {
        let placed = self.arrived.place(Some(open)).await?;
        Ok(Taken {
            placed,
            known: self.known,
        })
    }
}

impl Taken {
    /// The files with results that the project names and that were not saved in
    /// the cloud.
    pub fn missing_results(&self) -> &[String] {
        &self.placed.missing_results
    }

    /// Bring the files of the version before back.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn put_back(self) -> Result<(), String> {
        self.placed.put_back()
    }

    /// The open project's file with the new version in it.
    #[cfg(target_arch = "wasm32")]
    pub fn replaced(&mut self) -> Option<&mut ReplacedBrowserProject> {
        self.placed.replaced.as_mut()
    }

    /// Give the version before up to whoever brings it back.
    #[cfg(target_arch = "wasm32")]
    pub fn into_replaced(self) -> Option<ReplacedBrowserProject> {
        self.placed.replaced
    }
}

impl Saves {
    /// Whether the person let the open project go before, as it is at
    /// `stamp`. If not, the version waits for them to say it.
    pub fn may_take_over(&mut self, stamp: &WorkingStamp) -> bool {
        let Some(taking) = &mut self.from_cloud.taking else {
            return false;
        };
        taking.is_asked = true;
        taking.let_go.as_ref() == Some(stamp)
    }

    /// Whether a version waits for the person to let the open project go.
    pub fn waits_to_take_over(&self) -> bool {
        (self.from_cloud.taking.as_ref()).is_some_and(|taking| taking.is_asked)
    }

    /// The person keeps the open project. Nothing was changed.
    pub fn keep_open_project(&mut self) {
        self.from_cloud.taking = None;
        self.facts.download = None;
        forget_answer(self);
    }

    fn name_of(&self, project: Uuid) -> String {
        if let Known::Is(versions) = &self.facts.versions
            && versions.project.id == project
        {
            return versions.project.name.clone();
        }
        if let Known::Is(projects) = &self.facts.projects
            && let Some(listed) = projects.iter().find(|listed| listed.project.id == project)
        {
            return listed.project.name.clone();
        }
        let in_cloud = (self.facts.here.as_ref()).and_then(|here| here.cloud.as_ref());
        in_cloud
            .filter(|in_cloud| in_cloud.id == project)
            .map_or_else(|| "Project".to_owned(), |in_cloud| in_cloud.name.clone())
    }

    /// The newest version that this computer knows of: from the list, from the
    /// question about another computer's Save, or from what it saved itself.
    fn newest_known(&self, project: Uuid, record: Option<&Record>) -> u32 {
        let listed = match &self.facts.versions {
            Known::Is(versions) if versions.project.id == project => versions.project.newest.number,
            _ => match &self.facts.projects {
                Known::Is(projects) => (projects.iter())
                    .find(|listed| listed.project.id == project)
                    .map_or(0, |listed| listed.project.newest.number),
                _ => 0,
            },
        };
        let here = record
            .filter(|record| record.project == project)
            .and_then(|record| record.version.as_ref())
            .map_or(0, |version| version.number);
        let in_front = (self.facts.here.as_ref()).and_then(|here| here.cloud.as_ref());
        let asked_about = match &self.facts.question {
            Some(Question::Newer { cloud, .. } | Question::SavedElsewhere { cloud, .. })
                if in_front.is_none_or(|in_cloud| in_cloud.id == project) =>
            {
                cloud.number
            }
            _ => 0,
        };
        listed.max(here).max(asked_about)
    }
}

/// The answer to what a window asked for is given, or not wanted any more.
fn forget_answer(saves: &mut Saves) {
    let waits = |what| matches!(what, AskedFor::GoBack { .. } | AskedFor::Choice);
    saves.facts.asked.take_if(|asked| waits(asked.what));
}

/// The open project, when it is this one.
fn open_file(cx: &Cx<'_, CloudFeature>, project: Uuid) -> Option<PathBuf> {
    let cloud = cx.model.workspace.content.cloud?;
    (cloud.id == project && Some(cloud.account) == signed_in(cx)).then_some(())?;
    project_lifecycle::file_of_open_project(cx.platform)
}

pub(super) fn open(cx: &mut Cx<'_, CloudFeature>, project: Uuid, folder: Option<PathBuf>) {
    let account = signed_in(cx);
    let file = account.and_then(|account| cx.own.saves.records.file_of(project, account));
    if let Some(file) = file {
        #[cfg(not(target_arch = "wasm32"))]
        cx.wb.outbox.push(OpenCloudFile(file));
        #[cfg(target_arch = "wasm32")]
        browser::look_for(cx, project, file);
        return;
    }
    open_new(cx, project, folder);
}

/// Have a project come that has no file on this computer.
fn open_new(cx: &mut Cx<'_, CloudFeature>, project: Uuid, folder: Option<PathBuf>) {
    let place = Place::New {
        folder: folder_for(cx, folder),
        name: cx.own.saves.name_of(project),
        copy: false,
    };
    let number = cx.own.saves.newest_known(project, None);
    bring(cx, Goal::Open, project, number, place, None);
}

pub(super) fn open_as_copy(cx: &mut Cx<'_, CloudFeature>, project: Uuid, number: u32) {
    let account = signed_in(cx);
    let saves = &cx.own.saves;
    let here = account.and_then(|account| saves.records.file_of(project, account));
    let saved = match &saves.facts.versions {
        Known::Is(versions) if versions.project.id == project => (versions.versions.iter())
            .find(|version| version.number == number)
            .map(|version| short_date(&version.saved_at)),
        _ => None,
    };
    let name = saves.name_of(project);
    let place = Place::New {
        name: saved.map_or_else(|| name.clone(), |day| format!("{name}, {day}")),
        folder: folder_for(
            cx,
            here.as_deref()
                .and_then(Path::parent)
                .map(Path::to_path_buf),
        ),
        copy: true,
    };
    bring(cx, Goal::Copy, project, number, place, here);
}

/// The folder for a new project file: `wanted`, or the one that a new project
/// gets.
fn folder_for(cx: &Cx<'_, CloudFeature>, wanted: Option<PathBuf>) -> PathBuf {
    wanted
        .or_else(|| project_folder(&cx.platform.recent_files))
        .unwrap_or_default()
}

pub(super) fn go_back(cx: &mut Cx<'_, CloudFeature>, project: Uuid, number: u32) {
    let what = AskedFor::GoBack { project, number };
    match open_file(cx, project) {
        Some(file) => over(cx, project, file, Some(number), what),
        // Its file on this computer asks about the newer version when it is
        // opened.
        None => lists::restore(
            cx,
            project,
            number,
            cx.own.saves.newest_known(project, None),
        ),
    }
}

/// Put a version over the open project: the newest one, or `back_to`, which is
/// made the newest first.
pub(super) fn take(cx: &mut Cx<'_, CloudFeature>, back_to: Option<u32>) {
    let what = (cx.own.saves.facts.asked.as_ref()).map_or(AskedFor::Choice, |asked| asked.what);
    let Some(cloud) = cx.model.workspace.content.cloud else {
        return;
    };
    if let Some(file) = open_file(cx, cloud.id) {
        over(cx, cloud.id, file, back_to, what);
    } else {
        fail(cx, what, "The project is not open any more.".to_owned());
    }
}

fn over(
    cx: &mut Cx<'_, CloudFeature>,
    project: Uuid,
    file: PathBuf,
    back_to: Option<u32>,
    what: AskedFor,
) {
    let saves = &mut cx.own.saves;
    saves.facts.asked = Some(Asked { what, failed: None });
    saves.from_cloud.taking = Some(Taking {
        project,
        name: saves.name_of(project),
        goal: Goal::Over {
            file,
            back_to,
            what,
        },
        step: Step::Asks,
        let_go: None,
        is_asked: false,
    });
    cx.wb.outbox.push(TakeCloudVersion);
}

/// Have a version come here.
fn bring(
    cx: &mut Cx<'_, CloudFeature>,
    goal: Goal,
    project: Uuid,
    number: u32,
    place: Place,
    here: Option<PathBuf>,
) {
    let Some(server) = cx.own.account.server().cloned() else {
        return;
    };
    let saves = &mut cx.own.saves;
    let let_go = saves
        .from_cloud
        .taking
        .take()
        .and_then(|mut taking| taking.let_go.take());
    let name = saves.name_of(project);
    saves.facts.download = Some(Download {
        name: name.clone(),
        done: 0,
        of: 0,
        trouble: None,
    });
    let order = Order {
        project,
        number,
        place,
        here,
    };
    saves.from_cloud.taking = Some(Taking {
        project,
        name,
        goal,
        step: Step::Comes(Fetching::start(server, order)),
        let_go,
        is_asked: false,
    });
}

/// Go on with a download that stopped, into `folder` if there is one.
pub(super) fn go_on(cx: &mut Cx<'_, CloudFeature>, folder: Option<PathBuf>) {
    let saves = &mut cx.own.saves;
    let Some(taking) = &mut saves.from_cloud.taking else {
        return;
    };
    let (Step::Comes(fetching) | Step::Goes(fetching)) = &taking.step else {
        return;
    };
    let fetching = fetching.clone();
    fetching.go(folder);
    if let Some(download) = &mut saves.facts.download {
        download.trouble = None;
    }
    taking.step = Step::Comes(fetching);
}

/// Give a download up. What arrived goes away.
pub(super) fn stop(cx: &mut Cx<'_, CloudFeature>) {
    let saves = &mut cx.own.saves;
    let taking = saves.from_cloud.taking.as_ref();
    if !taking.is_some_and(|taking| matches!(taking.step, Step::Places(..))) {
        saves.keep_open_project();
    }
}

/// The open project may go. Returns the version that takes its place, once
/// that is here.
pub(super) fn go_over(cx: &mut Cx<'_, CloudFeature>, stamp: WorkingStamp) -> Option<Coming> {
    let refused = if cx.model.simulation.execution.has_active_execution() {
        Some(ProjectLifecycleError::ActiveRun.to_string())
    } else {
        cx.model.safe_mode.read_only_reason()
    };
    let account = signed_in(cx);
    let saves = &mut cx.own.saves;
    let taking = saves.from_cloud.taking.as_mut()?;
    taking.is_asked = false;
    let Goal::Over { file, what, .. } = &taking.goal else {
        return None;
    };
    if let Some(why) = refused {
        let what = *what;
        match (&taking.step, &mut saves.facts.download) {
            (Step::Goes(_), Some(download)) => {
                download.trouble = Some(DownloadTrouble::Failed(as_sentence(&why)));
            }
            _ => fail(cx, what, as_sentence(&why)),
        }
        return None;
    }
    taking.let_go = Some(stamp);
    match &taking.step {
        Step::Asks => {
            taking.step = Step::Saves { is_asked: false };
            None
        }
        Step::Goes(fetching) => {
            let coming = Coming {
                file: file.clone(),
                arrived: fetching.arrived()?,
                known: account
                    .and_then(|account| saves.records.read(file, taking.project, account))
                    .and_then(|record| record.version)
                    .map(|version| version.files)
                    .unwrap_or_default(),
            };
            taking.step = Step::Places(fetching.clone(), None);
            Some(coming)
        }
        _ => None,
    }
}

/// The version is in its place and open, or a sentence says why not.
pub(super) fn went_over(cx: &mut Cx<'_, CloudFeature>, end: Result<Taken, String>) {
    let (placed, known) = match end {
        Ok(taken) => (taken.placed, taken.known),
        Err(why) => {
            not_placed(&mut cx.own.saves, why);
            return;
        }
    };
    let Some(project) = (cx.own.saves.from_cloud.taking.as_ref()).map(|taking| taking.project)
    else {
        let _ = placed.settle(&known);
        return;
    };
    keep_record(cx, project, &placed);
    settle(cx, placed, &known);
    let saves = &mut cx.own.saves;
    saves.keep_open_project();
    saves.facts.question = None;
    lists::refresh(cx, project);
}

/// The version is here and not in its place. It can be tried again.
fn not_placed(saves: &mut Saves, why: String) {
    if let Some(taking) = &mut saves.from_cloud.taking
        && let Step::Places(fetching, _) = &taking.step
    {
        taking.step = Step::Goes(fetching.clone());
    }
    if let Some(download) = &mut saves.facts.download {
        download.trouble = Some(DownloadTrouble::Failed(why));
    }
}

/// Keep which version the file in `placed` is.
fn keep_record(cx: &mut Cx<'_, CloudFeature>, project: Uuid, placed: &Placed) {
    let Some(account) = signed_in(cx) else {
        return;
    };
    if !placed.missing_results.is_empty() {
        cx.model.report_warning(
            "Opened without results",
            "The results of this project were not saved in the cloud.",
        );
    }
    let saves = &mut cx.own.saves;
    let before = saves.records.read(&placed.project, project, account);
    let each_save = match &before {
        Some(record) => record.each_save,
        None if placed.version.with_results => EachSave::WithResults,
        None => EachSave::WithoutResults,
    };
    // A record that cannot be written is said to be none: the next Save
    // compares the files instead.
    let _ = saves.records.write(&Record {
        each_save,
        other_files: before.as_ref().and_then(|record| record.other_files),
        without: before.map_or_else(Vec::new, |record| record.without),
        version: Some(KnownVersion {
            number: placed.version.number,
            saved_at: placed.version.saved_at.clone(),
            files: placed.files.clone(),
            design: None,
        }),
        results_elsewhere: placed.missing_results.clone(),
        ..Record::new(
            project,
            account,
            placed.project.clone(),
            saves.name_of(project),
        )
    });
    cx.platform.results_elsewhere = saves.results_elsewhere();
}

/// Let the files of the version before go, and say what the person has to
/// know of it.
fn settle(cx: &mut Cx<'_, CloudFeature>, placed: Placed, known: &[ProjectFile]) {
    for sentence in placed.settle(known) {
        cx.model
            .report_warning("A linked file has another name", sentence);
    }
}

fn fail(cx: &mut Cx<'_, CloudFeature>, what: AskedFor, why: String) {
    let saves = &mut cx.own.saves;
    saves.from_cloud.taking = None;
    saves.facts.download = None;
    saves.facts.asked = Some(Asked {
        what,
        failed: Some(why),
    });
}

/// `text`, which goes into a line, as a sentence of its own.
fn as_sentence(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().map(|first| first.to_uppercase().to_string());
    let end = if text.ends_with('.') { "" } else { "." };
    format!("{}{}{end}", first.unwrap_or_default(), letters.as_str())
}

pub(super) fn poll(cx: &mut Cx<'_, CloudFeature>) {
    let Some(taking) = &cx.own.saves.from_cloud.taking else {
        return;
    };
    match &taking.step {
        #[cfg(target_arch = "wasm32")]
        Step::Looks(..) => browser::looked(cx),
        Step::Asks | Step::Goes(_) | Step::Places(_, None) => {}
        Step::Places(_, Some(answer)) => {
            if let Some(placed) = answer.take() {
                opens(cx, placed);
            }
        }
        Step::Saves { .. } => save_first(cx),
        Step::Restores(answer) => {
            let Some(answer) = answer.take() else {
                return;
            };
            note(&mut cx.own.saves.facts, &answer);
            restored(cx, answer);
        }
        Step::Comes(fetching) => {
            let way = fetching.way();
            show_way(cx, way);
        }
    }
}

/// Go on once this computer's last Save is in the cloud, or say why it is not
/// there.
fn save_first(cx: &mut Cx<'_, CloudFeature>) {
    let saves = &mut cx.own.saves;
    let Some(taking) = &mut saves.from_cloud.taking else {
        return;
    };
    let Goal::Over {
        file,
        back_to,
        what,
    } = &taking.goal
    else {
        return;
    };
    let (project, file, back_to, what) = (taking.project, file.clone(), *back_to, *what);
    let sends = if let (Some(_), Step::Saves { is_asked }) = (back_to, &mut taking.step) {
        !std::mem::replace(is_asked, true) && matches!(what, AskedFor::GoBack { .. })
    } else {
        false
    };
    let newest = |cx: &Cx<'_, CloudFeature>| {
        let saves = &cx.own.saves;
        let record = signed_in(cx).and_then(|account| saves.records.read(&file, project, account));
        saves.newest_known(project, record.as_ref())
    };
    if sends {
        // The person chose from the list. So their own Save goes into it after
        // whatever is the newest there.
        let newest = newest(cx);
        to_cloud::send_now(cx, newest);
    }
    let saves = &mut cx.own.saves;
    let sending = (saves.facts.here.as_ref())
        .and_then(|here| here.cloud.as_ref())
        .map(|cloud| &cloud.sending);
    let why = match sending {
        None | Some(Sending::Quiet | Sending::Done { .. }) => None,
        Some(Sending::UnderWay { .. }) => return,
        Some(Sending::Waits { .. }) => Some(says(&Failure::NoConnection)),
        Some(Sending::NotSent { why, .. }) => Some(not_sent(why)),
    };
    if let Some(why) = why {
        to_cloud::not_now(saves);
        fail(
            cx,
            what,
            format!("Your last Save has to be in the cloud first. {why}"),
        );
        return;
    }
    let newest = newest(cx);
    let saves = &mut cx.own.saves;
    match back_to {
        Some(number) if number < newest => {
            let Some(server) = cx.own.account.server() else {
                return;
            };
            let computer = saves.facts.computer.clone();
            let answer = server.beside(async move |server| {
                let restored = server.restore_version(project, number, newest, &computer);
                restored.await
            });
            if let Some(taking) = &mut saves.from_cloud.taking {
                taking.step = Step::Restores(answer);
            }
        }
        _ => bring_over(cx, back_to.unwrap_or(newest)),
    }
}

fn restored(cx: &mut Cx<'_, CloudFeature>, answer: Result<ProjectVersion, Failure>) {
    let Some(taking) = &cx.own.saves.from_cloud.taking else {
        return;
    };
    let Goal::Over { what, .. } = taking.goal else {
        return;
    };
    let project = taking.project;
    match answer {
        Ok(version) => bring_over(cx, version.number),
        Err(failure) => {
            fail(cx, what, says(&failure));
            lists::refresh(cx, project);
        }
    }
}

/// Have the version `number` come for the place of the open project.
fn bring_over(cx: &mut Cx<'_, CloudFeature>, number: u32) {
    let Some(taking) = &mut cx.own.saves.from_cloud.taking else {
        return;
    };
    let project = taking.project;
    let goal = std::mem::replace(&mut taking.goal, Goal::Open);
    let Goal::Over { file, .. } = &goal else {
        return;
    };
    let (place, here) = (Place::Over(file.clone()), Some(file.clone()));
    bring(cx, goal, project, number, place, here);
}

/// Show how far a version is, and go on once it is here.
fn show_way(cx: &mut Cx<'_, CloudFeature>, way: Way) {
    let is_busy = project_lifecycle::operation_in_progress(cx.platform);
    let saves = &mut cx.own.saves;
    let Some(taking) = &mut saves.from_cloud.taking else {
        return;
    };
    let mut download = Download {
        name: taking.name.clone(),
        done: 0,
        of: 0,
        trouble: None,
    };
    match way {
        Way::Coming { done, of } => {
            (download.done, download.of) = (done, of);
            if of > 0 {
                saves.facts.no_connection = false;
            }
        }
        Way::Stopped { done, of, trouble } => {
            (download.done, download.of) = (done, of);
            saves.facts.no_connection = trouble == Trouble::Cloud(Failure::NoConnection);
            download.trouble = Some(match trouble {
                Trouble::Cloud(Failure::NoConnection) => DownloadTrouble::NoConnection,
                Trouble::Cloud(failure) => DownloadTrouble::Failed(says(&failure)),
                Trouble::Full { free, .. } => DownloadTrouble::DiskFull { free },
                Trouble::Damaged => DownloadTrouble::Failed(
                    "A part of the project arrived damaged, and nothing of it was kept.".to_owned(),
                ),
                Trouble::Unwritable(why) => DownloadTrouble::Failed(why),
            });
        }
        Way::Here => {
            let Step::Comes(fetching) = &taking.step else {
                return;
            };
            let fetching = fetching.clone();
            if matches!(taking.goal, Goal::Over { .. }) {
                // A Save that is on its way still writes in the file.
                if !is_busy {
                    taking.step = Step::Goes(fetching);
                    cx.wb.outbox.push(TakeCloudVersion);
                }
                return;
            }
            let (Some(arrived), Some(server)) = (fetching.arrived(), cx.own.account.server())
            else {
                return;
            };
            let answer = server.beside(async move |_| arrived.place_as_new().await);
            taking.step = Step::Places(fetching, Some(answer));
            return;
        }
    }
    saves.facts.download = Some(download);
}

/// A project that is new here is in its place and opens like any other, or a
/// sentence says why not.
fn opens(cx: &mut Cx<'_, CloudFeature>, placed: Result<Placed, String>) {
    let placed = match placed {
        Ok(placed) => placed,
        Err(why) => {
            not_placed(&mut cx.own.saves, why);
            return;
        }
    };
    let Some(taking) = &cx.own.saves.from_cloud.taking else {
        return;
    };
    let (is_copy, project) = (matches!(taking.goal, Goal::Copy), taking.project);
    #[cfg(not(target_arch = "wasm32"))]
    let file = placed.project.clone();
    #[cfg(target_arch = "wasm32")]
    let file = browser::list(cx, &placed);
    if !is_copy {
        keep_record(cx, project, &placed);
    }
    settle(cx, placed, &[]);
    cx.own.saves.keep_open_project();
    cx.wb.outbox.push(OpenCloudFile(file));
}

/// Why a Save is not in the cloud, as a sentence.
fn not_sent(why: &NotSent) -> String {
    match why {
        NotSent::SavedElsewhere(newer) => {
            format!("{} saved this project in the meantime.", newer.computer)
        }
        NotSent::StorageFull { .. } => "It needs more room than is free there.".to_owned(),
        NotSent::NoPlan => says(&Failure::NoPlan),
        NotSent::SignedOut => says(&Failure::SignedOut),
        NotSent::Deleted => "This project was deleted from the cloud.".to_owned(),
        NotSent::Failed(why) => why.clone(),
    }
}
