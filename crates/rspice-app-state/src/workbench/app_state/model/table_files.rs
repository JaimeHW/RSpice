//! The table files the design's sources and the project's stimuli name, as
//! they were last looked at.
//!
//! Whether a kept run is out of date, and whether a stimulus's picture is, is
//! asked on every frame, and part of the answer is what each table file holds.
//! A folder on a drive that does not answer holds whoever asks it for seconds,
//! so no frame asks the disk: the files are looked at on a thread of their own
//! once one is named, when the window is come back to, when a stimulus is
//! opened and when a run ends. A run reads its files itself.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use super::Model;
use crate::product::ContentDigest;
use crate::simulation::stimulus_realize::named_data_file;
use crate::simulation::table_route::{named_file_digest, resolved};

/// What each file held, by its path; nothing for one that was not there.
type Found = BTreeMap<String, Option<ContentDigest>>;

/// What the last look at the table files found.
#[derive(Debug, Clone, Default)]
pub struct TableFiles {
    found: Found,
    /// The files asked about that no look has been at.
    unseen: RefCell<BTreeSet<String>>,
    stamp: u64,
    changes: u64,
    /// The stimulus library, by its stamp, and the data folder whose files
    /// have been asked about.
    library: Option<(u64, Option<PathBuf>)>,
    /// What the look under way will have found, if one is.
    looking: Option<Arc<OnceLock<Found>>>,
    /// Whether another look was asked for while one was under way.
    again: bool,
}

impl TableFiles {
    /// What the file at `path` held when it was last looked at. One not
    /// looked at yet is noted, and the next frame starts a look at it.
    pub(in crate::workbench::app_state) fn digest(&self, path: &str) -> Option<ContentDigest> {
        self.found.get(path).copied().unwrap_or_else(|| {
            self.unseen.borrow_mut().insert(path.to_owned());
            None
        })
    }

    /// Whether a file was asked about that no look has been at yet.
    pub(in crate::workbench::app_state) fn has_unseen(&self) -> bool {
        !self.unseen.borrow().is_empty()
    }

    /// Moves when a look finds a file other than the last one did.
    pub(in crate::workbench::app_state) const fn stamp(&self) -> u64 {
        self.stamp
    }

    /// Moves when a look finds that a file looked at before has changed.
    pub(in crate::workbench::app_state) const fn changes(&self) -> u64 {
        self.changes
    }

    fn paths(&self) -> BTreeSet<String> {
        let known = self.found.keys().cloned();
        known.chain(self.unseen.borrow().iter().cloned()).collect()
    }

    fn take_in(&mut self, found: Found) {
        self.unseen
            .get_mut()
            .retain(|path| !found.contains_key(path));
        if self.found == found {
            return;
        }
        self.stamp = rspice_vocabulary::stamped::issue();
        let known = |(path, held)| found.get(path) == Some(held);
        if !self.found.iter().all(known) {
            self.changes = self.stamp;
        }
        self.found = found;
    }
}

fn look(paths: BTreeSet<String>) -> Found {
    paths
        .into_iter()
        .map(|path| {
            let held = named_file_digest(&path);
            (path, held)
        })
        .collect()
}

impl Model {
    /// Start looking at every table file the design has named again, beside
    /// the frames. [`Self::follow_table_files_look`] takes what it finds.
    pub fn start_looking_at_table_files(&mut self) {
        let files = &mut self.table_files;
        if files.looking.is_some() {
            files.again = true;
            return;
        }
        let paths = files.paths();
        if paths.is_empty() {
            return;
        }
        let found = Arc::new(OnceLock::new());
        files.looking = Some(Arc::clone(&found));
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (on, named) = (Arc::clone(&found), paths.clone());
            let started = std::thread::Builder::new()
                .name("table-file-look".to_owned())
                .spawn(move || {
                    let _ = on.set(look(named));
                });
            if started.is_ok() {
                return;
            }
        }
        // Where no thread can be had, the caller looks.
        let _ = found.set(look(paths));
    }

    /// Ask about each file a stimulus of the project names, once per change
    /// of the library.
    fn note_stimulus_tables(&mut self) {
        let content = &self.workspace.content;
        let folder = content.project.data_root();
        let stamp = content.stimulus_library.stamp();
        let noted = |(library, root): &(u64, Option<PathBuf>)| {
            *library == stamp && root.as_deref() == folder
        };
        if self.table_files.library.as_ref().is_some_and(noted) {
            return;
        }
        for record in content.stimulus_library.definitions() {
            if let Some(named) =
                named_data_file(record.component_type(), &record.value, &record.params)
            {
                let _ = self.table_files.digest(&resolved(&named, folder));
            }
        }
        self.table_files.library = Some((stamp, folder.map(PathBuf::from)));
    }

    /// Take what the look under way found, once it is done, and start one
    /// where the design or a stimulus has named a file no look has been at.
    /// Whether one is under way.
    pub fn follow_table_files_look(&mut self) -> bool {
        self.note_stimulus_tables();
        let files = &mut self.table_files;
        if let Some(looking) = &files.looking {
            let Some(found) = looking.get().cloned() else {
                return true;
            };
            files.looking = None;
            files.take_in(found);
        }
        if std::mem::take(&mut files.again) || files.has_unseen() {
            self.start_looking_at_table_files();
        }
        self.table_files.looking.is_some()
    }

    /// Look at every table file the design has named and wait for what is
    /// found.
    #[cfg(any(test, feature = "test-support"))]
    pub fn look_at_table_files(&mut self) {
        self.note_stimulus_tables();
        let found = look(self.table_files.paths());
        self.table_files.take_in(found);
    }
}
