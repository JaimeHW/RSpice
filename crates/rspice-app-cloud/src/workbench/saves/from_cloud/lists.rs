//! The lists of what is in the cloud, and the changes that need no file.

use rspice_cloud_client::contract::{Project, ProjectVersion, StorageUse};
use rspice_cloud_live::Uuid;

use super::super::{Ask, Asked, AskedFor, CloudProject, Known, Versions};
use super::{note, says, signed_in};
use crate::services::server::{Answer, Failure, Server};
use crate::workbench::cloud::CloudFeature;
use crate::workbench::framework::feature::Cx;

/// The answers on their way.
#[derive(Default)]
pub(super) struct Lists {
    projects: Option<Answer<Result<Vec<Project>, Failure>>>,
    versions: Option<(Uuid, Answer<Result<Versions, Failure>>)>,
    storage: Option<Answer<Result<StorageUse, Failure>>>,
    change: Option<(AskedFor, Answer<Result<Changed, Failure>>)>,
    /// How many changes the records had when the files of the listed projects
    /// were looked up.
    records: Option<u64>,
}

/// What a change made of the lists.
enum Changed {
    Project(Project),
    ProjectGone(Uuid),
    /// The versions as they are now, when the server could still say it.
    VersionGone(Uuid, u32, Option<Versions>),
    /// It has a new newest version.
    Restored(Uuid),
}

/// The server, or a sentence that says why it is not asked.
fn server(cx: &Cx<'_, CloudFeature>) -> Result<Server, String> {
    (cx.own.account.server())
        .filter(|server| server.signed_in().is_some())
        .cloned()
        .ok_or_else(|| says(&Failure::SignedOut))
}

pub(super) fn read_projects(cx: &mut Cx<'_, CloudFeature>) {
    let server = server(cx);
    let saves = &mut cx.own.saves;
    let is_known = matches!(saves.facts.projects, Known::Is(_));
    match server {
        Ok(server) => {
            // A list that is there stays until the new one is here.
            if !is_known {
                saves.facts.projects = Known::Asking;
            }
            saves.from_cloud.lists.projects =
                Some(server.beside(async |server| server.projects().await));
            read_storage(saves, &server);
        }
        Err(why) => saves.facts.projects = Known::Failed(why),
    }
}

pub(super) fn read_versions(cx: &mut Cx<'_, CloudFeature>, project: Uuid) {
    let server = server(cx);
    let saves = &mut cx.own.saves;
    let is_known = is_listed(&saves.facts.versions, project);
    match server {
        Ok(server) => {
            if !is_known {
                saves.facts.versions = Known::Asking;
            }
            let answer = server.beside(async move |server| versions(&server, project).await);
            saves.from_cloud.lists.versions = Some((project, answer));
            read_storage(saves, &server);
        }
        Err(why) => saves.facts.versions = Known::Failed(why),
    }
}

fn read_storage(saves: &mut super::super::Saves, server: &Server) {
    saves.from_cloud.lists.storage = Some(server.beside(async |server| server.storage().await));
}

/// Read again what is listed of `project`.
pub(super) fn refresh(cx: &mut Cx<'_, CloudFeature>, project: Uuid) {
    if is_listed(&cx.own.saves.facts.versions, project) {
        read_versions(cx, project);
    }
    if matches!(cx.own.saves.facts.projects, Known::Is(_)) {
        read_projects(cx);
    }
}

/// A Save became `version` of `project`. A list has it at once, and the server
/// says what else is new in it.
pub(super) fn has_new_version(
    cx: &mut Cx<'_, CloudFeature>,
    project: Uuid,
    version: &ProjectVersion,
) {
    if let Known::Is(versions) = &mut cx.own.saves.facts.versions
        && versions.project.id == project
        && (versions.versions.first()).is_none_or(|newest| newest.number < version.number)
    {
        versions.versions.insert(0, version.clone());
    }
    // A window asks by itself when it opens.
    let windows = &cx.state.saves;
    if windows.versions || windows.open_from_cloud {
        refresh(cx, project);
    }
}

async fn versions(server: &Server, project: Uuid) -> Result<Versions, Failure> {
    let (project, versions) = server.versions(project).await?;
    Ok(Versions { project, versions })
}

fn is_listed(versions: &Known<Versions>, project: Uuid) -> bool {
    matches!(versions, Known::Is(versions) if versions.project.id == project)
}

pub(super) fn rename(cx: &mut Cx<'_, CloudFeature>, project: Uuid, name: String) {
    change(cx, AskedFor::Rename { project }, async move |server| {
        (server.rename_project(project, name.trim()).await).map(Changed::Project)
    });
}

pub(super) fn delete_project(cx: &mut Cx<'_, CloudFeature>, project: Uuid) {
    change(
        cx,
        AskedFor::DeleteProject { project },
        async move |server| {
            (server.delete_project(project).await).map(|()| Changed::ProjectGone(project))
        },
    );
}

pub(super) fn delete_version(cx: &mut Cx<'_, CloudFeature>, project: Uuid, number: u32) {
    let what = AskedFor::DeleteVersion { project, number };
    change(cx, what, async move |server| {
        server.delete_version(project, number).await?;
        let left = versions(&server, project).await.ok();
        Ok(Changed::VersionGone(project, number, left))
    });
}

/// Make the version `number` of a project that is not open the newest once more,
/// after the version `newest`.
pub(super) fn restore(cx: &mut Cx<'_, CloudFeature>, project: Uuid, number: u32, newest: u32) {
    let computer = cx.own.saves.facts.computer.clone();
    let what = AskedFor::GoBack { project, number };
    change(cx, what, async move |server| {
        let restored = server.restore_version(project, number, newest, &computer);
        restored.await.map(|_| Changed::Restored(project))
    });
}

