//! A project that goes to the cloud for the first time. Its file has to say so
//! first, and is saved for it as always. What it reads from other folders is
//! copied before, if the person wants it. Nothing is in the cloud and nothing
//! is kept when one of these does not happen.

use std::path::Path;

use rspice_cloud_live::Uuid;
use rspice_project::cloud::CloudBinding;

use super::super::{Asked, AskedFor, OtherFiles};
use super::copying::Copies;
use super::{EachSave, ToCloud, lifecycle_view, source, who};
use crate::services::saves::record::Record;
use crate::workbench::cloud::CloudFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::{Drain, ProjectFileAction};
use crate::workbench::lifecycle::project_lifecycle;

/// The project in front, until its file says that it is in the cloud.
pub(super) struct First {
    cloud: CloudBinding,
    /// What the file said before.
    before: Option<CloudBinding>,
    name: String,
    each_save: EachSave,
    other_files: Option<OtherFiles>,
    step: Step,
    /// Whether a Save is not over yet.
    pub(super) goes_on: bool,
}

enum Step {
    /// Another Save can still be on its way.
    Waits,
    /// The file is saved first, because what it names is what is copied. This
    /// many Saves went before.
    SavesBefore(u64),
    Copies(Copies),
    /// The project names them, if there were any.
    Copied,
    Saves,
}

impl ToCloud {
    /// Whether the project in front waits for its file to say that it is
    /// `cloud`.
    pub(super) fn is_first(&self, cloud: CloudBinding) -> bool {
        (self.first.as_ref()).is_some_and(|first| first.cloud == cloud)
    }
}

pub(super) fn save_to_cloud(
    cx: &mut Cx<'_, CloudFeature>,
    name: String,
    each_save: EachSave,
    other_files: Option<OtherFiles>,
) {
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
    if other_files == Some(OtherFiles::Copy) {
        cx.own.saves.facts.asked = Some(Asked {
            what: AskedFor::Copies,
            failed: None,
        });
    }
    cx.own.saves.to_cloud.first = Some(First {
        cloud,
        before,
        name,
        each_save,
        other_files,
        step: Step::Waits,
        // The application says it in the next frame.
        goes_on: true,
    });
}

/// The person does not wait for the copies any more.
pub(super) fn forget(to_cloud: &mut ToCloud) {
    (to_cloud.first).take_if(|first| {
        first.other_files == Some(OtherFiles::Copy) && !matches!(first.step, Step::Saves)
    });
}

/// `file` says that it is `cloud`. When it does so for the first time, keep
/// what was chosen for it.
pub(super) fn take(cx: &mut Cx<'_, CloudFeature>, cloud: CloudBinding, file: &Path) {
    let saves = &mut cx.own.saves;
    if let Some(first) = (saves.to_cloud.first).take_if(|first| first.cloud == cloud) {
        let record = Record {
            each_save: first.each_save,
            other_files: first.other_files,
            ..Record::new(cloud.id, cloud.account, file.to_path_buf(), first.name)
        };
        if let Err(why) = saves.records.write(&record) {
            (cx.model).report_failure("Not saved in the cloud", format!("{why}."));
        }
    }
}

pub(super) fn poll(cx: &mut Cx<'_, CloudFeature>) {
    if let Some(first) = cx.own.saves.to_cloud.first.take() {
        cx.own.saves.to_cloud.first = go_on(cx, first);
    }
}

/// Whether the file is not what the project is now.
fn has_changes(cx: &Cx<'_, CloudFeature>) -> bool {
    cx.platform.project_lifecycle.binding().is_none()
        || project_lifecycle::has_unsaved_changes_fresh(&lifecycle_view(cx))
}

/// Returns what is still to be waited for.
fn go_on(cx: &mut Cx<'_, CloudFeature>, mut first: First) -> Option<First> {
    if first.goes_on || cx.wb.outbox.waits_at(Drain::AfterContribution) {
        return Some(first);
    }
    let saves = project_lifecycle::accepted_generation(cx.platform);
    let ready = match &first.step {
        Step::Waits if first.other_files != Some(OtherFiles::Copy) => Ok(()),
        Step::Waits if has_changes(cx) => {
            first.step = Step::SavesBefore(saves);
            first.goes_on = true;
            cx.wb.outbox.push(ProjectFileAction::Save);
            return Some(first);
        }
        Step::SavesBefore(before) if *before == saves => {
            Err("The project was not saved on this computer.".to_owned())
        }
        Step::Waits | Step::SavesBefore(_) => {
            let source =
                (cx.platform.project_lifecycle.binding()).map(|binding| source(cx, binding));
            let (server, source) = cx.own.account.server().zip(source)?;
            first.step = Step::Copies(Copies::start(server, source));
            return Some(first);
        }
        Step::Copies(copies) if !copies.is_in_front(cx) => return None,
        Step::Copies(copies) => match copies.take_up(cx) {
            Some(Ok(_)) => {
                first.step = Step::Copied;
                return Some(first);
            }
            Some(Err(why)) => Err(why),
            None => return Some(first),
        },
        // What is open of it goes by the copies, too.
        Step::Copied => Ok(()),
        // The person gave the Save up, or it failed and said why.
        Step::Saves => {
            let content = &mut cx.model.workspace.content;
            if content.cloud == Some(first.cloud) {
                content.set_cloud(first.before);
            }
            return None;
        }
    };
    let asked = &mut cx.own.saves.facts.asked;
    if let Err(why) = ready {
        *asked = Some(Asked {
            what: AskedFor::Copies,
            failed: Some(why),
        });
        return None;
    }
    asked.take_if(|asked| asked.what == AskedFor::Copies);
    first.step = Step::Saves;
    first.goes_on = true;
    (cx.model.workspace.content).set_cloud(Some(first.cloud));
    cx.wb.outbox.push(ProjectFileAction::Save);
    Some(first)
}
