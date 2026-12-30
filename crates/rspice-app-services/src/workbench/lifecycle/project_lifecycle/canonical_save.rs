//! A write to the open project's existing file that needs no frame: a Save
//! All, or the results' own write. A change of location, a sidecar source or
//! a library transaction still uses save_native.

use super::*;
use rspice_project::registry::{DocumentRegistry, document_fingerprints};

/// A worker owns only the exact inputs of one request. No live editor
/// state, locks on the working set, or mutable model cross the boundary.
pub struct CanonicalSave {
    scope: SaveScope,
    candidate: ProjectSnapshot,
    current: rspice_project::ProjectFile,
    previous: ProjectSnapshot,
    binding: PersistenceBinding,
    over: Option<SavedVersion>,
    autosaves: Option<project_checkpoint::SavedAutosaves>,
    budget: u64,
}

/// A save whose project file is in place, for the session to take up.
#[derive(Debug)]
pub struct PublishedSave {
    pub(super) saved: ProjectSnapshot,
    pub(super) binding: PersistenceBinding,
    pub(super) comparison: DocumentRegistry,
    pub(super) scope: SaveScope,
    /// Why the version this save replaced is not kept as a checkpoint.
    pub(super) checkpoint_error: Option<String>,
    /// Whether the results folder can hold results nothing reads any more.
    pub(super) may_hold_unread: bool,
    pub(super) refused_runs: Vec<rspice_formats::project_results::RefusedRun>,
    /// Written while the reader went on working, so the session may hold
    /// newer edits.
    pub(super) off_frame: bool,
}

impl CanonicalSave {
    /// The caller has checked the destination and placed any result files.
    /// Only use the fast path when no relative location needs rebasing.
    pub fn capture(
        state: &mut dyn LifecycleHost,
        path: &Path,
        over: Option<&SavedVersion>,
    ) -> Result<Option<Self>, ProjectLifecycleError> {
        let view = state.lifecycle_view();
        let lifecycle = &view.platform.project_lifecycle;
        let Some(binding) = lifecycle.binding() else {
            return Ok(None);
        };
        if binding.canonical_path != path
            || lifecycle.unreadable_native_binding.is_some()
            || view.model.workspace.content.project.path.as_deref() != Some(path)
            || !view.model.library_files.pending().is_empty()
            || view
                .model
                .workspace
                .content
                .project_sources
                .iter_bundles()
                .any(|bundle| bundle.file().is_some())
        {
            return Ok(None);
        }
        require_open_project(view.platform)?;
        require_project_writable(view.model)?;
        let binding = binding.clone();
        let window = view.platform.project_autosave.window();
        let autosaves = crate::time_compat::checked_unix_time_ms()
            .ok()
            .map(|before| project_checkpoint::SavedAutosaves { before, window });
        let budget = project_checkpoint::budget_bytes(view.model);
        let previous = lifecycle.accepted_snapshot()?;
        drop_dead_references(state);
        record_saved_view_times(state);
        kept_runs::keep_runs_of_file(&mut state.lifecycle_parts());
        let candidate = snapshot(state)?;
        if candidate.file.libraries.references().next().is_some()
            || candidate.file.workspace.project.path.as_deref() != Some(path)
            || candidate.file.workspace.project.id() != previous.file.workspace.project.id()
        {
            return Ok(None);
        }
        Ok(Some(Self {
            scope: SaveScope::AllDocuments,
            candidate,
            current: capture_snapshot(state, SnapshotContent::Current)?.file,
            previous,
            binding,
            over: over.cloned(),
            autosaves,
            budget,
        }))
    }

    /// The results' own write to the open project's file at `path`, the
    /// results it names placed beside it already: the accepted project with
    /// the working result history, whatever the reader has not saved.
    pub(super) fn capture_results(
        state: &mut dyn LifecycleHost,
        path: &Path,
    ) -> Result<Self, ProjectLifecycleError> {
        let view = state.lifecycle_view();
        require_open_project(view.platform)?;
        require_project_writable(view.model)?;
        let lifecycle = &view.platform.project_lifecycle;
        let binding = lifecycle
            .binding()
            .filter(|binding| binding.canonical_path == path)
            .cloned()
            .ok_or(ProjectLifecycleError::NoAcceptedBaseline)?;
        let previous = lifecycle.accepted_snapshot()?;
        kept_runs::keep_runs_of_file(&mut state.lifecycle_parts());
        let working = snapshot(state)?;
        let candidate = state
            .lifecycle_view()
            .platform
            .project_lifecycle
            .accepted_results_candidate(&working)?;
        let mut current = capture_snapshot(state, SnapshotContent::Current)?.file;
        current.workspace.project.path = candidate.file.workspace.project.path.clone();
        Ok(Self {
            scope: SaveScope::Results,
            candidate,
            current,
            previous,
            binding,
            over: None,
            autosaves: None,
            budget: 0,
        })
    }

