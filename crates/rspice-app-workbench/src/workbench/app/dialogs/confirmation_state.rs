//! Confirmation workflow state.
//!
//! Typed confirmation requests and responses shared by application workflows.

use crate::workbench::lifecycle::project_lifecycle::ProjectCloseDestination;

/// Actions that can trigger a save confirmation dialog
///
/// Commercial EDA tools like Cadence Virtuoso always prompt the user before
/// discarding unsaved work. This enum captures the pending action so it can
/// be executed after the user responds to the confirmation dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmationAction {
    /// Create new project (discard current workspace)
    ProjectNew,
    /// Open another project (discard current workspace)
    ProjectOpen,
    #[cfg(target_arch = "wasm32")]
    ProjectOpenCopy,
    /// Close the current project while leaving RSpice running, landing where
    /// the close was asked to.
    CloseProject(ProjectCloseDestination),
    /// Open another schematic (discard current)
    FileOpen,
    /// Open a file from the recent-files list (path stored alongside the
    /// pending action in [`ConfirmationDialogState::pending_path`])
    OpenRecent,
    /// Open the recovered project the reader chose, which has no file
    #[cfg(not(target_arch = "wasm32"))]
    OpenRecovered,
    /// Open the project of somebody's page, which is loaded
    OpenShared,
    /// Put another version of the project from the cloud in its place
    TakeCloudVersion,
    /// Close the application
    Exit,
    /// Close the application, with nothing to save, while a simulation runs:
    /// the question is whether to stop it.
    StopAndExit,
    /// Pack the project with its results: a pack holds the project as saved, so its changes are
    /// saved first.
    PackWithResults,
}

impl ConfirmationAction {
    /// The save prompt's question. `project` is the open project's name, or
    /// empty when none is open or it has no name.
    pub fn prompt_title(&self, project: &str) -> String {
        let named = || {
            if project.is_empty() {
                "Save changes to the current design?".to_owned()
            } else {
                format!("Save changes to \u{201c}{project}\u{201d}?")
            }
        };
        match self {
            ConfirmationAction::ProjectNew
            | ConfirmationAction::ProjectOpen
            | ConfirmationAction::CloseProject(_)
            | ConfirmationAction::FileOpen
            | ConfirmationAction::OpenRecent
            | ConfirmationAction::OpenShared
            | ConfirmationAction::TakeCloudVersion => named(),
            #[cfg(target_arch = "wasm32")]
            ConfirmationAction::ProjectOpenCopy => named(),
            #[cfg(not(target_arch = "wasm32"))]
            ConfirmationAction::OpenRecovered => named(),
            ConfirmationAction::Exit => "Save changes before exiting?".to_owned(),
            ConfirmationAction::StopAndExit => "Stop the simulation and exit?".to_owned(),
            ConfirmationAction::PackWithResults => {
                if project.is_empty() {
                    "Save changes and pack this project?".to_owned()
                } else {
                    format!("Save changes and pack \u{201c}{project}\u{201d}?")
                }
            }
        }
    }

    /// The verb that saves and goes on, or goes on where nothing is unsaved.
    pub fn save_verb(&self) -> &'static str {
        match self {
            ConfirmationAction::PackWithResults => "Save and pack",
            ConfirmationAction::StopAndExit => "Stop and exit",
            ConfirmationAction::ProjectNew
            | ConfirmationAction::ProjectOpen
            | ConfirmationAction::CloseProject(_)
            | ConfirmationAction::FileOpen
            | ConfirmationAction::OpenRecent
            | ConfirmationAction::OpenShared
            | ConfirmationAction::TakeCloudVersion
            | ConfirmationAction::Exit => "Save",
            #[cfg(target_arch = "wasm32")]
            ConfirmationAction::ProjectOpenCopy => "Save",
            #[cfg(not(target_arch = "wasm32"))]
            ConfirmationAction::OpenRecovered => "Save",
        }
    }

    /// Whether the prompt offers to go on without saving. A pack holds the project as saved, so
    /// packing without saving would leave the changes out of it.
    pub fn offers_discard(&self) -> bool {
        !matches!(
            self,
            ConfirmationAction::PackWithResults | ConfirmationAction::StopAndExit
        )
    }

    /// The one sentence under the question: what "Don't save" gives up.
    pub fn prompt_consequence(&self) -> &'static str {
        match self {
            ConfirmationAction::Exit
            | ConfirmationAction::ProjectNew
            | ConfirmationAction::ProjectOpen
            | ConfirmationAction::CloseProject(_)
            | ConfirmationAction::FileOpen
            | ConfirmationAction::OpenRecent
            | ConfirmationAction::OpenShared
            | ConfirmationAction::TakeCloudVersion => {
                "Your changes will be lost if you don't save them."
            }
            #[cfg(target_arch = "wasm32")]
            ConfirmationAction::ProjectOpenCopy => {
                "Your changes will be lost if you don't save them."
            }
            #[cfg(not(target_arch = "wasm32"))]
            ConfirmationAction::OpenRecovered => {
                "Your changes will be lost if you don't save them."
            }
            ConfirmationAction::PackWithResults => {
                "A pack holds the project as saved, so its changes are saved first."
            }
            ConfirmationAction::StopAndExit => {
                "The simulation that is running stops first, and its results so far are kept."
            }
        }
    }
}

