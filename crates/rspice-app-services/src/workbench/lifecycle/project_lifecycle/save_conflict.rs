//! A save that met a project file changed since this window opened it: what
//! differs, document by document, and on which side, so the reader chooses
//! knowing what each answer keeps.

use std::path::{Path, PathBuf};

use rspice_project::persistence::PersistenceError;
use rspice_project::persistence::native::{DestinationAuthority, NativeProjectStorage as _};

use super::{
    LifecycleParts, PersistenceBinding, ProjectDocumentId, ProjectLifecycleError, open_access,
    persistence::NativeStorage, snapshot,
};
use crate::io::ProjectSnapshot;
use crate::product::ContentDigest;
use crate::state::write_policy::ProjectHolder;
use crate::workbench::lifecycle::project_checkpoint::differences_between;

/// Where a document differs from the version this window opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictSide {
    /// Changed in this window only.
    Here,
    /// Changed in the saved file only.
    Saved,
    /// Changed in both.
    Both,
}

impl ConflictSide {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Here => "This window",
            Self::Saved => "The saved file",
            Self::Both => "Both",
        }
    }
}

/// One document the save would write differently from the saved file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictDifference {
    pub document: ProjectDocumentId,
    pub side: ConflictSide,
}

/// A version of the project file another writer made, as it was read: what a
/// save that replaces it expects to find, and what it keeps of it.
#[derive(Debug, Clone)]
pub struct SavedVersion {
    digest: ContentDigest,
    pub(super) project: Box<ProjectSnapshot>,
}

impl SavedVersion {
    fn read(path: &Path) -> Result<Self, PersistenceError> {
        let read = crate::io::project_io::read_project_file(path)?;
        Ok(Self {
            digest: read.digest(),
            project: Box::new(ProjectSnapshot::from_decoded(read.decode()?)),
        })
    }

    /// `binding` as it stands with this version in the file.
    pub(super) fn bound(&self, binding: &PersistenceBinding) -> PersistenceBinding {
        PersistenceBinding {
            canonical_path: binding.canonical_path.clone(),
            accepted_digest: self.digest,
        }
    }
}

/// The version of the project file a save of `here` is about to replace,
/// when it is not the one `binding` holds; asked before the save writes
/// anything. `over` is a version the reader chose to replace.
///
/// A file written elsewhere since, in which every document is as this window
/// `opened` it or as it is `here`, holds nobody's work but this window's, and
/// is replaced unasked. Any other stops the save, and so does one a later
/// RSpice wrote: it may hold settings no document compared here shows.
pub(super) fn version_to_replace(
    binding: &PersistenceBinding,
    over: Option<SavedVersion>,
    here: &ProjectSnapshot,
    opened: &ProjectSnapshot,
) -> Result<Option<SavedVersion>, ProjectLifecycleError> {
    let path = &binding.canonical_path;
    let expected = over
        .as_ref()
        .map_or(binding.accepted_digest, |over| over.digest);
    if NativeStorage.observe_destination(path)? == NativeStorage.accepted_content(expected) {
        return Ok(over);
    }
    let saved = SavedVersion::read(path)?;
    let same_as = |other: &ProjectSnapshot| {
        differences_between(&saved.project, other)
            .map(|differences| differences.is_empty())
            .map_err(ProjectLifecycleError::InvalidState)
    };
    if !saved.project.file.version.is_newer() && (same_as(opened)? || same_as(here)?) {
        return Ok(Some(saved));
    }
    Err(PersistenceError::ExternalChange.into())
}

/// The saved file a save met, and how it differs from this window's work.
#[derive(Debug, Clone)]
pub struct SaveConflict {
    pub path: PathBuf,
    pub project_name: String,
    /// Who has the project open now, when another window holds it.
    pub holder: Option<ProjectHolder>,
    pub differences: Vec<ConflictDifference>,
    /// The saved file as it was compared: "Save over it" replaces this and
    /// nothing newer.
    pub saved: SavedVersion,
}

impl SaveConflict {
    /// What the dialog says was found.
    pub fn sentence(&self) -> String {
        let who = self.holder.as_ref().map_or_else(String::new, |holder| {
            format!(" {} has it open.", sentence_case(&holder.display_name()))
        });
        let newer = if self.saved.project.file.version.is_newer() {
            " A newer version of RSpice wrote it, and saving over it drops the settings \
             this version does not know."
        } else {
            ""
        };
        format!(
            "The file of \u{201c}{}\u{201d} changed on disk after this window opened it.{who}{newer}",
            self.project_name
        )
    }
}

fn sentence_case(text: &str) -> String {
    let mut characters = text.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}

/// What a failed save of the open project to its own file met, when the file
/// had changed since this window opened it; `None` for any other failure, or
/// when the saved file cannot be read to compare.
pub fn conflict_for(
    state: &LifecycleParts<'_>,
    error: &ProjectLifecycleError,
    path: &Path,
    authority: DestinationAuthority,
) -> Option<SaveConflict> {
    let ProjectLifecycleError::Persistence(PersistenceError::ExternalChange) = error else {
        return None;
    };
    if authority != DestinationAuthority::Canonical {
        return None;
    }
    prepare(state, path).ok()
}

/// Read the saved file a save to `path` met and name each document in which
/// it differs from this window's work, with the side that changed it since
/// this window opened it. A document changed alike on both sides is no
/// difference.
fn prepare(state: &LifecycleParts<'_>, path: &Path) -> Result<SaveConflict, ProjectLifecycleError> {
    let opened = state.platform.project_lifecycle.accepted_snapshot()?;
    let here = snapshot(state)?;
    let saved = SavedVersion::read(path)?;
    let documents = |one: &ProjectSnapshot, other: &ProjectSnapshot| {
        differences_between(one, other)
            .map(|differences| {
                differences
                    .into_iter()
                    .map(|difference| difference.document)
                    .collect::<Vec<_>>()
            })
            .map_err(ProjectLifecycleError::InvalidState)
    };
    let changed_here = documents(&here, &opened)?;
    let changed_there = documents(&saved.project, &opened)?;
    let differences = documents(&here, &saved.project)?
        .into_iter()
        .map(|document| ConflictDifference {
            side: match (
                changed_here.contains(&document),
                changed_there.contains(&document),
            ) {
                (true, true) => ConflictSide::Both,
                (true, false) => ConflictSide::Here,
                (false, _) => ConflictSide::Saved,
            },
            document,
        })
        .collect();
    // A window holding the lease itself was let in with "Open anyway": the
    // other window's name is not on record then.
    let holder = state
        .platform
        .project_lifecycle
        .open_lease
        .is_none()
        .then(|| open_access::holder_of(path))
        .flatten();
    Ok(SaveConflict {
        path: path.to_path_buf(),
        project_name: here.file.workspace.project.name().to_owned(),
        holder,
        differences,
        saved,
    })
}
