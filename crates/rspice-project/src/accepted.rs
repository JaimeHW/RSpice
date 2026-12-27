//! Immutable accepted project content and the fingerprints of that exact content.

use crate::ProjectFile;
use crate::registry::{DocumentFingerprints, ProjectDocumentId, document_fingerprints};

#[derive(Debug)]
pub struct AcceptedProject {
    baseline: ProjectFile,
    fingerprints: Result<DocumentFingerprints, String>,
}

impl AcceptedProject {
    pub fn new(baseline: ProjectFile) -> Self {
        let fingerprints = document_fingerprints(&baseline);
        Self {
            baseline,
            fingerprints,
        }
    }

    pub fn baseline(&self) -> &ProjectFile {
        &self.baseline
    }

    pub fn fingerprints(&self) -> Result<&DocumentFingerprints, String> {
        self.fingerprints.as_ref().map_err(Clone::clone)
    }

    /// The accepted content with `ids` taken from `working`.
    pub fn document_candidate(
        &self,
        working: &ProjectFile,
        ids: &[ProjectDocumentId],
    ) -> Result<ProjectFile, String> {
        let mut candidate = self.baseline.clone();
        for id in ids {
            candidate.overlay_document(working, id)?;
        }
        Ok(candidate)
    }

    /// The accepted content with the results of `working` and the documents
    /// that view them: what the results' own write publishes. A run names the
    /// project revision it was made at, so the revision goes with the runs,
    /// and nothing else of the project does.
    pub fn results_candidate(&self, working: &ProjectFile) -> ProjectFile {
        let mut candidate = self.baseline.clone();
        candidate.simulation_results = working.simulation_results.clone();
        candidate.result_signal_sets = working.result_signal_sets.clone();
        candidate.workspace.visualization_documents =
            working.workspace.visualization_documents.clone();
        candidate.workspace.visualization_documents_changed_at =
            working.workspace.visualization_documents_changed_at.clone();
        candidate
            .workspace
            .project
            .raise_revision(working.workspace.project.revision());
        candidate
    }

    /// Whether `working`'s decks and its project sources each differ from
    /// the accepted content, in that order. A deck's text is compared as
    /// [`rspice_design::deck::DeckText::kept_as`] compares it, so a deck the
    /// editor changed since is told apart without its text being read.
    pub fn source_dirty_flags(&self, working: &crate::ProjectWorkspace) -> (bool, bool) {
        let baseline = &self.baseline.workspace;
        let decks = working.decks.len() != baseline.decks.len()
            || working
                .decks
                .iter()
                .zip(&baseline.decks)
                .any(|(working, baseline)| !working.kept_as(baseline));
        let project_sources = !working
            .project_sources
            .same_authored_content(&baseline.project_sources);
        (decks, project_sources)
    }
}
