//! Autosave for externally owned SPICE source files. A project checkpoint
//! keeps their references only. Drafts are private to a writer, and
//! recovering one edits the tabs, never the files.

use super::super::open_decks::{FileKey, OpenDecks};
use super::*;
use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use std::fs::{self, File};
use std::io::Write as _;
use std::time::{Duration, Instant};

/// The unsaved work of one file: its tab's text, and what the file was when
/// it was last read or written.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Edit {
    path: PathBuf,
    text: String,
    encoding: TextEncoding,
    line_ending: LineEnding,
    disk: DiskStamp,
    /// Whether the text holds edits, rather than what a file deleted on disk
    /// held.
    edited: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Draft {
    root: PathBuf,
    edits: Vec<Edit>,
}

#[derive(Debug, Clone)]
struct Lease {
    path: PathBuf,
    _lock: Arc<File>,
}

impl Lease {
    fn acquire(path: PathBuf) -> std::io::Result<Self> {
        let lease = path.with_extension("lock");
        let lock = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lease)?;
        lock.try_lock()?;
        Ok(Self {
            path,
            _lock: Arc::new(lock),
        })
    }

    fn retire(mut self) {
        // Discard must survive an immediate process exit. Limit the frame
        // to one local metadata operation while the writer lock is held.
        let tombstone = self.path.with_extension("discarded");
        if fs::rename(&self.path, &tombstone).is_ok() {
            self.path = tombstone;
        } else {
            let _ = fs::remove_file(&self.path);
        }
        super::jobs::cleanup(move || self.remove());
    }

    fn remove(self) {
        let _ = fs::remove_file(&self.path);
        let lock = self.path.with_extension("lock");
        drop(self);
        let _ = fs::remove_file(lock);
    }
}

use super::jobs::{Cancel, Job, JobError};

/// A generation is invisible to recovery until the owning frame accepts
/// it. A cancelled worker can only leave an unclaimed staging file.
#[derive(Debug)]
struct Generation {
    lease: Option<Lease>,
}

impl Drop for Generation {
    fn drop(&mut self) {
        if let Some(mut lease) = self.lease.take() {
            lease.path.set_extension("writing");
            super::jobs::cleanup(move || lease.remove());
        }
    }
}

impl Generation {
    /// Let recovery find the generation from now on.
    fn publish(mut self, messages: MessageCatalog) -> Result<Lease, String> {
        let lease = self
            .lease
            .take()
            .ok_or_else(|| messages.text(MessageId::NetlistDraftThrownAway))?;
        match fs::rename(lease.path.with_extension("writing"), &lease.path) {
            Ok(()) => Ok(lease),
            Err(error) => {
                self.lease = Some(lease);
                Err(messages.format(
                    MessageId::NetlistDraftNotKept,
                    &[("error", &error.to_string())],
                ))
            }
        }
    }
}

#[derive(Debug)]
enum Checkpoint {
    Found(Option<(Lease, Arc<Draft>)>),
    Written(Generation, Vec<(PathBuf, u64)>),
}

/// One edit read back, ready for its tab.
#[derive(Debug)]
struct Restored {
    /// The include it is of, or none for the deck's own file.
    include: Option<String>,
    /// The revision of the tab open on the file as it was read.
    seen: Option<u64>,
    /// The file as it stands on disk.
    file: OpenFile,
    /// The text the draft holds of it.
    text: RevisedText,
}

#[derive(Debug)]
struct Recovery {
    lease: Lease,
    restored: Vec<Restored>,
    /// The draft of the edits that could not be put back, once some were.
    left: Option<Result<Generation, JobError>>,
    /// Why each of those was not.
    refusals: Vec<String>,
}

/// The drafts of the unsaved work in every open deck on disk, one for each
/// deck, each kept and offered back on its own.
#[derive(Debug, Default, Clone)]
pub struct DeckDrafts {
    drafts: Vec<DeckDraft>,
}

impl DeckDrafts {
    /// Whether a deck's draft is offered back.
    pub fn offering(&self) -> bool {
        self.drafts.iter().any(DeckDraft::offering)
    }

    /// The files of the draft offered back.
    pub fn offered_paths(&self) -> impl Iterator<Item = &Path> {
        self.drafts
            .iter()
            .find(|draft| draft.offering())
            .into_iter()
            .flat_map(DeckDraft::offered_paths)
    }

