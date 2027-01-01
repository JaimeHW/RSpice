//! A project that goes to the cloud for the first time. Its file has to say so
//! first, and is saved for it as always. Nothing is in the cloud and nothing
//! is kept when that Save does not happen.

use std::path::Path;

use rspice_cloud_live::Uuid;
use rspice_project::cloud::CloudBinding;

use super::{EachSave, ToCloud, who};
use crate::services::saves::record::Record;
use crate::workbench::cloud::CloudFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::{Drain, ProjectFileAction};

/// The project in front, until its file says that it is in the cloud.
pub(super) struct First {
    cloud: CloudBinding,
    /// What the file said before.
    before: Option<CloudBinding>,
    name: String,
    each_save: EachSave,
    step: Step,
    /// Whether a Save is not over yet.
    pub(super) goes_on: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Another Save can still be on its way.
    Waits,
    Saves,
}

impl ToCloud {
    /// Whether the project in front waits for its file to say that it is
    /// `cloud`.
    pub(super) fn is_first(&self, cloud: CloudBinding) -> bool {
        (self.first.as_ref()).is_some_and(|first| first.cloud == cloud)
    }
}

pub(super) fn save_to_cloud(cx: &mut Cx<'_, CloudFeature>, name: String, each_save: EachSave) {
    let signed_in = (cx.own.account.server()).and_then(|server| server.signed_in());
    let Some(account) = signed_in.and_then(|person| person.account) else {
        return;
    };
    let before = cx.model.workspace.content.cloud;
    let is_there = before.is_some_and(|cloud| who(cx, cloud.account).is_some());
    let may_write =
        cx.platform.project_lifecycle.is_open() && !cx.model.safe_mode.project_read_only();
    if is_there || !may_write {
        return;
    }
    let cloud = CloudBinding {
        id: Uuid::new_v4(),
        account,
    };
    cx.own.saves.to_cloud.first = Some(First {
        cloud,
        before,
        name,
        each_save,
        step: Step::Waits,
        // The application says it in the next frame.
        goes_on: true,
    });
}

/// `file` says that it is `cloud`. When it does so for the first time, keep
/// what was chosen for it.
pub(super) fn take(cx: &mut Cx<'_, CloudFeature>, cloud: CloudBinding, file: &Path) {
    let saves = &mut cx.own.saves;
    if let Some(first) = (saves.to_cloud.first).take_if(|first| first.cloud == cloud) {
        let record = Record {
            each_save: first.each_save,
            ..Record::new(cloud.id, cloud.account, file.to_path_buf(), first.name)
        };
        if let Err(why) = saves.records.write(&record) {
            (cx.model).report_failure("Not saved in the cloud", format!("{why}."));
        }
    }
}

pub(super) fn poll(cx: &mut Cx<'_, CloudFeature>) {
    let first_save = &mut cx.own.saves.to_cloud.first;
    let content = &mut cx.model.workspace.content;
    let outbox = &mut cx.wb.outbox;
    let Some(first) = first_save else {
        return;
    };
    if first.goes_on || outbox.waits_at(Drain::AfterContribution) {
        return;
    }
    match first.step {
        Step::Waits => {
            first.step = Step::Saves;
            first.goes_on = true;
            content.set_cloud(Some(first.cloud));
            outbox.push(ProjectFileAction::Save);
        }
        // The person gave the Save up, or it failed and said why.
        Step::Saves => {
            if content.cloud == Some(first.cloud) {
                content.set_cloud(first.before);
            }
            *first_save = None;
        }
    }
}
