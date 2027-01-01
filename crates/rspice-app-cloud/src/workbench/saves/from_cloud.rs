//! What is in the cloud: the lists of it, a version on its way to this
//! computer, and the changes that are made there.

mod lists;
mod taking;

use rspice_cloud_client::contract::ProjectVersion;
use rspice_cloud_live::Uuid;

use super::{Ask, Facts};
use crate::services::server::Failure;
use crate::workbench::cloud::CloudFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::lifecycle::project_lifecycle::WorkingStamp;

pub use taking::{Coming, Taken};

/// What this part keeps between frames.
#[derive(Default)]
pub(super) struct FromCloud {
    /// Whose projects [`Facts`] has.
    account: Option<Uuid>,
    /// How many changes the records had when the application was told which
    /// results are on another computer.
    records: Option<u64>,
    lists: lists::Lists,
    taking: Option<taking::Taking>,
}

pub(super) fn carry_out(cx: &mut Cx<'_, CloudFeature>, ask: Ask) {
    follow_account(cx);
    match ask {
        Ask::ReadProjects => lists::read_projects(cx),
        Ask::ReadVersions(project) => lists::read_versions(cx, project),
        Ask::Rename { project, name } => lists::rename(cx, project, name),
        Ask::DeleteProject { project } => lists::delete_project(cx, project),
        Ask::DeleteVersion { project, number } => lists::delete_version(cx, project, number),
        Ask::Open { project, folder } => taking::open(cx, project, folder),
        Ask::OpenAsCopy { project, number } => taking::open_as_copy(cx, project, number),
        Ask::GoBack { project, number } => taking::go_back(cx, project, number),
        Ask::GoOn { folder } => taking::go_on(cx, folder),
        Ask::StopDownload => taking::stop(cx),
        _ => {}
    }
}

pub(super) fn poll(cx: &mut Cx<'_, CloudFeature>) {
    follow_account(cx);
    let changes = cx.own.saves.records.changes();
    if cx.own.saves.from_cloud.records != Some(changes) {
        cx.own.saves.from_cloud.records = Some(changes);
        cx.platform.results_elsewhere = cx.own.saves.results_elsewhere();
    }
    lists::poll(cx);
    taking::poll(cx);
}

/// Forget what belongs to somebody who is not signed in any more.
fn follow_account(cx: &mut Cx<'_, CloudFeature>) {
    let account = signed_in(cx);
    if cx.own.saves.from_cloud.account != account {
        let saves = &mut cx.own.saves;
        saves.from_cloud = FromCloud {
            account,
            ..FromCloud::default()
        };
        let none = Facts::default();
        saves.facts.projects = none.projects;
        saves.facts.versions = none.versions;
        saves.facts.storage = none.storage;
        saves.facts.download = none.download;
        saves.facts.asked = none.asked;
    }
}

/// Bring the newest version from the cloud, and put it over the open project.
pub(super) fn take_newest(cx: &mut Cx<'_, CloudFeature>) {
    taking::take(cx, None);
}

/// Make the version `number` the newest once more, and put it over the open
/// project. What this computer has is in the cloud already.
pub(super) fn go_back_to(cx: &mut Cx<'_, CloudFeature>, number: u32) {
    taking::take(cx, Some(number));
}

/// The open project may go, as it is at `stamp`. Returns the version that takes
/// its place, once that is here.
pub(crate) fn go_over(cx: &mut Cx<'_, CloudFeature>, stamp: WorkingStamp) -> Option<Coming> {
    taking::go_over(cx, stamp)
}

/// The version is in its place and open, or a sentence says why not.
pub(crate) fn went_over(cx: &mut Cx<'_, CloudFeature>, end: Result<Taken, String>) {
    taking::went_over(cx, end);
}

/// A Save became `version` of `project`.
pub(super) fn has_new_version(
    cx: &mut Cx<'_, CloudFeature>,
    project: Uuid,
    version: &ProjectVersion,
) {
    lists::has_new_version(cx, project, version);
}

/// Who is signed in.
fn signed_in(cx: &Cx<'_, CloudFeature>) -> Option<Uuid> {
    cx.own.account.server()?.signed_in()?.account
}

/// Keep whether the server was reached.
fn note<T>(facts: &mut Facts, answer: &Result<T, Failure>) {
    facts.no_connection = matches!(answer, Err(Failure::NoConnection));
}

/// Why the server did not do something with a project, as a sentence.
fn says(failure: &Failure) -> String {
    match failure {
        Failure::NoConnection => "RSpice could not reach the server.".to_owned(),
        Failure::SignedOut => "Your sign-in ended. Sign in again in the Account window.".to_owned(),
        Failure::NoPlan => "Your plan does not include saving in the cloud.".to_owned(),
        Failure::NotFound => "This is not in the cloud any more.".to_owned(),
        Failure::LastVersion => {
            "This is the newest version. It can only be deleted with the project.".to_owned()
        }
        Failure::NewerSave(newer) => {
            format!("{} saved this project in the meantime.", newer.computer)
        }
        Failure::Refused(why) => why.clone(),
        _ => "The server could not do it. Try again later.".to_owned(),
    }
}