    /// Retire every generation for which this editor holds the writer lock.
    pub fn discard_owned(&mut self) {
        for draft in &mut self.drafts {
            draft.discard_owned();
        }
    }

    /// Keep a draft of each open deck on disk holding unsaved work every
    /// `interval`, and look once for a draft a deck left behind as it opens,
    /// or as its file is found gone. A deck closed, or kept as text by the
    /// project, keeps no draft. Why a deck keeps none, for each deck where
    /// that was not told before.
    #[must_use]
    pub fn tick(
        &mut self,
        model: &Model,
        netlist: &NetlistDocumentState,
        interval: Duration,
        now: Instant,
        ctx: &egui::Context,
        messages: MessageCatalog,
    ) -> Vec<String> {
        let decks = &netlist.decks;
        let missing = |id: DeckId| {
            !decks.contains(id)
                && netlist.unreadable_decks.contains(&id)
                && netlist.missing_decks.contains(&id)
        };
        self.drafts.retain_mut(|draft| {
            let kept = match decks.get(draft.id) {
                Some(deck) => {
                    !draft.missing
                        && !deck.is_stored()
                        && deck.root.disk.is_some()
                        && deck.root.path == draft.root
                }
                None => draft.missing && missing(draft.id),
            };
            if !kept {
                draft.discard_owned();
            }
            kept
        });
        // A deck opened since takes a draft of its own, which looks first for
        // one the deck left behind.
        for deck in decks.iter() {
            if !deck.is_stored() && deck.root.disk.is_some() && !self.holds(deck.id) {
                let root = deck.root.path.clone();
                self.drafts.push(DeckDraft::new(deck.id, root, false));
            }
        }
        for id in &netlist.unreadable_decks {
            if missing(*id)
                && !self.holds(*id)
                && let Some(deck) = missing_deck_of(model, netlist, *id)
            {
                self.drafts.push(DeckDraft::new(*id, deck.path, true));
            }
        }
        let mut refusals = Vec::new();
        for draft in &mut self.drafts {
            if let Err(why) = draft.tick(decks, interval, now, ctx, messages)
                && draft.told.as_ref() != Some(&why)
            {
                draft.told = Some(why.clone());
                refusals.push(why);
            }
        }
        refusals
    }

    fn holds(&self, id: DeckId) -> bool {
        self.drafts.iter().any(|draft| draft.id == id)
    }

    /// The reader's answer to the draft offered back: restore its edits,
    /// let it go, or decide later.
    pub fn answer(
        &mut self,
        restore: Option<bool>,
        model: &mut Model,
        netlist: &mut NetlistDocumentState,
        documents: &mut HashSet<WorkspaceDocumentId>,
        runs: &mut RunsState,
        messages: MessageCatalog,
    ) -> Result<(), String> {
        match self.drafts.iter_mut().find(|draft| draft.offering()) {
            Some(draft) => draft.answer(restore, model, netlist, documents, runs, messages),
            None => Ok(()),
        }
    }

    /// Take each draft read back once its read is done. Why edits of one
    /// were not put back, for each such draft.
    #[must_use]
    pub fn poll_recovery(
        &mut self,
        model: &mut Model,
        netlist: &mut NetlistDocumentState,
        documents: &mut HashSet<WorkspaceDocumentId>,
        runs: &mut RunsState,
        messages: MessageCatalog,
    ) -> Vec<String> {
        self.drafts
            .iter_mut()
            .filter_map(|draft| {
                draft
                    .poll_recovery(model, netlist, documents, runs, messages)
                    .err()
            })
            .collect()
    }
}

/// The draft of one open deck's unsaved work, or the one a deck whose file
/// is gone left behind.
#[derive(Debug, Clone)]
struct DeckDraft {
    id: DeckId,
    root: PathBuf,
    /// Whether the deck stands missing: its draft is offered back, and
    /// nothing is kept of it.
    missing: bool,
    /// Whether a draft the deck left behind has still to be looked for.
    look: bool,
    armed: Option<Instant>,
    saved: Vec<(PathBuf, u64)>,
    own: Option<Lease>,
    offer: Option<(Lease, Arc<Draft>)>,
    job: Option<Job<Checkpoint>>,
    recovering: Option<Job<Recovery>>,
    /// Why no draft was kept, as it was told last: told again only once a
    /// draft was kept since.
    told: Option<String>,
}