/// Ask for one change, unless the last one is still on its way.
fn change<F>(
    cx: &mut Cx<'_, CloudFeature>,
    what: AskedFor,
    ask: impl FnOnce(Server) -> F + Send + 'static,
) where
    F: Future<Output = Result<Changed, Failure>> + 'static,
{
    if cx.own.saves.from_cloud.lists.change.is_some() {
        return;
    }
    let server = server(cx);
    let saves = &mut cx.own.saves;
    let mut asked = Asked { what, failed: None };
    match server {
        Ok(server) => saves.from_cloud.lists.change = Some((what, server.beside(ask))),
        Err(why) => asked.failed = Some(why),
    }
    saves.facts.asked = Some(asked);
}

pub(super) fn poll(cx: &mut Cx<'_, CloudFeature>) {
    let account = signed_in(cx);
    let saves = &mut cx.own.saves;
    let (facts, lists) = (&mut saves.facts, &mut saves.from_cloud.lists);
    if let Some(answer) = lists.storage.as_ref().and_then(Answer::take) {
        lists.storage = None;
        note(facts, &answer);
        if let Ok(storage) = answer {
            facts.storage = Some(storage);
        }
    }
    if let Some(answer) = lists.projects.as_ref().and_then(Answer::take) {
        lists.projects = None;
        note(facts, &answer);
        match answer {
            Ok(projects) => {
                let listed = projects.into_iter();
                facts.projects = Known::Is(
                    listed
                        .map(|project| CloudProject {
                            project,
                            file: None,
                        })
                        .collect(),
                );
                lists.records = None;
            }
            Err(_) if matches!(facts.projects, Known::Is(_)) => {}
            Err(failure) => facts.projects = Known::Failed(says(&failure)),
        }
    }
    if let Some((project, answer)) = &lists.versions
        && let Some(answer) = answer.take()
    {
        let is_known = is_listed(&facts.versions, *project);
        lists.versions = None;
        note(facts, &answer);
        match answer {
            Ok(versions) => facts.versions = Known::Is(versions),
            Err(Failure::NoConnection) if is_known => {}
            Err(failure) => facts.versions = Known::Failed(says(&failure)),
        }
    }
    if let Some((what, answer)) = &lists.change
        && let Some(answer) = answer.take()
    {
        let what = *what;
        lists.change = None;
        note(facts, &answer);
        let failed = match answer {
            Ok(changed) => {
                apply(cx, changed);
                None
            }
            Err(failure) => Some(says(&failure)),
        };
        // Something else can have been asked for in the meantime.
        let asked = &mut cx.own.saves.facts.asked;
        if asked.as_ref().is_some_and(|asked| asked.what == what) {
            *asked = failed.map(|why| Asked {
                what,
                failed: Some(why),
            });
        }
    }
    let saves = &mut cx.own.saves;
    let records = saves.records.changes();
    if saves.from_cloud.lists.records != Some(records)
        && let Known::Is(projects) = &mut saves.facts.projects
        && let Some(account) = account
    {
        saves.from_cloud.lists.records = Some(records);
        let here = saves.records.of_account(account);
        for listed in projects {
            listed.file = (here.iter())
                .find(|record| record.project == listed.project.id)
                .map(|record| record.file.display().to_string());
        }
    }
}

fn apply(cx: &mut Cx<'_, CloudFeature>, changed: Changed) {
    let account = signed_in(cx);
    let in_front = cx.model.workspace.content.cloud;
    let saves = &mut cx.own.saves;
    match changed {
        Changed::Project(project) => {
            if let Some(account) = account
                && let Some(mut record) = (saves.records.of_account(account).into_iter())
                    .find(|record| record.project == project.id)
            {
                record.name.clone_from(&project.name);
                let _ = saves.records.write(&record);
            }
            if let Known::Is(versions) = &mut saves.facts.versions
                && versions.project.id == project.id
            {
                versions.project.clone_from(&project);
            }
            if let Known::Is(projects) = &mut saves.facts.projects
                && let Some(listed) =
                    (projects.iter_mut()).find(|listed| listed.project.id == project.id)
            {
                listed.project = project;
            }
        }
        Changed::ProjectGone(project) => {
            if let Known::Is(projects) = &mut saves.facts.projects {
                projects.retain(|listed| listed.project.id != project);
            }
            if is_listed(&saves.facts.versions, project) {
                saves.facts.versions = Known::NotAsked;
            }
            if in_front.is_some_and(|cloud| cloud.id == project && Some(cloud.account) == account) {
                saves.ask(Ask::KeepOnlyHere);
            } else if let Some(account) = account
                && let Some(file) = saves.records.file_of(project, account)
            {
                saves.records.remove(&file);
            }
            if let Some(server) = cx.own.account.server() {
                read_storage(saves, server);
            }
        }
        Changed::Restored(project) => refresh(cx, project),
        Changed::VersionGone(project, number, left) => {
            if let Known::Is(versions) = &mut saves.facts.versions
                && versions.project.id == project
            {
                match left {
                    Some(left) => *versions = left,
                    None => {
                        (versions.versions).retain(|version| version.number != number);
                    }
                }
            }
            if let Some(server) = cx.own.account.server() {
                read_storage(saves, server);
            }
            if matches!(saves.facts.projects, Known::Is(_)) {
                read_projects(cx);
            }
        }
    }
}
