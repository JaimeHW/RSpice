//! The results a recovery folder keeps for its checkpoints.
//!
//! One folder holds the results files of every checkpoint beside it, each
//! named by its digest, so checkpoints that read the same run share its file.
//! Every manifest names the files its checkpoint reads. A file goes once no
//! manifest names it, which takes reading them all; a lock keeps a file
//! another window just placed until the manifest that names it is written.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rspice_formats::project_results::StoredSegment;
use rspice_results::store_reader::{SegmentDigest, kept_segment_name};
use serde::{Deserialize, Serialize};

use super::MANIFEST_SUFFIX;
use crate::io::durable_file::open_lease::{
    OpenLease, OpenLeaseAttempt, OpenLeaseHolder, acquire_open_lease,
};
use crate::io::result_segments::keep_segments_in_folder;
use crate::product::ContentDigest;

/// How long a checkpoint waits for another window writing one beside it.
const LOCK_PATIENCE: Duration = Duration::from_secs(20);
/// A copy not finished after this long was left by a crash.
const PARTIAL_LEFT: Duration = Duration::from_secs(24 * 60 * 60);

/// A results file a checkpoint reads: its digest, which names it, and its
/// length, zero for one that was missing when the checkpoint was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct KeptResults {
    pub digest: ContentDigest,
    pub bytes: u64,
}

impl KeptResults {
    fn file_name(&self) -> String {
        kept_segment_name(&SegmentDigest(*self.digest.as_bytes()))
    }

    /// The file in the recovery folder at `directory`, to be kept elsewhere.
    pub fn stored_in(&self, directory: &Path) -> StoredSegment {
        StoredSegment {
            digest: SegmentDigest(*self.digest.as_bytes()),
            source: Some(folder(directory).join(self.file_name())),
        }
    }
}

/// The results folder of the recovery folder at `directory`.
pub(super) fn folder(directory: &Path) -> PathBuf {
    directory.join("results")
}

/// The hold of one window on the results in a recovery folder.
pub(super) struct ResultsLock {
    _held: OpenLease,
}

/// Hold the results in `directory`, waiting `patience` for another window.
fn lock(directory: &Path, patience: Duration) -> Result<ResultsLock, String> {
    let until = Instant::now() + patience;
    let holder = OpenLeaseHolder::this_process(0);
    loop {
        match acquire_open_lease(&folder(directory), &holder) {
            Ok(OpenLeaseAttempt::Held(lease)) => return Ok(ResultsLock { _held: lease }),
            Ok(OpenLeaseAttempt::HeldElsewhere(_)) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(OpenLeaseAttempt::HeldElsewhere(_)) => {
                return Err("another RSpice window is still writing a checkpoint there".to_owned());
            }
            Err(error) => {
                return Err(format!(
                    "the results in {} could not be held: {error}",
                    directory.display()
                ));
            }
        }
    }
}

/// Keep `segments` in the recovery folder at `directory` for a checkpoint
/// about to be written, and hold the folder until its manifest names them.
/// The copying is done before the folder is held; what another window removed
/// meanwhile is copied again.
pub(super) fn keep(
    directory: &Path,
    segments: Vec<StoredSegment>,
) -> Result<(Vec<KeptResults>, Option<ResultsLock>), String> {
    if segments.is_empty() {
        return Ok((Vec::new(), None));
    }
    // Results that are all missing are not copied, and make no folder.
    std::fs::create_dir_all(directory)
        .map_err(|error| format!("{} could not be made: {error}", directory.display()))?;
    let folder = folder(directory);
    keep_segments_in_folder(segments.clone(), folder.clone())?;
    let held = lock(directory, LOCK_PATIENCE)?;
    keep_segments_in_folder(segments.clone(), folder.clone())?;
    let kept = segments
        .iter()
        .map(|segment| KeptResults {
            digest: ContentDigest::from_bytes(segment.digest.0),
            bytes: std::fs::metadata(folder.join(kept_segment_name(&segment.digest)))
                .map_or(0, |metadata| metadata.len()),
        })
        .collect();
    Ok((kept, Some(held)))
}

/// Remove each results file in the recovery folder at `directory` that none
/// of its manifests names. Nothing goes while another window writes there, or
/// while a manifest cannot be read: the next checkpoint tries again.
pub(super) fn remove_unread(directory: &Path) {
    let folder = folder(directory);
    if !folder.is_dir() {
        return;
    }
    let Ok(held) = lock(directory, Duration::ZERO) else {
        return;
    };
    let Some(named) = named_in(directory) else {
        return;
    };
    for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let left = || {
            let modified = entry.metadata().and_then(|metadata| metadata.modified());
            modified.is_ok_and(|at| at.elapsed().is_ok_and(|age| age > PARTIAL_LEFT))
        };
        let unread = (name.ends_with(".rsr") && !named.contains(name))
            || (name.ends_with(".rsr.partial") && left());
        // One a reader still has open is left for a later removal.
        if unread && let Err(error) = std::fs::remove_file(entry.path()) {
            log::warn!("{}: {error}", entry.path().display());
        }
    }
    let _ = std::fs::remove_dir(&folder);
    drop(held);
    super::writer::remove_if_empty(directory);
}

/// The results files the manifests in `directory` name; `None` when one of
/// them could not be read.
fn named_in(directory: &Path) -> Option<HashSet<String>> {
    #[derive(Deserialize)]
    struct Named {
        #[serde(default)]
        results: Vec<KeptResults>,
    }
    let mut named = HashSet::new();
    for entry in std::fs::read_dir(directory).ok()? {
        let path = entry.ok()?.path();
        if path
            .to_str()
            .is_some_and(|name| name.ends_with(MANIFEST_SUFFIX))
        {
            let manifest = serde_json::from_slice::<Named>(&std::fs::read(&path).ok()?).ok()?;
            named.extend(manifest.results.iter().map(KeptResults::file_name));
        }
    }
    Some(named)
}