/// Where the drafts of the deck at `root` are kept: one folder for one
/// file, however its path is spelled.
fn folder(root: &Path) -> Option<PathBuf> {
    let FileKey::Disk(path) = FileKey::disk(root) else {
        return None;
    };
    let digest = sha2::Sha256::digest(path.as_os_str().as_encoded_bytes());
    rspice_app_services::workbench::lifecycle::project_checkpoint::unsaved_root()
        .ok()
        .map(|home| home.join("deck-drafts").join(format!("{digest:x}")))
}

/// Write `draft` into the folder `dir`, unseen by recovery until its
/// generation is published.
fn write_generation(
    dir: &Path,
    draft: &Draft,
    cancel: &Cancel,
    messages: MessageCatalog,
) -> Result<Generation, JobError> {
    let not_kept = |error: &dyn std::fmt::Display| {
        messages.format(
            MessageId::NetlistDraftNotKept,
            &[("error", &error.to_string())],
        )
    };
    cancel.check()?;
    fs::create_dir_all(dir).map_err(|e| not_kept(&e))?;
    let path = dir.join(format!("{}.json", uuid::Uuid::new_v4()));
    let lease = Lease::acquire(path.clone()).map_err(|e| not_kept(&e))?;
    let temp = path.with_extension("writing");
    let result = (|| -> Result<(), JobError> {
        // serde emits many tiny writes. Buffer those before sync_all.
        let mut output =
            std::io::BufWriter::new(File::create_new(&temp).map_err(|e| not_kept(&e))?);
        serde_json::to_writer(&mut output, draft).map_err(|e| not_kept(&e))?;
        output
            .flush()
            .and_then(|_| output.get_ref().sync_all())
            .map_err(|e| not_kept(&e))?;
        drop(output);
        cancel.check()
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(temp);
        lease.remove();
        return Err(error);
    }
    Ok(Generation { lease: Some(lease) })
}

impl DeckDraft {
    fn new(id: DeckId, root: PathBuf, missing: bool) -> Self {
        Self {
            id,
            root,
            missing,
            look: true,
            armed: None,
            saved: Vec::new(),
            own: None,
            offer: None,
            job: None,
            recovering: None,
            told: None,
        }
    }

    fn offering(&self) -> bool {
        self.offer.is_some()
    }

    fn offered_paths(&self) -> impl Iterator<Item = &Path> {
        self.offer
            .iter()
            .flat_map(|(_, draft)| draft.edits.iter().map(|edit| edit.path.as_path()))
    }

    /// Retire only a generation for which this editor holds the writer lock.
    fn discard_owned(&mut self) {
        if let Some(lease) = self.own.take() {
            lease.retire();
        }
        if let Some(job) = self.job.take() {
            job.cancel();
        }
        if let Some(job) = self.recovering.take() {
            job.cancel();
        }
        self.saved.clear();
        self.armed = None;
    }

    /// The newest draft in `dir` of the deck at `root` that no editor
    /// holds, with what of it there is to put back. A deck that is
    /// `missing` opens from its own text alone, so a draft without it waits
    /// until the deck's file is found.
    fn look(root: &Path, missing: bool, dir: &Path) -> Option<(Lease, Arc<Draft>)> {
        let files = fs::read_dir(dir).ok()?;
        let mut files: Vec<_> = files
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|e| e == "json"))
            .collect();
        files.sort_by_cached_key(|p| {
            std::cmp::Reverse(p.metadata().and_then(|m| m.modified()).ok())
        });
        let root = FileKey::disk(root);
        for path in files {
            let Ok(lease) = Lease::acquire(path) else {
                continue;
            };
            let Ok(bytes) = fs::read(&lease.path) else {
                continue;
            };
            let Ok(mut draft) = serde_json::from_slice::<Draft>(&bytes) else {
                continue;
            };
            if FileKey::disk(&draft.root) != root {
                continue;
            }
            // The text of a deleted file with no edits in it is what the
            // file held: with the file back, there is nothing to put back.
            draft
                .edits
                .retain(|edit| edit.edited || !edit.path.exists());
            if draft.edits.is_empty() {
                lease.remove();
                continue;
            }
            if missing && !draft.edits.iter().any(|e| FileKey::disk(&e.path) == root) {
                continue;
            }
            return Some((lease, Arc::new(draft)));
        }
        None
    }

    fn checkpoint(
        deck: &DeckFiles,
        dir: &Path,
        cancel: &Cancel,
        messages: MessageCatalog,
    ) -> Result<Generation, JobError> {
        let draft = Draft {
            root: deck.root.path.clone(),
            edits: std::iter::once(&deck.root)
                .chain(&deck.includes)
                .filter(|file| file.holds_unsaved_work())
                .filter_map(|file| {
                    Some(Edit {
                        path: file.path.clone(),
                        text: file.text.as_str().to_owned(),
                        encoding: file.encoding,
                        line_ending: file.line_ending,
                        disk: file.disk.clone()?,
                        edited: file.dirty,
                    })
                })
                .collect(),
        };
        write_generation(dir, &draft, cancel, messages)
    }

    /// Take in what the look or checkpoint away from the frame came to, once
    /// it is done; `unsaved` is whether the deck holds work not on disk.
    fn poll_checkpoint(&mut self, unsaved: bool, messages: MessageCatalog) -> Result<(), String> {
        if let Some(outcome) = self.job.as_ref().and_then(Job::poll) {
            self.job = None;
            // A cancelled look or checkpoint is let go: nothing came of it
            // to take in or to tell.
            let outcome = match outcome {
                Ok(outcome) => outcome,
                Err(JobError::Cancelled) => return Ok(()),
                Err(error) => return Err(error.text(messages)),
            };
            match outcome {
                Checkpoint::Found(offer) => {
                    if !unsaved {
                        self.offer = offer;
                    }
                }
                Checkpoint::Written(generation, revisions) => {
                    let kept = generation.publish(messages)?;
                    if let Some(previous) = self.own.replace(kept) {
                        previous.retire();
                    }
                    self.saved = revisions;
                    self.told = None;
                }
            }
        }
        Ok(())
    }

    fn tick(
        &mut self,
        decks: &OpenDecks,
        interval: Duration,
        now: Instant,
        ctx: &egui::Context,
        messages: MessageCatalog,
    ) -> Result<(), String> {
        let unsaved = decks.files_of(self.id).any(OpenFile::holds_unsaved_work);
        if unsaved {
            self.look = false;
        }
        if self.look
            && let Some(dir) = folder(&self.root)
        {
            let (root, missing) = (self.root.clone(), self.missing);
            // With no worker free the look is asked for again next frame.
            self.job = Some(
                Job::start(move |_| Ok(Checkpoint::Found(Self::look(&root, missing, &dir))))
                    .map_err(|error| error.text(messages))?,
            );
            self.look = false;
        }
        self.poll_checkpoint(unsaved, messages)?;
        if self.offering() || self.recovering.is_some() {
            return Ok(());
        }
        if !unsaved {
            if self.armed.is_some() || self.own.is_some() {
                self.discard_owned();
            }
            return Ok(());
        }
        if interval.is_zero() || self.job.is_some() {
            return Ok(());
        }
        let elapsed = now.saturating_duration_since(*self.armed.get_or_insert(now));
        if elapsed < interval {
            ctx.request_repaint_after(interval - elapsed);
            return Ok(());
        }
        self.armed = Some(now);
        ctx.request_repaint_after(interval);
        let revisions: Vec<_> = decks
            .files_of(self.id)
            .filter(|file| file.holds_unsaved_work() && file.disk.is_some())
            .map(|file| (file.path.clone(), file.text.revision()))
            .collect();
        if revisions == self.saved {
            return Ok(());
        }
        let dir =
            folder(&self.root).ok_or_else(|| messages.text(MessageId::NetlistDraftNoFolder))?;
        let Some(snapshot) = decks.snapshot(self.id) else {
            return Ok(());
        };
        self.job = Some(
            Job::start(move |cancel| {
                let generation = Self::checkpoint(&snapshot, &dir, &cancel, messages)?;
                Ok(Checkpoint::Written(generation, revisions))
            })
            .map_err(|error| error.text(messages))?,
        );
        self.poll_checkpoint(unsaved, messages)
    }

    fn answer(
        &mut self,
        restore: Option<bool>,
        model: &mut Model,
        netlist: &mut NetlistDocumentState,
        documents: &mut HashSet<WorkspaceDocumentId>,
        runs: &mut RunsState,
        messages: MessageCatalog,
    ) -> Result<(), String> {
        let Some((lease, draft)) = self.offer.take() else {
            return Ok(());
        };
        if restore == Some(false) {
            lease.retire();
            return Ok(());
        }
        if restore.is_none() {
            return Ok(());
        }
        // The files open now, whichever deck their tabs show with.
        let open = netlist
            .decks
            .get(self.id)
            .map(|deck| (FileKey::disk(&deck.root.path), deck.root.clone()))
            .into_iter()
            .chain(
                netlist
                    .decks
                    .shared()
                    .map(|held| (held.key.clone(), held.file.clone())),
            )
            .collect::<Vec<_>>();
        let (held, edits) = (lease.clone(), Arc::clone(&draft));
        match Job::start(move |cancel| {
            Self::read_edits(held, Arc::unwrap_or_clone(edits), &open, &cancel, messages)
        }) {
            Ok(job) => self.recovering = Some(job),
            // No worker was free: the draft is offered again.
            Err(error) => {
                self.offer = Some((lease, draft));
                return Err(error.text(messages));
            }
        }
        drop((lease, draft));
        self.poll_recovery(model, netlist, documents, runs, messages)
    }

    /// Read the file of each edit of `draft` as it stands on disk, for its
    /// edit to be put back over it, each on its own. A file that is gone
    /// comes back with the text the draft holds, as a file deleted on disk.
    /// An edit whose file cannot be read, or whose tab among `open` holds
    /// other edits, is left in a draft of its own.
    fn read_edits(
        lease: Lease,
        draft: Draft,
        open: &[(FileKey, OpenFile)],
        cancel: &Cancel,
        messages: MessageCatalog,
    ) -> Result<Recovery, JobError> {
        let root = FileKey::disk(&draft.root);
        let mut restored = Vec::new();
        let mut left = Vec::new();
        let mut refusals = Vec::new();
        for edit in draft.edits {
            cancel.check()?;
            let key = FileKey::disk(&edit.path);
            let tab = open
                .iter()
                .find(|(open, _)| *open == key)
                .map(|(_, file)| file);
            if let Some(tab) = tab.filter(|tab| tab.dirty) {
                refusals.push(
                    messages.format(MessageId::NetlistDraftFileEdited, &[("name", &tab.name())]),
                );
                left.push(edit);
                continue;
            }
            let path = tab.map_or_else(|| edit.path.clone(), |tab| tab.path.clone());
            let gone = fs::metadata(&path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
            let mut file = if gone {
                OpenFile {
                    // With no tab to take back to, the text is the file's.
                    text: tab.map_or_else(|| edit.text.as_str().into(), |tab| tab.text.clone()),
                    path,
                    encoding: edit.encoding,
                    line_ending: edit.line_ending,
                    disk: Some(edit.disk.clone()),
                    pending_save: None,
                    dirty: edit.edited,
                    deleted: true,
                    disk_change: None,
                    digest: None,
                }
            } else {
                match read_file(&path, messages) {
                    Ok(file) => file,
                    Err(why) => {
                        refusals.push(why);
                        left.push(edit);
                        continue;
                    }
                }
            };
            if !gone && (!edit.edited || file.text.as_str() == edit.text) {
                continue;
            }
            if let Some(stamp) = &file.disk
                && stamp.bytes != edit.disk.bytes
            {
                file.disk_change = Some(Box::new(DiskChange {
                    text: file.text.clone(),
                    encoding: file.encoding,
                    line_ending: file.line_ending,
                    stamp: stamp.clone(),
                }));
            }
            restored.push(Restored {
                include: (key != root).then(|| file.key()),
                seen: tab.map(|tab| tab.text.revision()),
                file,
                text: edit.text.into(),
            });
        }
        let left = if left.is_empty() || restored.is_empty() {
            None
        } else {
            let dir = lease.path.parent().map(Path::to_path_buf);
            let rest = Draft {
                root: draft.root,
                edits: left,
            };
            dir.map(|dir| write_generation(&dir, &rest, cancel, messages))
        };
        Ok(Recovery {
            lease,
            restored,
            left,
            refusals,
        })
    }

    fn poll_recovery(
        &mut self,
        model: &mut Model,
        netlist: &mut NetlistDocumentState,
        documents: &mut HashSet<WorkspaceDocumentId>,
        runs: &mut RunsState,
        messages: MessageCatalog,
    ) -> Result<(), String> {
        let Some(result) = self.recovering.as_ref().and_then(Job::poll) else {
            return Ok(());
        };
        self.recovering = None;
        let Recovery {
            lease,
            restored,
            left,
            refusals,
        } = result.map_err(|error| error.text(messages))?;
        let refusal = (!refusals.is_empty()).then(|| {
            messages.format(
                MessageId::NetlistDraftNotAllRestored,
                &[("why", &refusals.join("; "))],
            )
        });
        // With nothing put back the draft stays as it is, for the next open.
        if restored.is_empty()
            && let Some(refusal) = refusal
        {
            return Err(refusal);
        }
        if !restored.is_empty() {
            self.put_back(model, netlist, documents, runs, restored, messages)?;
        }
        // The draft goes once every edit in it is in a tab, or in the draft
        // of what is left.
        let whole = match left {
            None => true,
            Some(left) => left
                .map_err(|error| error.text(messages))
                .and_then(|left| left.publish(messages))
                .is_ok(),
        };
        if whole {
            self.own = Some(lease);
        }
        refusal.map_or(Ok(()), Err)
    }

    /// Put `restored` in the tabs of the deck, opening the tabs that are not
    /// open and the deck itself when it stood missing. Nothing is put back
    /// when a tab changed since its file was read.
    fn put_back(
        &mut self,
        model: &mut Model,
        netlist: &mut NetlistDocumentState,
        documents: &mut HashSet<WorkspaceDocumentId>,
        runs: &mut RunsState,
        restored: Vec<Restored>,
        messages: MessageCatalog,
    ) -> Result<(), String> {
        let id = self.id;
        let unchanged = netlist.decks.contains(id) != self.missing
            && restored.iter().all(|edit| {
                let tab = netlist.decks.file(id, edit.include.as_deref());
                tab.map(|tab| tab.text.revision()) == edit.seen && !tab.is_some_and(|tab| tab.dirty)
            })
            && (!self.missing || restored.iter().any(|edit| edit.include.is_none()));
        if !unchanged {
            return Err(messages.text(MessageId::NetlistDraftDeckChanged));
        }
        let mut edits = Vec::new();
        // The deck's own file first: its includes open beside it.
        let (roots, includes): (Vec<_>, Vec<_>) = restored
            .into_iter()
            .partition(|edit| edit.include.is_none());
        for Restored {
            include,
            file,
            text,
            ..
        } in roots.into_iter().chain(includes)
        {
            edits.push(OwnedNetlistReplacement::of_texts(
                include.as_deref(),
                file.text.clone(),
                text,
                1,
            ));
            if let Some(tab) = netlist.decks.file_mut(id, include.as_deref()) {
                *tab = file;
            } else if include.is_none() {
                let deck = OpenDeck {
                    id,
                    root: file,
                    stored_files: None,
                    read_includes: Arc::from([]),
                    language_off: None,
                    indexed_anyway: false,
                };
                if netlist.front == NetlistTab::Deck(id) {
                    install_open_deck(model, netlist, documents, runs, deck);
                } else {
                    hold_open_deck(netlist, deck);
                }
                self.missing = false;
            } else {
                let key = FileKey::disk(&file.path);
                netlist.decks.open_include(id, key, file);
            }
            if let Some(key) = include {
                documents.insert(WorkspaceDocumentId::NetlistDependency {
                    root: deck_tab_id(netlist.decks.holder(id, &key).unwrap_or(id)),
                    logical_identity: key,
                });
            }
        }
        super::super::netlist_document::apply_deck_replacements_as(
            model,
            netlist,
            id,
            edits,
            messages.text(MessageId::NetlistRestoredEditsStep),
        )
        .map(|_| ())
        .map_err(|error| error.text(messages))
    }
}

#[cfg(test)]
mod tests;