/// State for the save confirmation dialog
///
/// When visible is true, the confirmation dialog is shown. The pending_action
/// field stores what should happen after the user responds.
#[derive(Debug, Clone, Default)]
pub struct ConfirmationDialogState {
    /// Whether the dialog is currently visible
    pub visible: bool,
    /// The action pending user confirmation
    pub pending_action: Option<ConfirmationAction>,
    /// Target path for path-carrying actions ([`ConfirmationAction::OpenRecent`]).
    pub pending_path: Option<std::path::PathBuf>,
    /// Exact recent-file kind captured with [`ConfirmationAction::OpenRecent`].
    /// Project and schematic entries have different save scopes and must not
    /// be inferred later from a mutable recent-files list or extension.
    pub pending_recent_kind: Option<crate::services::recent_files::RecentKind>,
    /// Example name captured with a pending example load.
    pub pending_example: Option<String>,
    /// Why the prompt is asking again, said in its footer until the reader
    /// answers it: a save that left edits out of what it wrote.
    pub review_hint: Option<String>,
    /// Destructive action suspended until the exact save transaction reaches
    /// a verified canonical completion.
    pub(crate) awaiting_canonical_save: Option<PendingConfirmationContinuation>,
}

#[derive(Debug, Clone)]
pub struct PendingConfirmationContinuation {
    pub(crate) transaction: crate::product::TransactionId,
    pub action: ConfirmationAction,
    pub path: Option<std::path::PathBuf>,
    pub recent_kind: Option<crate::services::recent_files::RecentKind>,
    pub example: Option<String>,
}

impl ConfirmationDialogState {
    /// Open the confirmation dialog for a specific action
    pub fn show(&mut self, action: ConfirmationAction) {
        self.visible = true;
        self.pending_action = Some(action);
        self.pending_path = None;
        self.pending_recent_kind = None;
        self.pending_example = None;
        self.review_hint = None;
    }

    /// Open the confirmation dialog for an exact recent-file entry.
    pub fn show_recent(
        &mut self,
        path: std::path::PathBuf,
        kind: crate::services::recent_files::RecentKind,
    ) {
        self.visible = true;
        self.pending_action = Some(ConfirmationAction::OpenRecent);
        self.pending_path = Some(path);
        self.pending_recent_kind = Some(kind);
        self.pending_example = None;
        self.review_hint = None;
    }

    /// Ask about the open project's changes before `example` opens as a new
    /// project in its place: New project's question, carrying the example.
    pub fn show_example(&mut self, example: &str) {
        self.show(ConfirmationAction::ProjectNew);
        self.pending_example = Some(example.to_owned());
    }

    /// Whether the person still has to answer for `action`, or a save that it
    /// waits for is not done.
    pub fn asks_about(&self, action: ConfirmationAction) -> bool {
        self.pending_action == Some(action)
            || (self.awaiting_canonical_save.as_ref())
                .is_some_and(|pending| pending.action == action)
    }

    /// Close the dialog and clear pending action
    pub fn close(&mut self) {
        self.visible = false;
        self.pending_action = None;
        self.pending_path = None;
        self.pending_recent_kind = None;
        self.pending_example = None;
    }

    pub fn await_canonical_save(
        &mut self,
        transaction: crate::product::TransactionId,
        action: ConfirmationAction,
        path: Option<std::path::PathBuf>,
        recent_kind: Option<crate::services::recent_files::RecentKind>,
        example: Option<String>,
    ) {
        self.awaiting_canonical_save = Some(PendingConfirmationContinuation {
            transaction,
            action,
            path,
            recent_kind,
            example,
        });
    }

    pub fn take_canonical_save(
        &mut self,
        transaction: crate::product::TransactionId,
    ) -> Option<PendingConfirmationContinuation> {
        let matching = self
            .awaiting_canonical_save
            .as_ref()
            .is_some_and(|pending| pending.transaction == transaction);
        if !matching {
            return None;
        }
        self.awaiting_canonical_save.take()
    }

    pub fn restore_continuation_for_review(&mut self, pending: PendingConfirmationContinuation) {
        self.visible = true;
        self.pending_action = Some(pending.action);
        self.pending_path = pending.path;
        self.pending_recent_kind = pending.recent_kind;
        self.pending_example = pending.example;
        self.review_hint = None;
    }

