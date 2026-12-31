//! Frozen save candidates, publication admission and continuation authority.

use super::{BrowserOperationContext, ProjectLifecycle, ProjectLifecycleError};
use crate::ProjectFile;
use crate::persistence::browser::{BrowserBinding, BrowserWriteIntent};
use crate::persistence::{BrowserBindingBackend, BrowserBindingReceipt, serialized_project};
use rspice_vocabulary::product::{ContentDigest, TransactionId};
use std::path::PathBuf;

/// Serialized content captured before binding lookup or platform interaction.
pub struct StagedBrowserSave {
    transaction: TransactionId,
    context: BrowserOperationContext,
    candidate: ProjectFile,
    project_copy: bool,
    bytes: Vec<u8>,
    staged_digest: ContentDigest,
}

impl StagedBrowserSave {
    pub fn new(
        transaction: TransactionId,
        context: BrowserOperationContext,
        mut candidate: ProjectFile,
        project_copy: bool,
        suggested_name: &str,
    ) -> Result<Self, ProjectLifecycleError> {
        if project_copy {
            candidate.workspace.project = candidate
                .workspace
                .project
                .fork_copy_at(PathBuf::from(suggested_name));
        } else {
            candidate.workspace.project.path = None;
        }
        let (bytes, staged_digest) = serialized_project(&candidate)?;
        Ok(Self {
            transaction,
            context,
            candidate,
            project_copy,
            bytes,
            staged_digest,
        })
    }

    /// Resolve binding expectations only after serialization has succeeded.
    /// Platform capability discovery is needed only for a new binding.
    pub fn bind(
        self,
        existing: Option<&BrowserBinding>,
        fresh_backend: impl FnOnce() -> BrowserBindingBackend,
    ) -> Result<PreparedBrowserSave, ProjectLifecycleError> {
        let project_id = self.candidate.workspace.project.id().to_string();
        let intent = if let Some(binding) = existing {
            binding.prepare_write(project_id)?
        } else {
            BrowserWriteIntent::fresh(project_id, fresh_backend())
        };
        Ok(PreparedBrowserSave {
            staged: self,
            intent,
        })
    }
}

/// One frozen candidate paired with the exact expectations sent to storage.
pub struct PreparedBrowserSave {
    staged: StagedBrowserSave,
    intent: BrowserWriteIntent,
}

impl PreparedBrowserSave {
    pub fn transaction(&self) -> TransactionId {
        self.staged.transaction
    }
    pub fn context(&self) -> &BrowserOperationContext {
        &self.staged.context
    }
    pub fn candidate(&self) -> &ProjectFile {
        &self.staged.candidate
    }
    pub fn is_project_copy(&self) -> bool {
        self.staged.project_copy
    }
    pub fn intent(&self) -> &BrowserWriteIntent {
        &self.intent
    }
    pub fn take_bytes(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.staged.bytes)
    }

    /// The serialized project, as it will be written.
    pub fn bytes(&self) -> &[u8] {
        &self.staged.bytes
    }

    /// Saving retries segments that only the page held. Once the store confirms
    /// every segment of such a run, drop its temporary refusal from the frozen
    /// file as well as from the live run. A clipped run keeps its stop.
    pub fn acknowledge_stored_results(
        &mut self,
        kept: impl Fn(&str, rspice_results::store_reader::SegmentDigest) -> bool,
    ) -> Result<(), ProjectLifecycleError> {
        let runs = &self.staged.candidate.simulation_results.runs;
        let mut recovered = Vec::new();
        for (index, run) in runs.iter().enumerate() {
            if !run
                .results_storage_stop
                .as_ref()
                .is_some_and(|stop| stop.kept_nothing())
            {
                continue;
            }
            let segments = run.stored_segments();
            if !segments.is_empty()
                && segments
                    .iter()
                    .all(|segment| kept(&self.intent.project_id, segment.digest))
            {
                recovered.push(index);
            }
        }
        if recovered.is_empty() {
            return Ok(());
        }
        let mut candidate = self.staged.candidate.clone();
        for index in recovered {
            candidate.simulation_results.runs[index].results_storage_stop = None;
        }
        self.replace_candidate(candidate)
    }

    fn replace_candidate(&mut self, candidate: ProjectFile) -> Result<(), ProjectLifecycleError> {
        let (bytes, staged_digest) = serialized_project(&candidate)?;
        self.staged.candidate = candidate;
        self.staged.bytes = bytes;
        self.staged.staged_digest = staged_digest;
        Ok(())
    }

    /// Name a default-named project after `file_name`, the file the reader
    /// picked for its first save, as a desktop save names it after its path,
    /// and serialize it again: the file written holds the name, and the
    /// candidate adopted is the one written. `saved_in` is the file the
    /// project was saved in before. Returns the name it replaced; a copy, or
    /// a project given a name of its own, is written as it was staged.
    pub fn name_after_file(
        &mut self,
        saved_in: Option<&str>,
        file_name: &str,
    ) -> Result<Option<String>, ProjectLifecycleError> {
        if self.staged.project_copy {
            return Ok(None);
        }
        let mut candidate = self.staged.candidate.clone();
        let project = &mut candidate.workspace.project;
        let Some(before) = project.name_after_file(saved_in, file_name) else {
            return Ok(None);
        };
        self.replace_candidate(candidate)?;
        Ok(Some(before))
    }
}

