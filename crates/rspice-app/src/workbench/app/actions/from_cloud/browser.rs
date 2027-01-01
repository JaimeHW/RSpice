//! In the browser another version takes the place of the open project in
//! steps, as each waits for the browser's storage: the saved version becomes a
//! checkpoint, the new one is written and read, and then it opens. When it
//! does not open, the saved version comes back.

use std::cell::RefCell;
use std::rc::Rc;

use rspice_app_cloud::workbench::cloud::CloudFeature;
use rspice_app_cloud::workbench::saves::{Coming, Taken};
use rspice_app_services::io::ProjectSnapshot;
use rspice_app_services::workbench::browser::file_import::request_browser_import_repaint;
use rspice_app_services::workbench::lifecycle::project_checkpoint;
use rspice_app_services::workbench::lifecycle::project_lifecycle::{
    self, PersistenceBinding, ReplacedBrowserProject, working_stamp,
};
use rspice_app_state::product::TransactionId;

use super::InFront;
use crate::workbench::app::RSpiceApp;
use crate::workbench::features;

/// Another version on its way to the place of the open project.
pub(crate) struct CloudVersion {
    transaction: TransactionId,
    in_front: InFront,
    step: Step,
}

enum Step {
    /// The version is written and read.
    Comes(Slot<Result<(Taken, ProjectSnapshot), Undone>>),
    /// It did not open, and the version before comes back.
    GoesBack(Slot<Undone>),
}

/// The version before is back.
struct Undone {
    why: String,
    /// The open project's file, when it was written.
    file: Option<PersistenceBinding>,
}

impl From<String> for Undone {
    fn from(why: String) -> Self {
        Self { why, file: None }
    }
}

/// What a step ends with, once it ends.
type Slot<T> = Rc<RefCell<Option<T>>>;

/// Do `step` between the page's frames.
fn start<T: 'static>(step: impl Future<Output = T> + 'static) -> Slot<T> {
    let slot = Slot::<T>::default();
    let end = Rc::clone(&slot);
    wasm_bindgen_futures::spawn_local(async move {
        let result = step.await;
        *end.borrow_mut() = Some(result);
        request_browser_import_repaint();
    });
    slot
}

impl RSpiceApp {
    /// Go on with the version that takes the place of the open project, and
    /// put it there once it is here.
    pub(crate) fn take_cloud_version(&mut self) {
        let stamp = working_stamp(&self.state);
        let Some(coming) = CloudFeature::go_over(&mut features::cx(self), stamp) else {
            return;
        };
        match self.start_cloud_version(coming) {
            Ok(version) => self.cloud_version = Some(version),
            Err(why) => CloudFeature::went_over(&mut features::cx(self), Err(why)),
        }
    }

    fn start_cloud_version(&mut self, coming: Coming) -> Result<CloudVersion, String> {
        let stays = |error: &dyn std::fmt::Display| format!("The project stays open: {error}.");
        let lifecycle = &self.state.platform.project_lifecycle;
        let open = (lifecycle.binding().cloned()).ok_or("The project is not saved here.")?;
        let saved = (lifecycle.accepted_snapshot()).map_err(|error| stays(&error))?;
        let kept = project_checkpoint::before_replacing(&self.state.model, &saved);
        let transaction = project_lifecycle::begin_project_replacement(&mut self.state)
            .map_err(|error| stays(&error))?;
        let step = async move {
            kept.await?;
            let mut taken = coming.place(open).await?;
            let Some(replaced) = taken.replaced() else {
                return Err("The project is not open any more.".to_owned().into());
            };
            match replaced.read().await {
                Ok(project) => Ok((taken, project)),
                Err(why) => {
                    let why = format!("This version could not be opened: {why}.");
                    Err(go_back(taken.into_replaced(), why).await)
                }
            }
        };
        Ok(CloudVersion {
            transaction,
            in_front: InFront::of(&self.state),
            step: Step::Comes(start(step)),
        })
    }

    /// Open the version that is written, or say why it did not come.
    pub(super) fn follow_cloud_version(&mut self) {
        let Some(version) = &self.cloud_version else {
            return;
        };
        let end = match &version.step {
            Step::Comes(slot) => slot.borrow_mut().take(),
            Step::GoesBack(slot) => slot.borrow_mut().take().map(Err),
        };
        let (Some(end), Some(version)) = (end, self.cloud_version.take()) else {
            return;
        };
        match end {
            Ok((taken, project)) => self.open_cloud_version(version, taken, project),
            Err(undone) => {
                let platform = &mut self.state.platform;
                project_lifecycle::cancel_transaction_if(platform, version.transaction);
                if let Some(file) = undone.file {
                    project_lifecycle::follow_restored_browser_project(platform, file);
                }
                CloudFeature::went_over(&mut features::cx(self), Err(undone.why));
            }
        }
    }

    fn open_cloud_version(
        &mut self,
        version: CloudVersion,
        mut taken: Taken,
        project: ProjectSnapshot,
    ) {
        let Some(binding) = taken.replaced().map(|replaced| replaced.binding.clone()) else {
            return;
        };
        let elsewhere = &mut self.state.platform.results_elsewhere;
        elsewhere.extend(taken.missing_results().iter().cloned());
        let opened = (self.state).open_browser_version(project, binding, version.transaction);
        if opened {
            version.in_front.show(self);
            CloudFeature::went_over(&mut features::cx(self), Ok(taken));
            return;
        }
        let why = "This version could not be opened.".to_owned();
        self.cloud_version = Some(CloudVersion {
            step: Step::GoesBack(start(go_back(taken.into_replaced(), why))),
            ..version
        });
    }
}

/// Bring the version before back, after what `why` says.
async fn go_back(replaced: Option<ReplacedBrowserProject>, why: String) -> Undone {
    let Some(replaced) = replaced else {
        return why.into();
    };
    match replaced.put_back().await {
        Ok(file) => Undone {
            why,
            file: Some(file),
        },
        Err(left) => Undone {
            why: format!("{why} {left} The version before is a checkpoint of this project."),
            file: None,
        },
    }
}
