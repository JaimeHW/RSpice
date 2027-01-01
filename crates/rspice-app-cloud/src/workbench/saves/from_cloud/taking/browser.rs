//! Opening the projects that the browser keeps itself.

use std::path::{Path, PathBuf};

use rspice_app_services::services::recent_files::{
    BrowserRecent, BrowserStore, RecentFile, RecentKind,
};
use rspice_cloud_live::Uuid;

use super::{Goal, Placed, Step, Taking};
use crate::workbench::cloud::CloudFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::OpenCloudFile;
use crate::workbench::lifecycle::project_lifecycle::browser_keeps_project;

/// Find out whether the browser still has `file`, the one of `project`:
/// somebody can have cleared its storage.
pub(super) fn look_for(cx: &mut Cx<'_, CloudFeature>, project: Uuid, file: PathBuf) {
    let Some(server) = cx.own.account.server() else {
        return;
    };
    let id = id_of(&file);
    let answer = server.beside(async move |_| match id {
        Some(id) => browser_keeps_project(id).await,
        None => false,
    });
    let saves = &mut cx.own.saves;
    saves.from_cloud.taking = Some(Taking {
        project,
        name: saves.name_of(project),
        goal: Goal::Open,
        step: Step::Looks(file, answer),
        let_go: None,
        is_asked: false,
    });
}

/// Open the project that the browser has, or have it come from the cloud.
pub(super) fn looked(cx: &mut Cx<'_, CloudFeature>) {
    let saves = &mut cx.own.saves;
    let Some(taking) = &saves.from_cloud.taking else {
        return;
    };
    let Step::Looks(file, answer) = &taking.step else {
        return;
    };
    let Some(is_here) = answer.take() else {
        return;
    };
    let (project, file, name) = (taking.project, file.clone(), taking.name.clone());
    saves.from_cloud.taking = None;
    if is_here && let Some(file) = listed(cx, &file, &name) {
        cx.wb.outbox.push(OpenCloudFile(file));
    } else {
        cx.own.saves.records.remove(&file);
        super::open_new(cx, project, None);
    }
}

/// Have a project that was put in the browser's storage in the list of recent
/// projects. Returns what it is called there.
pub(super) fn list(cx: &mut Cx<'_, CloudFeature>, placed: &Placed) -> PathBuf {
    let Some(listed) = &placed.listed else {
        return placed.project.clone();
    };
    let file = listed.path();
    let entry = RecentFile {
        kind: RecentKind::Project,
        path: file.clone(),
        opened_at_unix_ms: 0,
        pinned: false,
        missing: false,
        project_name: listed.file_name.trim_end_matches(".rspiceproj").to_owned(),
    };
    (cx.platform).change_recent_files(move |recent_files| recent_files.insert(0, entry.clone()));
    file
}

/// What the project `file`, called `name`, is called in the list of recent
/// projects, whether it is there or not.
fn listed(cx: &Cx<'_, CloudFeature>, file: &Path, name: &str) -> Option<PathBuf> {
    let binding_id = id_of(file)?;
    let is_it = |recent: &BrowserRecent| recent.binding_id == binding_id;
    let known = (cx.platform.recent_files.iter())
        .filter_map(|recent| BrowserRecent::of(&recent.path))
        .find(is_it);
    let listed = known.unwrap_or_else(|| BrowserRecent {
        store: BrowserStore::Storage,
        binding_id,
        file_name: format!("{name}.rspiceproj"),
    });
    Some(listed.path())
}

fn id_of(file: &Path) -> Option<Uuid> {
    file.to_str()?.parse().ok()
}
