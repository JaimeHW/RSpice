//! The desktop's existing Save All continuation, extended through the
//! project file. The authoritative transaction outlives worker publication.
use super::*;
use project_lifecycle::{CanonicalSave, PublishedSave, WorkingStamp};
use rspice_app_code::workbench::documents::deck_files::{FileCancellation, FileJob};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub(crate) struct PendingProjectSave {
    id: TransactionId,
    project: rspice_app_state::product::ProjectId,
    epoch: u64,
    generation: u64,
    path: PathBuf,
    name: String,
    stamp: WorkingStamp,
    job: FileJob<Result<Option<Box<PublishedSave>>, ProjectLifecycleError>>,
    // Let a test await this worker's publication without consuming the
    // answer that the next frame must still check against its session.
    #[cfg(test)]
    pub(crate) publication: std::sync::mpsc::Receiver<bool>,
}

impl PendingProjectSave {
    pub(super) fn cancel(&self) {
        self.job.cancel();
    }
}

impl Drop for PendingProjectSave {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl AppState {
    /// Write the project to its own file at `path` on a thread of its own,
    /// under the transaction `held` when the save has one already. `None`
    /// for a project that is saved on the frame.
    pub(super) fn start_project_save(
        &mut self,
        path: &Path,
        over: Option<&SavedVersion>,
        held: Option<TransactionId>,
    ) -> Option<SaveRequestOutcome> {
        let task = match CanonicalSave::capture(self, path, over) {
            Ok(task) => task?,
            Err(error) => {
                let message = error.to_string();
                save_error(self, error, "Project save failed");
                return Some(SaveRequestOutcome::Failed(message));
            }
        };
        let begun = held.map_or_else(
            || self.platform.project_lifecycle.authority.begin_save(),
            Ok,
        );
        let id = match begun {
            Ok(id) => id,
            Err(error) => {
                let message = error.to_string();
                save_error(self, error, "Project save failed");
                return Some(SaveRequestOutcome::Failed(message));
            }
        };
        let stamp = project_lifecycle::working_stamp(self);
        #[cfg(test)]
        let (notify, publication) = std::sync::mpsc::channel();
        let job = match FileJob::start(move |cancel: FileCancellation| {
            let published = task.publish(|| cancel.check().is_err());
            #[cfg(test)]
            let _ = notify.send(matches!(&published, Ok(Some(_))));
            Ok(published.map(|result| result.map(Box::new)))
        }) {
            Ok(job) => job,
            Err(why) => {
                let why = why.text(self.workbench.messages());
                project_lifecycle::cancel_transaction_if(&mut self.platform, id);
                self.model.report_failure_about(
                    NoticeSubject::ProjectSave,
                    "Project save failed",
                    why.clone(),
                );
                return Some(SaveRequestOutcome::Failed(why));
            }
        };
        self.shell.project_save = Some(std::rc::Rc::new(PendingProjectSave {
            id,
            project: self.model.workspace.content.project.id(),
            epoch: self.platform.project_lifecycle.authority.epoch(),
            generation: project_lifecycle::accepted_generation(&self.platform),
            path: path.to_owned(),
            name: self.model.workspace.content.project.name().to_owned(),
            stamp,
            job,
            #[cfg(test)]
            publication,
        }));
        Some(SaveRequestOutcome::CanonicalPending(id))
    }

    pub(super) fn poll_project_save(&mut self) -> Option<SaveContinuationEvent> {
        let pending = self.shell.project_save.as_ref()?;
        let current = self
            .platform
            .project_lifecycle
            .authority
            .is_current_transaction(pending.id)
            && self.model.workspace.content.project.id() == pending.project
            && self.platform.project_lifecycle.authority.epoch() == pending.epoch
            && project_lifecycle::accepted_generation(&self.platform) == pending.generation
            && self.platform.project_lifecycle.canonical_native_path() == Some(&pending.path);
        if !current {
            pending.cancel();
        }
        let answer = pending.job.poll()?;
        let pending = self.shell.project_save.take()?;
        let id = pending.id;
        project_lifecycle::cancel_transaction_if(&mut self.platform, id);
        if !current {
            return Some(SaveContinuationEvent::Cancelled(id));
        }
        let cancelled = pending.job.cancelled();
        let published = match answer {
            Err(_) if cancelled => return Some(SaveContinuationEvent::Cancelled(id)),
            Err(why) => {
                let why = why.text(self.workbench.messages());
                self.model.report_failure_about(
                    NoticeSubject::ProjectSave,
                    "Project save failed",
                    why.clone(),
                );
                return Some(SaveContinuationEvent::Failed(id, why));
            }
            Ok(Ok(None)) => return Some(SaveContinuationEvent::Cancelled(id)),
            Ok(Ok(Some(written))) => Ok(written),
            Ok(Err(error)) => Err(error),
        };

        // New edits can exist even before the inspector writes them into
        // the model. They must never authorize a destructive continuation.
        // Text a field refused when the save began is named by itself.
        let typed = self.workbench.inline_edit.is_open();
        let mut newer = (typed && self.shell.left_out.is_none()) || self.external_work();
        let result = published.map(|written| {
            newer |= written.adopt(self, &pending.stamp);
        });
        let label = if newer {
            "Saved project. Newer edits remain unsaved.".to_owned()
        } else {
            project_workflow::saved_prompt(&pending.name, &pending.name)
        };
        Some(
            match project_workflow::report_native_save(
                save_parts(self),
                &pending.path,
                DestinationAuthority::Canonical,
                label,
                // A project with libraries in folders of their own is not
                // saved here, so no library file is left unwritten.
                result.map(|()| Vec::new()),
            ) {
                Ok(()) if newer || typed => SaveContinuationEvent::SavedWithNewerChanges(id),
                Ok(()) if cancelled => SaveContinuationEvent::Cancelled(id),
                Ok(()) => SaveContinuationEvent::Saved(id),
                Err(why) => SaveContinuationEvent::Failed(id, why),
            },
        )
    }
}