pub struct BrowserSavePublication {
    pub receipt: BrowserBindingReceipt,
    pub display_name: String,
    pub durable: bool,
}

/// A verified canonical publication ready for adoption with its editor session.
pub struct BrowserCanonicalSave {
    pub candidate: ProjectFile,
    pub binding: BrowserBinding,
}

impl ProjectLifecycle {
    /// Return no canonical content for an independent copy. Release the host
    /// handle before cancelling a copy or refused publication. A stale result
    /// must leave any newer transaction intact; successful canonical adoption
    /// finishes the transaction after the host applies this returned content.
    pub fn complete_browser_save(
        &mut self,
        prepared: PreparedBrowserSave,
        project_id: &str,
        current_receipt: Option<&BrowserBindingReceipt>,
        publication: BrowserSavePublication,
        release_handle: impl FnOnce(),
    ) -> Result<Option<BrowserCanonicalSave>, ProjectLifecycleError> {
        let PreparedBrowserSave { staged, intent } = prepared;
        if !self.is_current_transaction(staged.transaction)
            || !self.browser_operation_context_is_current(
                &staged.context,
                project_id,
                current_receipt,
            )
        {
            release_handle();
            return Err(ProjectLifecycleError::TransactionInProgress);
        }
        if staged.project_copy {
            release_handle();
            self.cancel_transaction();
            return Ok(None);
        }
        let binding = match intent.accept_publication(
            staged.staged_digest,
            publication.receipt,
            publication.display_name,
            publication.durable,
        ) {
            Ok(binding) => binding,
            Err(error) => {
                release_handle();
                self.cancel_transaction();
                return Err(error);
            }
        };
        Ok(Some(BrowserCanonicalSave {
            candidate: staged.candidate,
            binding,
        }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveContinuationEvent {
    Saved(TransactionId),
    SavedWithNewerChanges(TransactionId),
    Cancelled(TransactionId),
    Conflict(TransactionId),
    Failed(TransactionId, String),
    PublishedButNotAdopted(TransactionId, String),
}

impl SaveContinuationEvent {
    pub fn transaction(&self) -> TransactionId {
        match self {
            Self::Saved(transaction)
            | Self::SavedWithNewerChanges(transaction)
            | Self::Cancelled(transaction)
            | Self::Conflict(transaction)
            | Self::Failed(transaction, _)
            | Self::PublishedButNotAdopted(transaction, _) => *transaction,
        }
    }

    pub fn authorizes_destructive_action(&self) -> bool {
        matches!(self, Self::Saved(_))
    }

    pub fn needs_another_save(&self) -> bool {
        matches!(self, Self::SavedWithNewerChanges(_))
    }

    pub fn failure_message(&self) -> Option<&str> {
        match self {
            Self::Cancelled(_) => Some("The save was cancelled."),
            Self::Conflict(_) => {
                Some("The project file changed outside RSpice; reopen it or save a project copy.")
            }
            Self::Failed(_, message) | Self::PublishedButNotAdopted(_, message) => Some(message),
            Self::Saved(_) | Self::SavedWithNewerChanges(_) => None,
        }
    }
}

#[cfg(test)]
mod tests;
