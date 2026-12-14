//! Project incarnation, accepted-generation and single-operation authority.

mod dirty;
mod save;
pub use dirty::{DirtyBaseline, DirtyComparison};
pub use save::{
    BrowserCanonicalSave, BrowserSavePublication, PreparedBrowserSave, SaveContinuationEvent,
    StagedBrowserSave,
};

use crate::persistence::BrowserBindingReceipt;
use crate::{
    AcceptedProject, ProjectFile,
    registry::{DocumentRegistry, ProjectDocumentId, ResultFingerprintCache, ViewRevision},
};

use rspice_vocabulary::product::{ContentDigest, TransactionId};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveScope {
    ActiveDocument,
    AllDocuments,
    /// The result history alone, written as it changes over a project
    /// already saved: no design document, no checkpoint of the version it
    /// replaces.
    Results,
}

#[derive(Debug, thiserror::Error)]
pub enum ProjectLifecycleError {
    #[error("no project is open")]
    NoProject,
    /// The project is open read-only: safe mode opened it so, or this window
    /// cannot or should not write its file. The text says which.
    #[error("{0}")]
    ReadOnly(String),
    #[error(
        "a simulation is running; stop it before replacing the project's tests, models or results"
    )]
    ActiveRun,
    #[error("the active document has no saved version to revert to")]
    NoAcceptedBaseline,
    #[error("the active document cannot be closed: it is the only design document open")]
    LastPresentedDocument,
    #[error(
        "the project changed while the file picker was open; the replacement was cancelled to preserve newer edits"
    )]
    ReplacementChanged,
    #[error("the project is already being opened, saved or closed")]
    TransactionInProgress,
    #[cfg(not(target_arch = "wasm32"))]
    #[error(
        "the project file could not be read at startup ({0}); use Save as project copy to keep this work"
    )]
    UnreadableCanonical(String),
    #[cfg(not(target_arch = "wasm32"))]
    #[error(
        "a project copy cannot replace the open project's own file; choose a different destination"
    )]
    CopyDestinationIsCanonical,
    /// The open project's file is gone from where this window opened or last saved it: it was
    /// renamed, moved or deleted outside RSpice. A save writes nothing there.
    #[cfg(not(target_arch = "wasm32"))]
    #[error(
        "the project file {} is no longer there: it was renamed, moved or deleted outside RSpice. Nothing was saved; Save As keeps this work, or open the project from where it is now",
        .0.display()
    )]
    FileGone(std::path::PathBuf),
    /// The file a save would replace is marked read-only, as the reader may mark it while the
    /// project is open. A save never writes over it. Named by the file's name, so the reason
    /// is not lost behind a long folder path where the text is cut short.
    #[cfg(not(target_arch = "wasm32"))]
    #[error(
        "\u{201c}{}\u{201d} is marked read-only. Nothing was saved; Save As keeps this work in another file",
        file_name(.0)
    )]
    FileReadOnly(std::path::PathBuf),
    #[error(
        "the browser is still reconnecting this project to its saved copy; wait for it to finish before saving"
    )]
    BrowserBindingRestorePending,
    #[error(
        "the project's file changed since it was opened here; keep the work here with Save as, or reopen the file to take its changes"
    )]
    BrowserExternalChange,
    #[error(
        "the active document or the saved project changed while the revert review was open; nothing was reverted"
    )]
    RevertReviewStale,
    #[error("project state is invalid: {0}")]
    InvalidState(String),
    /// A library kept in a folder of its own could not be written, so the
    /// project file was not either. The text names each file.
    #[error("{0}")]
    LibraryFiles(String),
    /// A Verilog-A file kept on disk could not be written, or changed on
    /// disk since it was read, so the project file was not written either.
    /// The text names each file.
    #[error("{0}")]
    SourceFiles(String),
    #[error(transparent)]
    Persistence(#[from] crate::persistence::PersistenceError),
}

/// The name of the file at `path`, or the whole path when it has none.
#[cfg(not(target_arch = "wasm32"))]
fn file_name(path: &std::path::Path) -> std::borrow::Cow<'_, str> {
    path.file_name()
        .map_or_else(|| path.to_string_lossy(), std::ffi::OsStr::to_string_lossy)
}

