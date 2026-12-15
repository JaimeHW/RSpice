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

    fn retire(self) {
        let _ = fs::remove_file(&self.path);
        let lock = self.path.with_extension("lock");
        drop(self);
        let _ = fs::remove_file(lock);
    }
}

#[derive(Debug, Default, Clone)]
pub struct DeckDrafts {
    root: PathBuf,
    armed: Option<Instant>,
    saved: Vec<(PathBuf, u64)>,
    own: Option<Lease>,
    offer: Option<(Lease, Draft)>,
}

fn folder(root: &Path) -> Option<PathBuf> {
    let digest = sha2::Sha256::digest(root.as_os_str().as_encoded_bytes());
    rspice_app_services::workbench::lifecycle::project_checkpoint::unsaved_root()
        .ok()
        .map(|home| home.join("deck-drafts").join(format!("{digest:x}")))
}

impl DeckDrafts {
    pub fn offering(&self) -> bool {
        self.offer.is_some()
    }

    pub fn offered_paths(&self) -> impl Iterator<Item = &Path> {
        self.offer
            .iter()
            .flat_map(|(_, draft)| draft.edits.iter().map(|edit| edit.path.as_path()))
    }

    /// Retire only a generation for which this editor holds the writer lock.
    pub fn discard_owned(&mut self) {
        if let Some(lease) = self.own.take() {
            lease.retire();
        }
        self.saved.clear();
        self.armed = None;
    }

    fn look(&mut self, deck: &OpenDeck, dir: &Path) {
        let Ok(files) = fs::read_dir(dir) else {
            return;
        };
        let mut files: Vec<_> = files
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|e| e == "json"))
            .collect();
        files.sort_by_key(|p| std::cmp::Reverse(p.metadata().and_then(|m| m.modified()).ok()));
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
            if draft.root == self.root && !draft.edits.is_empty() && deck.unsaved().is_none() {
                self.offer = Some((lease, draft));
                break;
            }
        }
    }

    pub fn tick(
        &mut self,
        deck: Option<&OpenDeck>,
        interval: Duration,
        now: Instant,
        ctx: &egui::Context,
    ) -> Result<(), String> {
        let Some(deck) = deck.filter(|d| !d.is_stored() && d.root.disk.is_some()) else {
            self.discard_owned();
            *self = Self::default();
            return Ok(());
        };
        if self.root != deck.root.path {
            self.discard_owned();
            *self = Self {
                root: deck.root.path.clone(),
                ..Default::default()
            };
            if let Some(dir) = folder(&self.root) {
                self.look(deck, &dir);
            }
        }
        if self.offering() {
            return Ok(());
        }
        if deck.unsaved().is_none() {
            self.discard_owned();
            return Ok(());
        }
        if interval.is_zero() {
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
            std::iter::once(&deck.root)
                .chain(&deck.includes)
                .filter(|file| file.dirty && file.disk.is_some())
        };
        let revisions: Vec<_> = files()
            .map(|file| (file.path.clone(), file.text.revision()))
            .collect();
        if revisions == self.saved {
            return Ok(());
        }
        let draft = Draft {
            root: self.root.clone(),
            edits: files()
                .filter_map(|file| {
                    Some(Edit {
                        path: file.path.clone(),
                        text: file.text.as_str().to_owned(),
                        baseline: file.disk.as_ref()?.bytes,
                    })
                })
                .collect(),
        };
        let dir = folder(&self.root).ok_or("No local folder for deck recovery.")?;
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let path = dir.join(format!("{}.json", uuid::Uuid::new_v4()));
        let lease = Lease::acquire(path.clone()).map_err(|e| e.to_string())?;
        let temp = path.with_extension("writing");
        let mut file = File::create_new(&temp).map_err(|e| e.to_string())?;
        serde_json::to_writer(&mut file, &draft).map_err(|e| e.to_string())?;
        file.flush()
            .and_then(|_| file.sync_all())
            .map_err(|e| e.to_string())?;
        drop(file);
        fs::rename(&temp, &path).map_err(|e| e.to_string())?;
        if let Some(previous) = self.own.replace(lease) {
            previous.retire();
        }
        self.saved = revisions;
        Ok(())
    }

    pub fn answer(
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
        let mut deck = netlist
            .open_deck
            .clone()
            .filter(|d| d.root.path == draft.root && d.unsaved().is_none())
            .ok_or("The deck changed before recovery. Reopen it to review the draft.")?;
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
        netlist.open_deck = Some(deck);
        super::super::netlist_document::apply_deck_replacements(model, netlist, edits)
            .map_err(|error| error.text(messages))?;
        documents.extend(tabs);
        self.own = Some(lease);
        Ok(())
    }
}
