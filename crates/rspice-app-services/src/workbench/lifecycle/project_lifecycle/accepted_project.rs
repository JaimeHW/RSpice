//! Pair project-owned accepted content with its application editor session.

use std::rc::Rc;

use super::{PersistenceBinding, ProjectDocumentId, ProjectLifecycleError, ProjectLifecycleState};
use crate::io::ProjectSnapshot;

impl ProjectLifecycleState {
    pub fn accept_project(
        &mut self,
        baseline: ProjectSnapshot,
        binding: Option<PersistenceBinding>,
    ) {
        let ProjectSnapshot {
            file,
            workspace_session,
        } = baseline;
        self.authority.accept_content(file);
        self.accepted_session = Rc::new(workspace_session);
        self.accepted_binding = binding;
    }

    /// Accept what the results' own write published, and the binding to the
    /// bytes it wrote. The accepted session stands: no drawing moved.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn accept_results(&mut self, baseline: ProjectSnapshot, binding: PersistenceBinding) {
        self.authority.accept_results_content(baseline.file);
        self.accepted_binding = Some(binding);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn restore_project(&mut self, baseline: ProjectSnapshot, binding: PersistenceBinding) {
        let ProjectSnapshot {
            file,
            workspace_session,
        } = baseline;
        self.authority.restore_accepted_content(file);
        self.accepted_session = Rc::new(workspace_session);
        self.accepted_binding = Some(binding);
    }

    pub fn accepted_snapshot(&self) -> Result<ProjectSnapshot, ProjectLifecycleError> {
        let accepted = self
            .authority
            .accepted()
            .ok_or(ProjectLifecycleError::NoAcceptedBaseline)?;
        Ok(ProjectSnapshot {
            file: accepted.baseline().clone(),
            workspace_session: (*self.accepted_session).clone(),
        })
    }

    /// The accepted project with `working`'s results: what their own write
    /// publishes ([`rspice_project::AcceptedProject::results_candidate`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn accepted_results_candidate(
        &self,
        working: &ProjectSnapshot,
    ) -> Result<ProjectSnapshot, ProjectLifecycleError> {
        let accepted = self
            .authority
            .accepted()
            .ok_or(ProjectLifecycleError::NoAcceptedBaseline)?;
        Ok(ProjectSnapshot {
            file: accepted.results_candidate(&working.file),
            workspace_session: (*self.accepted_session).clone(),
        })
    }

    /// The accepted project with `ids` taken from `working`: what saving
    /// those documents, and no others, publishes.
    pub fn accepted_document_candidate(
        &self,
        working: &ProjectSnapshot,
        ids: &[ProjectDocumentId],
    ) -> Result<ProjectSnapshot, ProjectLifecycleError> {
        let accepted = self
            .authority
            .accepted()
            .ok_or(ProjectLifecycleError::NoAcceptedBaseline)?;
        let file = accepted
            .document_candidate(&working.file, ids)
            .map_err(ProjectLifecycleError::InvalidState)?;
        let mut workspace_session = (*self.accepted_session).clone();
        for id in ids {
            if let ProjectDocumentId::CellView(reference) = id {
                let key = reference.key();
                if working.file.workspace.schematic_buffers.contains_key(&key) {
                    let session = working
                        .workspace_session
                        .schematic_sessions
                        .get(&key)
                        .cloned()
                        .unwrap_or_default();
                    workspace_session.schematic_sessions.insert(key, session);
                } else {
                    workspace_session.schematic_sessions.remove(&key);
                }
            }
        }
        Ok(ProjectSnapshot {
            file,
            workspace_session,
        })
    }
}