impl ProjectLifecycleError {
    /// The technical cause behind the message, for the log.
    pub fn cause(&self) -> Option<&str> {
        match self {
            Self::Persistence(error) => error.cause(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserOperationContext {
    epoch: u64,
    operation_generation: u64,
    project_id: String,
    binding_receipt: Option<BrowserBindingReceipt>,
    accepted_generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevertReviewToken {
    document: ProjectDocumentId,
    accepted_generation: u64,
}

impl RevertReviewToken {
    pub fn document(&self) -> &ProjectDocumentId {
        &self.document
    }

    pub fn document_label(&self) -> String {
        self.document.label()
    }
}

#[derive(Debug, Clone)]
struct LifecycleTransaction {
    id: TransactionId,
    // Only replacement transactions carry a content guard. Save transactions
    // cannot authorize replacement, even if their ID is supplied to validation.
    replacement_guard: Option<ContentDigest>,
}

#[derive(Debug, Clone)]
pub struct ProjectLifecycle {
    // Incarnation changes invalidate callbacks across New and Close.
    epoch: u64,
    project_open: bool,
    transaction: Option<LifecycleTransaction>,
    accepted_generation: u64,
    accepted: Option<Arc<AcceptedProject>>,
    /// What a project never saved started from: until its first save,
    /// content that still equals this has nothing a save would keep.
    pristine: Option<ContentDigest>,
    /// The views the project never saved started with, by identity and
    /// revision, while `pristine` is known.
    pristine_views: Vec<ViewRevision>,
    registry: DocumentRegistry,
    result_fingerprints: ResultFingerprintCache,
    browser_operation_generation: u64,
    browser_restore_pending: bool,
    browser_promotion_pending: bool,
}

impl Default for ProjectLifecycle {
    fn default() -> Self {
        Self {
            epoch: 1,
            project_open: true,
            transaction: None,
            accepted_generation: 0,
            accepted: None,
            pristine: None,
            pristine_views: Vec::new(),
            registry: DocumentRegistry::default(),
            result_fingerprints: ResultFingerprintCache::default(),
            browser_operation_generation: 1,
            browser_restore_pending: false,
            browser_promotion_pending: false,
        }
    }
}

impl ProjectLifecycle {
    pub const fn epoch(&self) -> u64 {
        self.epoch
    }
    pub const fn is_open(&self) -> bool {
        self.project_open
    }
    pub const fn accepted_generation(&self) -> u64 {
        self.accepted_generation
    }

    pub fn open_session(&mut self) {
        self.project_open = true;
    }

    pub fn require_open_project(&self) -> Result<(), ProjectLifecycleError> {
        self.project_open
            .then_some(())
            .ok_or(ProjectLifecycleError::NoProject)
    }

    pub fn reset_for_new_project(&mut self) {
        let next_epoch = self.epoch.wrapping_add(1).max(1);
        *self = Self {
            epoch: next_epoch,
            ..Self::default()
        };
    }

    pub fn close_project(&mut self) {
        self.reset_for_new_project();
        self.project_open = false;
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn restore_accepted_content(&mut self, baseline: ProjectFile) {
        self.accept_content(baseline);
        self.accepted_generation = 1;
    }

    /// Install one immutable baseline and advance its review/callback identity
    /// together. Lifecycle clones share that content and its cached fingerprints.
    pub fn accept_content(&mut self, baseline: ProjectFile) {
        self.pristine = None;
        self.pristine_views = Vec::new();
        self.accepted = Some(Arc::new(AcceptedProject::new(baseline)));
        self.accepted_generation = self.accepted_generation.wrapping_add(1).max(1);
    }

    /// Install the baseline the results' own write published: the accepted
    /// project with its result history taken from the working one. Its
    /// identity for reviews and receipts stands, since no document the
    /// reader saves moved.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn accept_results_content(&mut self, baseline: ProjectFile) {
        self.accepted = Some(Arc::new(AcceptedProject::new(baseline)));
    }

    pub fn accepted(&self) -> Option<&AcceptedProject> {
        self.accepted.as_deref()
    }

    /// Remember `content` as what this never-saved project started from, so
    /// that New project, Close project or Exit over it, untouched, asks
    /// nothing. A project with an accepted baseline compares with that.
    pub fn mark_pristine(&mut self, content: &ProjectFile) {
        self.pristine = self
            .working_fingerprints(content)
            .ok()
            .map(|fingerprints| fingerprints.saved_content_digest());
        self.pristine_views = crate::registry::view_revisions(&content.workspace);
    }

    /// The views the never-saved project started with, by identity and
    /// revision, while it is compared with what it started from: `None`
    /// once it has an accepted baseline, or when what it started from is not
    /// known.
    pub fn pristine_views(&self) -> Option<&[ViewRevision]> {
        (self.accepted.is_none() && self.pristine.is_some()).then_some(&self.pristine_views[..])
    }

    /// A first canonical save requires the complete working set. A platform
    /// binding alone cannot supply the accepted content for a document overlay.
    /// The results' own write never widens: it writes over a saved project or
    /// not at all.
    pub fn effective_save_scope(&self, requested: SaveScope, has_binding: bool) -> SaveScope {
        if requested != SaveScope::Results && (self.accepted.is_none() || !has_binding) {
            SaveScope::AllDocuments
        } else {
            requested
        }
    }

    pub fn operation_in_progress(&self) -> bool {
        self.transaction.is_some() || self.browser_binding_pending()
    }

    /// Check before the application captures working content; beginning the
    /// transaction rechecks the same authority after capture.
    pub fn ensure_replacement_available(&self) -> Result<(), ProjectLifecycleError> {
        if self.operation_in_progress() {
            return Err(ProjectLifecycleError::TransactionInProgress);
        }
        Ok(())
    }

    pub fn begin_replacement(
        &mut self,
        content: ContentDigest,
    ) -> Result<TransactionId, ProjectLifecycleError> {
        self.ensure_replacement_available()?;
        let id = TransactionId::new();
        self.transaction = Some(LifecycleTransaction {
            id,
            replacement_guard: Some(content),
        });
        Ok(id)
    }

    /// Capture content only after the exact replacement transaction is found.
    pub fn validate_replacement(
        &self,
        id: TransactionId,
        current_content: impl FnOnce() -> Result<ContentDigest, ProjectLifecycleError>,
    ) -> Result<(), ProjectLifecycleError> {
        let transaction = self
            .transaction
            .as_ref()
            .filter(|transaction| transaction.id == id)
            .ok_or(ProjectLifecycleError::ReplacementChanged)?;
        let expected = transaction
            .replacement_guard
            .ok_or(ProjectLifecycleError::ReplacementChanged)?;
        let actual = current_content()?;
        if actual != expected {
            return Err(ProjectLifecycleError::ReplacementChanged);
        }
        Ok(())
    }

    pub fn begin_save(&mut self) -> Result<TransactionId, ProjectLifecycleError> {
        self.require_browser_binding_ready()?;
        if self.transaction.is_some() {
            return Err(ProjectLifecycleError::TransactionInProgress);
        }
        let id = TransactionId::new();
        self.transaction = Some(LifecycleTransaction {
            id,
            replacement_guard: None,
        });
        Ok(id)
    }

    pub fn cancel_transaction(&mut self) {
        self.transaction = None;
    }

    pub fn is_current_transaction(&self, id: TransactionId) -> bool {
        self.transaction
            .as_ref()
            .is_some_and(|transaction| transaction.id == id)
    }

    pub fn cancel_transaction_if(&mut self, id: TransactionId) -> bool {
        if self.is_current_transaction(id) {
            self.transaction = None;
            true
        } else {
            false
        }
    }

    pub fn prepare_revert(
        &self,
        document: ProjectDocumentId,
    ) -> Result<RevertReviewToken, ProjectLifecycleError> {
        self.require_open_project()?;
        self.accepted()
            .ok_or(ProjectLifecycleError::NoAcceptedBaseline)?;
        Ok(RevertReviewToken {
            document,
            accepted_generation: self.accepted_generation,
        })
    }

    pub fn validate_revert(
        &self,
        token: &RevertReviewToken,
        active_document: &ProjectDocumentId,
    ) -> Result<(), ProjectLifecycleError> {
        self.require_open_project()?;
        if *active_document != token.document
            || self.accepted_generation != token.accepted_generation
        {
            return Err(ProjectLifecycleError::RevertReviewStale);
        }
        Ok(())
    }

    fn browser_binding_pending(&self) -> bool {
        self.browser_restore_pending || self.browser_promotion_pending
    }

    pub fn require_browser_binding_ready(&self) -> Result<(), ProjectLifecycleError> {
        if self.browser_binding_pending() {
            return Err(ProjectLifecycleError::BrowserBindingRestorePending);
        }
        Ok(())
    }

    pub fn begin_browser_restore(&mut self) {
        self.browser_restore_pending = true;
    }

    pub fn finish_browser_restore(&mut self) {
        self.browser_restore_pending = false;
    }

    pub fn finish_browser_promotion(&mut self) {
        self.browser_promotion_pending = false;
    }

    pub fn clear_browser_pending(&mut self) {
        self.browser_restore_pending = false;
        self.browser_promotion_pending = false;
    }

    pub fn browser_operation_context(
        &self,
        project_id: &str,
        receipt: Option<&BrowserBindingReceipt>,
    ) -> BrowserOperationContext {
        BrowserOperationContext {
            epoch: self.epoch,
            operation_generation: self.browser_operation_generation,
            project_id: project_id.to_owned(),
            binding_receipt: receipt.cloned(),
            accepted_generation: self.accepted_generation,
        }
    }

    pub fn browser_operation_context_is_current(
        &self,
        context: &BrowserOperationContext,
        project_id: &str,
        receipt: Option<&BrowserBindingReceipt>,
    ) -> bool {
        operation_context_matches(
            context,
            self.epoch,
            self.browser_operation_generation,
            project_id,
            receipt,
            self.accepted_generation,
        )
    }

    pub fn begin_browser_promotion(&mut self) {
        self.browser_promotion_pending = true;
    }

    /// None means idle; Some reports whether a pending restore was cancelled.
    /// Every cancellation invalidates promises the platform cannot abort.
    pub fn cancel_browser_operation(&mut self) -> Option<bool> {
        let restore_was_pending = self.browser_restore_pending;
        if !self.operation_in_progress() {
            return None;
        }
        self.transaction = None;
        self.clear_browser_pending();
        self.browser_operation_generation =
            self.browser_operation_generation.wrapping_add(1).max(1);
        Some(restore_was_pending)
    }
}

fn operation_context_matches(
    context: &BrowserOperationContext,
    epoch: u64,
    operation_generation: u64,
    project_id: &str,
    receipt: Option<&BrowserBindingReceipt>,
    accepted_generation: u64,
) -> bool {
    context.epoch == epoch
        && context.operation_generation == operation_generation
        && context.project_id == project_id
        && context.binding_receipt.as_ref() == receipt
        && context.accepted_generation == accepted_generation
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistence;
    #[test]
    fn browser_completion_context_rejects_every_authority_change() {
        let digest = persistence::digest_bytes(b"accepted browser bytes");
        let receipt = BrowserBindingReceipt {
            binding_id: uuid::Uuid::from_u128(0xf20c_f308_17a1_4fc4_8b0d_8f09_eab7_35c2),
            project_id: "logical-project".to_owned(),
            accepted_generation: 4,
            accepted_digest: digest,
            backend: persistence::BrowserBindingBackend::Opfs,
        };
        let context = BrowserOperationContext {
            epoch: 11,
            operation_generation: 3,
            project_id: receipt.project_id.clone(),
            binding_receipt: Some(receipt.clone()),
            accepted_generation: 9,
        };

        assert!(operation_context_matches(
            &context,
            11,
            3,
            "logical-project",
            Some(&receipt),
            9,
        ));
        assert!(!operation_context_matches(
            &context,
            12,
            3,
            "logical-project",
            Some(&receipt),
            9,
        ));
        assert!(!operation_context_matches(
            &context,
            11,
            3,
            "replacement-project",
            Some(&receipt),
            9,
        ));
        assert!(!operation_context_matches(
            &context,
            11,
            3,
            "logical-project",
            None,
            9,
        ));
        assert!(!operation_context_matches(
            &context,
            11,
            3,
            "logical-project",
            Some(&receipt),
            10,
        ));
        assert!(!operation_context_matches(
            &context,
            11,
            4,
            "logical-project",
            Some(&receipt),
            9,
        ));
    }
    fn project() -> ProjectFile {
        use rspice_design::library::{Cell, Library, View, ViewType};
        let workspace = crate::ProjectWorkspace::default();
        let mut cell = Cell::new(workspace.project.top_cell.clone());
        cell.add_view(View::new(
            workspace.active_view.view.clone(),
            ViewType::Schematic,
        ));
        let mut library = Library::new(workspace.project.root_library.clone());
        library.add_cell(cell);
        let mut libraries = crate::ProjectLibraries::default();
        libraries.add_library(library);
        ProjectFile::new(workspace, libraries)
    }

    #[test]
    fn replacing_or_closing_a_lifecycle_preserves_independent_accepted_snapshots() {
        let mut lifecycle = ProjectLifecycle::default();
        lifecycle.accept_content(project());
        let retained = lifecycle.clone();
        assert!(std::ptr::eq(
            lifecycle.accepted().unwrap(),
            retained.accepted().unwrap()
        ));
        let original = retained
            .accepted()
            .unwrap()
            .fingerprints()
            .unwrap()
            .content_digest();
        let mut changed = lifecycle.accepted().unwrap().baseline().clone();
        changed
            .workspace
            .project
            .rename("Replacement".to_owned())
            .unwrap();
        lifecycle.accept_content(changed);
        assert_eq!(lifecycle.accepted_generation(), 2);
        assert!(!std::ptr::eq(
            lifecycle.accepted().unwrap(),
            retained.accepted().unwrap()
        ));
        assert_eq!(
            retained
                .accepted()
                .unwrap()
                .fingerprints()
                .unwrap()
                .content_digest(),
            original
        );

        for close in [false, true] {
            let mut current = lifecycle.clone();
            let epoch = current.epoch();
            if close {
                current.close_project();
            } else {
                current.reset_for_new_project();
            }
            assert!(current.accepted().is_none());
            assert_eq!(current.accepted_generation(), 0);
            assert_ne!(current.epoch(), epoch);
            assert_eq!(current.is_open(), !close);
            assert!(lifecycle.accepted().is_some());
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            lifecycle.restore_accepted_content(retained.accepted().unwrap().baseline().clone());
            assert_eq!(lifecycle.accepted_generation(), 1);
            assert_eq!(
                lifecycle
                    .accepted()
                    .unwrap()
                    .fingerprints()
                    .unwrap()
                    .content_digest(),
                original
            );
        }
    }

    #[test]
    fn dirty_queries_scope_and_revert_reviews_use_the_owned_baseline() {
        let mut lifecycle = ProjectLifecycle::default();
        assert!(
            lifecycle.has_unsaved_changes(|| panic!("unaccepted content must not be captured"))
        );
        assert_eq!(
            lifecycle.effective_save_scope(SaveScope::ActiveDocument, true),
            SaveScope::AllDocuments
        );
        let mut working = project();
        lifecycle.accept_content(working.clone());
        assert!(!lifecycle.has_unsaved_changes(|| Ok(working.clone())));
        assert!(lifecycle.dirty_documents(|| Ok(working.clone())).is_empty());
        assert!(!lifecycle.document_is_dirty(
            || ProjectDocumentId::ProjectConfiguration,
            || Ok(working.clone())
        ));
        assert_eq!(
            lifecycle.effective_save_scope(SaveScope::ActiveDocument, false),
            SaveScope::AllDocuments
        );
        assert_eq!(
            lifecycle.effective_save_scope(SaveScope::ActiveDocument, true),
            SaveScope::ActiveDocument
        );

        let review = lifecycle
            .prepare_revert(ProjectDocumentId::ProjectConfiguration)
            .unwrap();
        working
            .workspace
            .project
            .rename("Changed working content".to_owned())
            .unwrap();
        assert!(lifecycle.has_unsaved_changes(|| Ok(working.clone())));
        assert_eq!(
            lifecycle.dirty_documents(|| Ok(working.clone())),
            [ProjectDocumentId::ProjectConfiguration]
        );
        lifecycle.accept_content(working.clone());
        assert!(!lifecycle.has_unsaved_changes(|| Ok(working)));
        assert!(matches!(
            lifecycle.validate_revert(&review, &ProjectDocumentId::ProjectConfiguration),
            Err(ProjectLifecycleError::RevertReviewStale)
        ));
    }
}