    /// The durable compare-and-exchange is the point of no cancellation.
    /// Once it succeeds, always return the binding for the bytes published.
    pub fn publish(
        self,
        cancelled: impl Fn() -> bool,
    ) -> Result<Option<PublishedSave>, ProjectLifecycleError> {
        let _save = crate::io::durable_file::OneSave::begin();
        let path = &self.binding.canonical_path;
        let authority = DestinationAuthority::Canonical;
        require_file_in_place(path, authority)?;
        require_file_not_marked_read_only(path)?;
        let storage = persistence::NativeStorage;
        let replacing =
            version_to_replace(&self.binding, self.over, &self.candidate, &self.previous)?;
        let expected = replacing
            .as_ref()
            .map_or_else(|| self.binding.clone(), |saved| saved.bound(&self.binding));
        let destination =
            NativeSaveDestination::new(&storage, path, authority, Some(&expected), None)?;
        let ProjectSnapshot {
            file,
            workspace_session,
        } = self.candidate;
        keep_result_segments(&file, path)?;
        let mut comparison = DocumentRegistry::default();
        comparison.rebuild_from_fingerprints(
            &document_fingerprints(&self.current).map_err(ProjectLifecycleError::InvalidState)?,
            Some(&document_fingerprints(&file).map_err(ProjectLifecycleError::InvalidState)?),
        );
        if cancelled() {
            return Ok(None);
        }
        let published = destination.publish(&storage, file, |_| Ok(comparison))?;
        let replaced = match &replacing {
            Some(saved) => Some(&*saved.project),
            None => (self.binding.accepted_digest != published.binding.accepted_digest)
                .then_some(&self.previous),
        };
        // The version the results' own write replaces differs from it only in
        // its results, and is not kept.
        let checkpoint_error = (self.scope == SaveScope::AllDocuments)
            .then(|| {
                project_checkpoint::after_save(
                    &published.candidate.workspace.project.id().to_string(),
                    Some(path),
                    Some(path),
                    replaced,
                    self.autosaves,
                    self.budget,
                )
                .err()
            })
            .flatten();
        Ok(Some(PublishedSave {
            saved: ProjectSnapshot {
                file: published.candidate,
                workspace_session,
            },
            binding: published.binding,
            comparison: published.registry,
            scope: self.scope,
            checkpoint_error,
            may_hold_unread: self.scope == SaveScope::Results
                || !self
                    .previous
                    .file
                    .simulation_results
                    .stored_segments()
                    .is_empty(),
            refused_runs: published.refused_runs,
            off_frame: true,
        }))
    }
}

impl PublishedSave {
    /// A changed draft still owns its live descriptor, including its name.
    /// Compare it directly rather than projecting the saved descriptor onto it.
    /// Even if that comparison fails the new disk binding must be adopted.
    pub fn adopt(mut self, state: &mut dyn LifecycleHost, before: &WorkingStamp) -> bool {
        let moved = working_stamp(state) != *before;
        if moved {
            let comparison = capture_snapshot(state, SnapshotContent::Current).and_then(|now| {
                let view = state.lifecycle_view();
                let authority = &view.platform.project_lifecycle.authority;
                let current = authority.working_fingerprints(&now.file)?;
                let saved = authority.working_fingerprints(&self.saved.file)?;
                self.comparison
                    .rebuild_from_fingerprints(&current, Some(&saved));
                Ok(())
            });
            if let Err(error) = comparison {
                self.comparison.invalidate();
                state.lifecycle_parts().model.report_warning(
                    "Edits not saved",
                    format!(
                        "The project was saved but newer edits could not be compared: {error}."
                    ),
                );
            }
        }
        // The results' own write leaves what the reader has not saved unsaved,
        // so what is newer than it is whatever changed since.
        let newer = self.off_frame
            && match self.scope {
                SaveScope::AllDocuments => {
                    self.comparison.any_dirty() || self.comparison.comparison_failed()
                }
                SaveScope::Results => moved,
            };
        // Never collect a segment from underneath a newer edit or before
        // its old checkpoint has been made durable.
        if !newer && self.may_hold_unread && self.checkpoint_error.is_none() {
            let mut read = self.saved.file.simulation_results.stored_segments();
            read.extend(kept_runs::deleted_segments(state.lifecycle_view().model));
            crate::io::result_segments::release_unread_segments(
                &read,
                &self.binding.canonical_path,
            );
        }
        adopt_successful_save(
            state,
            self.saved,
            self.binding,
            self.scope,
            self.comparison,
            self.off_frame,
        );
        results_writes::report_refused_runs(&mut state.lifecycle_parts(), self.refused_runs);
        if let Some(error) = self.checkpoint_error {
            state.lifecycle_parts().model.report_warning(
                "Checkpoints not updated",
                format!("The project was saved, but {error}."),
            );
        }
        newer
    }
}
