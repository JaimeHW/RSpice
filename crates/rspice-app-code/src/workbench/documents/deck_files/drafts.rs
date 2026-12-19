//! Autosave for externally owned SPICE source files. A project checkpoint
//! keeps their references only. Drafts are private to a writer, and
//! recovering one edits the tabs, never the files.

use super::*;
use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use std::fs::{self, File};
use std::io::Write as _;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Edit {
    path: PathBuf,
    baseline: [u8; 32],
    text: String,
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

#[derive(Debug)]
enum Checkpoint {
    Found(Option<(Lease, Draft)>),
    Written(Generation, Vec<(PathBuf, u64)>),
}

#[derive(Debug)]
struct Recovery {
    lease: Lease,
    original: DeckFiles,
    restored: DeckFiles,
    edits: Vec<OwnedNetlistReplacement>,
    tabs: Vec<WorkspaceDocumentId>,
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
    /// `interval`, and look once for a draft a deck left behind as it opens.
    /// A deck closed, or kept as text by the project, keeps no draft.
    pub fn tick(
        &mut self,
        decks: &crate::workbench::documents::open_decks::OpenDecks,
        interval: Duration,
        now: Instant,
        ctx: &egui::Context,
        messages: MessageCatalog,
    ) -> Result<(), String> {
        let drafted = |id: DeckId| {
            decks
                .get(id)
                .is_some_and(|deck| !deck.is_stored() && deck.root.disk.is_some())
        };
        self.drafts.retain_mut(|draft| {
            let kept = draft.root.as_ref().is_some_and(|(id, _)| drafted(*id));
            if !kept {
                draft.discard_owned();
            }
            kept
        });
        for draft in &mut self.drafts {
            if let Some(id) = draft.root.as_ref().map(|(id, _)| *id) {
                draft.tick(decks, id, interval, now, ctx, messages)?;
            }
        }
        // A deck opened since takes a draft of its own, which looks first for
        // one the deck left behind.
        for deck in decks.iter() {
            let held = self
                .drafts
                .iter()
                .any(|draft| draft.root.as_ref().is_some_and(|(id, _)| *id == deck.id));
            if drafted(deck.id) && !held {
                let mut draft = DeckDraft::default();
                draft.tick(decks, deck.id, interval, now, ctx, messages)?;
                self.drafts.push(draft);
            }
        }
        Ok(())
    }

    /// The reader's answer to the draft offered back: restore its edits,
    /// let it go, or decide later.
    pub fn answer(
        &mut self,
        restore: Option<bool>,
        model: &mut Model,
        netlist: &mut NetlistDocumentState,
        documents: &mut HashSet<WorkspaceDocumentId>,
        messages: MessageCatalog,
    ) -> Result<(), String> {
        match self.drafts.iter_mut().find(|draft| draft.offering()) {
            Some(draft) => draft.answer(restore, model, netlist, documents, messages),
            None => Ok(()),
        }
    }

    /// Take each draft read back once its read is done.
    pub fn poll_recovery(
        &mut self,
        model: &mut Model,
        netlist: &mut NetlistDocumentState,
        documents: &mut HashSet<WorkspaceDocumentId>,
        messages: MessageCatalog,
    ) -> Result<(), String> {
        for draft in &mut self.drafts {
            draft.poll_recovery(model, netlist, documents, messages)?;
        }
        Ok(())
    }
}

/// The draft of one open deck's unsaved work.
#[derive(Debug, Default, Clone)]
struct DeckDraft {
    root: Option<(DeckId, PathBuf)>,
    armed: Option<Instant>,
    saved: Vec<(PathBuf, u64)>,
    own: Option<Lease>,
    offer: Option<(Lease, Draft)>,
    job: Option<Job<Checkpoint>>,
    recovering: Option<Job<Recovery>>,
}

fn folder(root: &Path) -> Option<PathBuf> {
    // A restored workspace and a picker can spell the same Windows path
    // using different separators. Hash the component spelling in both cases.
    let normalized: PathBuf = root.components().collect();
    let digest = sha2::Sha256::digest(normalized.as_os_str().as_encoded_bytes());
    rspice_app_services::workbench::lifecycle::project_checkpoint::unsaved_root()
        .ok()
        .map(|home| home.join("deck-drafts").join(format!("{digest:x}")))
}

impl DeckDraft {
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

    fn look(root: &Path, dir: &Path) -> Option<(Lease, Draft)> {
        let files = fs::read_dir(dir).ok()?;
        let mut files: Vec<_> = files
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|e| e == "json"))
            .collect();
        files.sort_by_cached_key(|p| {
            std::cmp::Reverse(p.metadata().and_then(|m| m.modified()).ok())
        });
        for path in files {
            let Ok(lease) = Lease::acquire(path) else {
                continue;
            };
            let Ok(bytes) = fs::read(&lease.path) else {
                continue;
            };
            let Ok(draft) = serde_json::from_slice::<Draft>(&bytes) else {
                continue;
            };
            if draft.root == root && !draft.edits.is_empty() {
                return Some((lease, draft));
            }
        }
        None
    }

    fn checkpoint(
        deck: DeckFiles,
        dir: PathBuf,
        cancel: Cancel,
        messages: MessageCatalog,
    ) -> Result<Generation, JobError> {
        let not_kept = |error: &dyn std::fmt::Display| {
            messages.format(
                MessageId::NetlistDraftNotKept,
                &[("error", &error.to_string())],
            )
        };
        let draft = Draft {
            root: deck.root.path.clone(),
            edits: std::iter::once(&deck.root)
                .chain(&deck.includes)
                .filter(|f| f.dirty)
                .filter_map(|file| {
                    Some(Edit {
                        path: file.path.clone(),
                        text: file.text.as_str().to_owned(),
                        baseline: file.disk.as_ref()?.bytes,
                    })
                })
                .collect(),
        };
        cancel.check()?;
        fs::create_dir_all(&dir).map_err(|e| not_kept(&e))?;
        let path = dir.join(format!("{}.json", uuid::Uuid::new_v4()));
        let lease = Lease::acquire(path.clone()).map_err(|e| not_kept(&e))?;
        let temp = path.with_extension("writing");
        let result = (|| -> Result<(), JobError> {
            // serde emits many tiny writes. Buffer those before sync_all.
            let mut output =
                std::io::BufWriter::new(File::create_new(&temp).map_err(|e| not_kept(&e))?);
            serde_json::to_writer(&mut output, &draft).map_err(|e| not_kept(&e))?;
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

    /// Take in what the look or checkpoint away from the frame came to, once
    /// it is done; `unsaved` is whether the deck holds edits not yet saved.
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
                Checkpoint::Written(mut generation, revisions) => {
                    let lease = generation
                        .lease
                        .as_ref()
                        .ok_or_else(|| messages.text(MessageId::NetlistDraftThrownAway))?;
                    fs::rename(lease.path.with_extension("writing"), &lease.path).map_err(
                        |error| {
                            messages.format(
                                MessageId::NetlistDraftNotKept,
                                &[("error", &error.to_string())],
                            )
                        },
                    )?;
                    if let Some(previous) = self.own.take() {
                        previous.retire();
                    }
                    self.own = generation.lease.take();
                    self.saved = revisions;
                }
            }
        }
        Ok(())
    }

    fn tick(
        &mut self,
        decks: &crate::workbench::documents::open_decks::OpenDecks,
        id: DeckId,
        interval: Duration,
        now: Instant,
        ctx: &egui::Context,
        messages: MessageCatalog,
    ) -> Result<(), String> {
        let Some(deck) = decks
            .get(id)
            .filter(|d| !d.is_stored() && d.root.disk.is_some())
        else {
            self.discard_owned();
            *self = Self::default();
            return Ok(());
        };
        if !self
            .root
            .as_ref()
            .is_some_and(|(id, path)| *id == deck.id && *path == deck.root.path)
        {
            self.discard_owned();
            let root = deck.root.path.clone();
            *self = Self {
                root: Some((deck.id, root.clone())),
                ..Default::default()
            };
            if decks.unsaved(deck.id).is_none()
                && let Some(dir) = folder(&root)
            {
                self.job = Some(
                    Job::start(move |_| Ok(Checkpoint::Found(Self::look(&root, &dir))))
                        .map_err(|error| error.text(messages))?,
                );
            }
        }
        let unsaved = decks.unsaved(deck.id).is_some();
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
        let files = || {
            decks
                .files_of(deck.id)
                .filter(|file| file.dirty && file.disk.is_some())
        };
        let revisions: Vec<_> = files()
            .map(|file| (file.path.clone(), file.text.revision()))
            .collect();
        if revisions == self.saved {
            return Ok(());
        }
        let dir = folder(&deck.root.path)
            .ok_or_else(|| messages.text(MessageId::NetlistDraftNoFolder))?;
        let Some(snapshot) = decks.snapshot(deck.id) else {
            return Ok(());
        };
        self.job = Some(
            Job::start(move |cancel| {
                let generation = Self::checkpoint(snapshot, dir, cancel, messages)?;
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
        let original = netlist
            .decks
            .iter()
            .find(|d| d.root.path == draft.root && netlist.decks.unsaved(d.id).is_none())
            .and_then(|d| netlist.decks.snapshot(d.id))
            .ok_or_else(|| messages.text(MessageId::NetlistDraftDeckChanged))?;
        self.recovering = Some(
            Job::start(move |_| Ok(Self::read_edits(lease, draft, original, messages)?))
                .map_err(|error| error.text(messages))?,
        );
        self.poll_recovery(model, netlist, documents, messages)
    }

    fn read_edits(
        lease: Lease,
        draft: Draft,
        original: DeckFiles,
        messages: MessageCatalog,
    ) -> Result<Recovery, String> {
        let mut deck = original.clone();
        let mut edits = Vec::new();
        let mut tabs = Vec::new();
        for edit in draft.edits {
            let root = edit.path == draft.root;
            let mut file = read_file(&edit.path, messages)?;
            if file.text.as_str() == edit.text {
                continue;
            }
            if let Some(stamp) = &file.disk
                && stamp.bytes != edit.baseline
            {
                file.disk_change = Some(Box::new(DiskChange {
                    text: file.text.clone(),
                    encoding: file.encoding,
                    line_ending: file.line_ending,
                    stamp: stamp.clone(),
                }));
            }
            let key = (!root).then(|| file.key());
            edits.push(OwnedNetlistReplacement::of_texts(
                key.as_deref(),
                file.text.clone(),
                edit.text.into(),
                1,
            ));
            if let Some(key) = key {
                tabs.push(WorkspaceDocumentId::NetlistDependency {
                    root: deck.tab_id(),
                    logical_identity: key.clone(),
                });
                if let Some(open) = deck.file_mut(Some(&key)) {
                    *open = file;
                } else {
                    deck.includes.push(file);
                }
            } else {
                deck.root = file;
            }
        }
        Ok(Recovery {
            lease,
            original,
            restored: deck,
            edits,
            tabs,
        })
    }

    fn poll_recovery(
        &mut self,
        model: &mut Model,
        netlist: &mut NetlistDocumentState,
        documents: &mut HashSet<WorkspaceDocumentId>,
        messages: MessageCatalog,
    ) -> Result<(), String> {
        let Some(result) = self.recovering.as_ref().and_then(Job::poll) else {
            return Ok(());
        };
        self.recovering = None;
        let Recovery {
            lease,
            original,
            restored,
            edits,
            tabs,
        } = result.map_err(|error| error.text(messages))?;
        if !netlist
            .decks
            .snapshot(original.id)
            .is_some_and(|now| now.same_revision(&original) && now.unsaved().is_none())
        {
            return Err(messages.text(MessageId::NetlistDraftDeckChanged));
        }
        let deck = restored.id;
        netlist.decks.put(restored);
        if let Err(error) = super::super::netlist_document::apply_deck_replacements_as(
            model,
            netlist,
            deck,
            edits,
            messages.text(MessageId::NetlistRestoredEditsStep),
        ) {
            netlist.decks.put(original);
            return Err(error.text(messages));
        }
        documents.extend(tabs);
        self.own = Some(lease);
        Ok(())
    }
}