    /// [`Self::restore_continuation_for_review`], with `reason`, why the
    /// prompt is back, in its footer.
    pub fn restore_continuation_for_review_because(
        &mut self,
        pending: PendingConfirmationContinuation,
        reason: impl Into<String>,
    ) {
        self.restore_continuation_for_review(pending);
        self.review_hint = Some(reason.into());
    }

    pub fn cancel_awaiting_canonical_save(&mut self) -> bool {
        self.awaiting_canonical_save.take().is_some()
    }
}

/// User response to a save confirmation dialog
///
/// Standard Yes/No/Cancel pattern matching commercial EDA tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmationResponse {
    /// Save changes and proceed with action
    Yes,
    /// Discard changes and proceed with action
    No,
    /// Cancel the action, keep changes
    Cancel,
}

#[derive(Debug, Clone, Default)]
pub struct ProjectReviewDialogState {
    pub request: Option<ProjectReviewRequest>,
}

#[derive(Debug, Clone)]
pub enum ProjectReviewRequest {
    RevertActive(crate::workbench::lifecycle::project_lifecycle::RevertReviewToken),
    CloseProject(ProjectCloseDestination),
}

impl ProjectReviewDialogState {
    pub fn show_revert(
        &mut self,
        token: crate::workbench::lifecycle::project_lifecycle::RevertReviewToken,
    ) {
        self.request = Some(ProjectReviewRequest::RevertActive(token));
    }

    pub fn show_close_project(&mut self, destination: ProjectCloseDestination) {
        self.request = Some(ProjectReviewRequest::CloseProject(destination));
    }

    pub fn close(&mut self) {
        self.request = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::recent_files::RecentKind;

    #[test]
    fn async_canonical_save_continuation_is_transaction_bound_for_all_destructive_actions() {
        for action in [
            ConfirmationAction::CloseProject(ProjectCloseDestination::EmptyWorkbench),
            ConfirmationAction::CloseProject(ProjectCloseDestination::HostsProject),
            ConfirmationAction::ProjectOpen,
            ConfirmationAction::ProjectNew,
            ConfirmationAction::Exit,
        ] {
            let expected = crate::product::TransactionId::new();
            let stale = crate::product::TransactionId::new();
            let mut state = ConfirmationDialogState::default();
            state.await_canonical_save(expected, action, None, None, None);

            assert!(state.take_canonical_save(stale).is_none());
            assert!(state.awaiting_canonical_save.is_some());

            let continuation = state
                .take_canonical_save(expected)
                .expect("matching verified save resumes action");
            assert_eq!(continuation.action, action);
            assert!(state.awaiting_canonical_save.is_none());
        }
    }

    #[test]
    fn cancel_external_change_and_failure_drop_continuation_without_proceeding() {
        for action in [
            ConfirmationAction::CloseProject(ProjectCloseDestination::EmptyWorkbench),
            ConfirmationAction::ProjectOpen,
            ConfirmationAction::ProjectNew,
            ConfirmationAction::Exit,
        ] {
            let transaction = crate::product::TransactionId::new();
            let mut state = ConfirmationDialogState::default();
            state.await_canonical_save(transaction, action, None, None, None);
            assert!(state.take_canonical_save(transaction).is_some());
            assert!(state.awaiting_canonical_save.is_none());
        }
    }

    #[test]
    fn explicit_browser_operation_cancel_revokes_exact_pending_continuation() {
        let transaction = crate::product::TransactionId::new();
        let mut state = ConfirmationDialogState::default();
        state.await_canonical_save(
            transaction,
            ConfirmationAction::CloseProject(ProjectCloseDestination::EmptyWorkbench),
            None,
            None,
            None,
        );

        assert!(state.cancel_awaiting_canonical_save());
        assert!(state.take_canonical_save(transaction).is_none());
        assert!(!state.cancel_awaiting_canonical_save());
    }

    #[test]
    fn recent_kind_survives_confirmation_and_async_save_continuation() {
        let transaction = crate::product::TransactionId::new();
        let path = std::path::PathBuf::from("typed-recent.rspiceproj");
        let mut state = ConfirmationDialogState::default();
        state.show_recent(path.clone(), RecentKind::Project);
        assert_eq!(state.pending_recent_kind, Some(RecentKind::Project));

        state.close();
        state.await_canonical_save(
            transaction,
            ConfirmationAction::OpenRecent,
            Some(path.clone()),
            Some(RecentKind::Project),
            None,
        );
        let pending = state
            .take_canonical_save(transaction)
            .expect("exact transaction resumes typed recent entry");
        assert_eq!(pending.path.as_deref(), Some(path.as_path()));
        assert_eq!(pending.recent_kind, Some(RecentKind::Project));

        state.restore_continuation_for_review(pending);
        assert_eq!(state.pending_recent_kind, Some(RecentKind::Project));
    }
}
