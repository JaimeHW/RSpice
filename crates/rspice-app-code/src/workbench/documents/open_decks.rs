//! The decks open on the Netlist page, each with a tab, in the order the
//! tabs show them, and the include files opened beside them, each held
//! once however many decks read it.

use std::path::{Component, Path, PathBuf};

use super::deck_files::{DeckFiles, OpenDeck, OpenFile, ReadInclude};
use super::netlist_document::ParkedCheck;
use crate::state::DeckId;

/// What an include file open on the page is, whichever path names it: a
/// file on disk by where it is, a file kept with a deck the project keeps
/// as text by that deck and its path from the deck. Two paths that spell
/// one file go by one key, told from the paths alone, with no look at the
/// disk.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FileKey {
    /// A file on disk, by its whole path with `.` and `..` read and, on
    /// Windows, in one case.
    Disk(PathBuf),
    /// A file kept with the deck `DeckId`, by its path from the deck.
    Kept(DeckId, String),
}

impl FileKey {
    /// The key of the file at `path` opened from `deck`: kept with it when
    /// the project keeps the deck as text.
    #[must_use]
    pub fn of(deck: &OpenDeck, path: &Path) -> Self {
        if deck.is_stored() {
            return Self::Kept(deck.id, rspice_design::deck::stored_file_path(path));
        }
        Self::disk(path)
    }

    /// The key of the file on disk at `path`.
    #[must_use]
    pub fn disk(path: &Path) -> Self {
        let whole = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let mut plain = PathBuf::new();
        for part in whole.components() {
            match part {
                Component::CurDir => {}
                Component::ParentDir => {
                    plain.pop();
                }
                part => plain.push(part),
            }
        }
        let spelled = plain.to_string_lossy();
        let spelled = spelled
            .strip_prefix(r"\\?\UNC\")
            .map(|share| format!(r"\\{share}"))
            .or_else(|| spelled.strip_prefix(r"\\?\").map(str::to_owned))
            .unwrap_or_else(|| spelled.clone().into_owned());
        Self::Disk(PathBuf::from(if cfg!(windows) {
            spelled.to_lowercase()
        } else {
            spelled
        }))
    }
}

/// An include file open on the page: the file, its key, and the deck its
/// tab shows with, which the file's language features read it in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedFile {
    pub key: FileKey,
    pub deck: DeckId,
    pub file: OpenFile,
}

impl SharedFile {
    /// Only disk files can be shared between decks.
    fn in_disk_reads(&self, reads: &[ReadInclude]) -> bool {
        matches!(self.key, FileKey::Disk(_))
            && reads.iter().any(|read| self.file.matches_read(read))
    }
}

/// The decks open on the Netlist page, in the order their tabs show them,
/// and the include files opened beside them, each held once.
#[derive(Debug, Clone, Default)]
pub struct OpenDecks {
    decks: Vec<OpenDeck>,
    files: Vec<SharedFile>,
    /// What each deck behind the tab in front parked as its tab left the
    /// front, by deck.
    parked: Vec<(DeckId, Box<ParkedCheck>)>,
}

impl OpenDecks {
    /// Whether no deck is open.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.decks.is_empty()
    }

    /// How many decks are open.
    #[must_use]
    pub fn len(&self) -> usize {
        self.decks.len()
    }

    /// The open decks, in the order their tabs show them.
    pub fn iter(&self) -> std::slice::Iter<'_, OpenDeck> {
        self.decks.iter()
    }

    /// The open decks, to change, in the order their tabs show them.
    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, OpenDeck> {
        self.decks.iter_mut()
    }

    /// The deck whose tab shows first.
    #[must_use]
    pub fn first(&self) -> Option<&OpenDeck> {
        self.decks.first()
    }

    /// The deck whose tab shows first, to change.
    pub fn first_mut(&mut self) -> Option<&mut OpenDeck> {
        self.decks.first_mut()
    }

    /// The open deck `id`.
    #[must_use]
    pub fn get(&self, id: DeckId) -> Option<&OpenDeck> {
        self.decks.iter().find(|deck| deck.id == id)
    }

    /// The open deck `id`, to change.
    pub fn get_mut(&mut self, id: DeckId) -> Option<&mut OpenDeck> {
        self.decks.iter_mut().find(|deck| deck.id == id)
    }

    /// Whether the deck `id` is open.
    #[must_use]
    pub fn contains(&self, id: DeckId) -> bool {
        self.get(id).is_some()
    }

    /// Hold `deck` open with the files opened beside it: in the place of
    /// the deck of its id, and of the files that showed with that one, when
    /// it is open, else after the others. A file of it another deck holds
    /// open already stays as that deck holds it, edits and all.
    pub fn put(&mut self, deck: impl Into<DeckFiles>) {
        let DeckFiles { deck, includes } = deck.into();
        let id = deck.id;
        let at = self.decks.iter().position(|open| open.id == id);
        self.files.retain(|held| held.deck != id);
        for file in includes {
            let key = FileKey::of(&deck, &file.path);
            if !self.files.iter().any(|held| held.key == key) {
                self.files.push(SharedFile {
                    key,
                    deck: id,
                    file,
                });
            }
        }
        match at {
            Some(at) => self.decks[at] = deck,
            None => self.decks.push(deck),
        }
    }

    /// Let go of the deck `id` and of the files that show with it, which
    /// are returned when it was open.
    pub fn remove(&mut self, id: DeckId) -> Option<DeckFiles> {
        let at = self.decks.iter().position(|deck| deck.id == id)?;
        let deck = self.decks.remove(at);
        self.parked.retain(|(parked, _)| *parked != id);
        let (with_it, others) = std::mem::take(&mut self.files)
            .into_iter()
            .partition::<Vec<_>, _>(|held| held.deck == id);
        self.files = others;
        Some(DeckFiles {
            deck,
            includes: with_it.into_iter().map(|held| held.file).collect(),
        })
    }

    /// Park `check` with the open deck `id`, in place of what it parked
    /// before.
    pub(crate) fn park(&mut self, id: DeckId, check: Box<ParkedCheck>) {
        if !self.contains(id) {
            return;
        }
        self.parked.retain(|(parked, _)| *parked != id);
        self.parked.push((id, check));
    }

    /// Take back what the deck `id` parked.
    pub(crate) fn unpark(&mut self, id: DeckId) -> Option<Box<ParkedCheck>> {
        let at = self.parked.iter().position(|(parked, _)| *parked == id)?;
        Some(self.parked.remove(at).1)
    }

    /// What the deck `id` parked.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn parked(&self, id: DeckId) -> Option<&ParkedCheck> {
        self.parked
            .iter()
            .find(|(parked, _)| *parked == id)
            .map(|(_, check)| &**check)
    }

    /// Each deck but `id` whose parked check holds its indexes, with the
    /// bytes they were weighed at.
    pub(crate) fn parked_indexes(&self, id: DeckId) -> impl Iterator<Item = (DeckId, u64)> + '_ {
        self.parked
            .iter()
            .filter(move |(parked, check)| *parked != id && check.holds_indexes())
            .map(|(parked, check)| (*parked, check.deck_bytes()))
    }

    /// Let go of the indexes the deck `id` parked, keeping its findings.
    pub(crate) fn drop_parked_indexes(&mut self, id: DeckId) {
        if let Some((_, check)) = self.parked.iter_mut().find(|(parked, _)| *parked == id) {
            check.drop_indexes();
        }
    }

    /// Move each include file on disk that shows with the deck `id` and that
    /// another open deck's last check read to that deck, to show with it
    /// from now on: the files moved, by name, each with the deck it moved to.
    pub fn hand_over(&mut self, id: DeckId) -> Vec<(String, DeckId)> {
        let mut moved = Vec::new();
        for at in 0..self.files.len() {
            let held = &self.files[at];
            if held.deck != id {
                continue;
            }
            if let Some(reader) = self.reader_besides(id, held) {
                self.files[at].deck = reader;
                moved.push((self.files[at].file.key(), reader));
            }
        }
        moved
    }

    /// Whether the include file on disk the deck `id` names `key` is read
    /// by another open deck too, as that deck's last check read it.
    #[must_use]
    pub fn read_elsewhere(&self, id: DeckId, key: &str) -> bool {
        self.files
            .iter()
            .find(|held| Self::names(held, id, key))
            .is_some_and(|held| self.reader_besides(id, held).is_some())
    }

    /// Another open deck than `id` whose last check read `held`, a file on
    /// disk.
    fn reader_besides(&self, id: DeckId, held: &SharedFile) -> Option<DeckId> {
        self.decks
            .iter()
            .find(|deck| deck.id != id && held.in_disk_reads(&deck.read_includes))
            .map(|deck| deck.id)
    }

    /// Let go of every open deck, which are returned with their files.
    pub fn take_all(&mut self) -> Vec<DeckFiles> {
        let ids = self.decks.iter().map(|deck| deck.id).collect::<Vec<_>>();
        ids.into_iter().filter_map(|id| self.remove(id)).collect()
    }

    /// The deck `id` with the files that show with it, as they are now:
    /// what a worker reads away from the frame. Their texts are shared, not
    /// copied.
    #[must_use]
    pub fn snapshot(&self, id: DeckId) -> Option<DeckFiles> {
        Some(DeckFiles {
            deck: self.get(id)?.clone(),
            includes: self.includes_of(id).cloned().collect(),
        })
    }

    /// The deck whose tab shows first with the files that show with it, as
    /// [`Self::snapshot`] takes them: what a test reads.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn first_snapshot(&self) -> Option<DeckFiles> {
        self.snapshot(self.decks.first()?.id)
    }

    /// The deck `id` with every include file open, whichever deck it shows
    /// with, as they are now: what a run of the deck reads of them, away
    /// from the frame. Their texts are shared, not copied.
    #[must_use]
    pub fn reading_all(&self, id: DeckId) -> Option<DeckFiles> {
        Some(DeckFiles {
            deck: self.get(id)?.clone(),
            includes: self.files.iter().map(|held| held.file.clone()).collect(),
        })
    }

    /// The deck `id`'s own file, by no include, then every include file
    /// open by its name, to change: the files a run of the deck may read.
    pub fn run_files_mut(
        &mut self,
        id: DeckId,
    ) -> impl Iterator<Item = (Option<String>, &mut OpenFile)> + '_ {
        self.decks
            .iter_mut()
            .filter(move |deck| deck.id == id)
            .map(|deck| (None, &mut deck.root))
            .chain(
                self.files
                    .iter_mut()
                    .map(|held| (Some(held.file.key()), &mut held.file)),
            )
    }

    /// The file on disk at `path` open on the page: the include file named
    /// `include`, or with none the deck whose own file it is.
    pub fn file_at_mut(&mut self, include: Option<&str>, path: &Path) -> Option<&mut OpenFile> {
        match include {
            Some(key) => self
                .files
                .iter_mut()
                .filter(|held| matches!(held.key, FileKey::Disk(_)))
                .map(|held| &mut held.file)
                .find(|file| file.key() == key && file.path == path),
            None => self
                .decks
                .iter_mut()
                .map(|deck| &mut deck.root)
                .find(|file| file.path == path),
        }
    }

    /// The open file whose save under way is the one numbered `save`.
    pub(crate) fn saving_mut(&mut self, save: u64) -> Option<&mut OpenFile> {
        self.decks
            .iter_mut()
            .map(|deck| &mut deck.root)
            .chain(self.files.iter_mut().map(|held| &mut held.file))
            .find(|file| file.pending_save == Some(save))
    }

    /// Every include file open, with its key and the deck it shows with.
    pub fn shared(&self) -> std::slice::Iter<'_, SharedFile> {
        self.files.iter()
    }

    /// Every file open on the page, each once: each deck's own file, then
    /// each include file.
    pub fn all_files(&self) -> impl Iterator<Item = &OpenFile> + '_ {
        self.decks
            .iter()
            .map(|deck| &deck.root)
            .chain(self.files.iter().map(|held| &held.file))
    }

    /// The include files that show with the deck `id`, in the order they
    /// were opened.
    pub fn includes_of(&self, id: DeckId) -> impl Iterator<Item = &OpenFile> + '_ {
        self.files
            .iter()
            .filter(move |held| held.deck == id)
            .map(|held| &held.file)
    }

    /// The include files that show with the deck `id`, to change.
    pub fn includes_of_mut(&mut self, id: DeckId) -> impl Iterator<Item = &mut OpenFile> + '_ {
        self.files
            .iter_mut()
            .filter(move |held| held.deck == id)
            .map(|held| &mut held.file)
    }

    /// The deck `id`'s own file, then the include files that show with it.
    pub fn files_of(&self, id: DeckId) -> impl Iterator<Item = &OpenFile> + '_ {
        self.get(id)
            .map(|deck| &deck.root)
            .into_iter()
            .chain(self.includes_of(id))
    }

    /// Whether `held` is the include file the deck `id` names `key`: a file
    /// on disk whichever deck opened it, a file kept with a deck only by
    /// that deck.
    fn names(held: &SharedFile, id: DeckId, key: &str) -> bool {
        Self::seen_by(held, id) && held.file.path.to_string_lossy() == key
    }

    /// Whether the deck `id` can read `held`: a file on disk, or a file kept
    /// with that deck.
    fn seen_by(held: &SharedFile, id: DeckId) -> bool {
        match &held.key {
            FileKey::Disk(_) => true,
            FileKey::Kept(owner, _) => *owner == id,
        }
    }

    /// The deck whose tab the open include file the deck `id` names `key`
    /// shows with: the deck that opened it, or took it over as that one
    /// closed.
    #[must_use]
    pub fn holder(&self, id: DeckId, key: &str) -> Option<DeckId> {
        self.files
            .iter()
            .find(|held| Self::names(held, id, key))
            .map(|held| held.deck)
    }

    /// The open decks that read the open include file the deck `id` names
    /// `key`, in the order they opened. Keep the current context when a
    /// check is unavailable. Holding the buffer does not make a deck a reader.
    #[must_use]
    pub fn readers(&self, id: DeckId, key: &str) -> Vec<DeckId> {
        self.reading_decks(id, key).map(|deck| deck.id).collect()
    }

    pub(crate) fn reading_decks(&self, id: DeckId, key: &str) -> impl Iterator<Item = &OpenDeck> {
        let held = self.files.iter().find(|held| Self::names(held, id, key));
        self.decks.iter().filter(move |deck| {
            held.is_some_and(|file| deck.id == id || file.in_disk_reads(&deck.read_includes))
        })
    }

    /// Keep the deck selected in the navigator or document bar when it
    /// reads this include. The tab itself stays with the buffer's owner.
    pub(crate) fn tab_reader(&self, holder: DeckId, key: &str, current: Option<DeckId>) -> DeckId {
        let Some(held) = self
            .files
            .iter()
            .find(|held| Self::names(held, holder, key))
        else {
            return holder;
        };
        let reads = |id: &DeckId| {
            self.get(*id)
                .is_some_and(|deck| held.in_disk_reads(&deck.read_includes))
        };
        current
            .filter(reads)
            .or_else(|| reads(&holder).then_some(holder))
            .or_else(|| self.reader_besides(holder, held))
            .unwrap_or(holder)
    }

    /// The key of the open include file the deck `id` names `key`.
    #[must_use]
    pub fn key_of(&self, id: DeckId, key: &str) -> Option<&FileKey> {
        self.files
            .iter()
            .find(|held| Self::names(held, id, key))
            .map(|held| &held.key)
    }

    /// The open include file the deck `id` names `key`.
    #[must_use]
    pub fn include(&self, id: DeckId, key: &str) -> Option<&OpenFile> {
        self.files
            .iter()
            .find(|held| Self::names(held, id, key))
            .map(|held| &held.file)
    }

    /// The open include file the deck `id` names `key`, to change.
    pub fn include_mut(&mut self, id: DeckId, key: &str) -> Option<&mut OpenFile> {
        self.files
            .iter_mut()
            .find(|held| Self::names(held, id, key))
            .map(|held| &mut held.file)
    }

    /// The deck `id`'s own file with no `include`, else the open include
    /// file it names so.
    #[must_use]
    pub fn file(&self, id: DeckId, include: Option<&str>) -> Option<&OpenFile> {
        match include {
            None => self.get(id).map(|deck| &deck.root),
            Some(key) => self.include(id, key),
        }
    }

    /// [`Self::file`], to change.
    pub fn file_mut(&mut self, id: DeckId, include: Option<&str>) -> Option<&mut OpenFile> {
        match include {
            None => self.get_mut(id).map(|deck| &mut deck.root),
            Some(key) => self.include_mut(id, key),
        }
    }

    /// The open deck `id` with, to change beside it, the open include file
    /// named `include` when there is one.
    pub fn deck_and_include_mut(
        &mut self,
        id: DeckId,
        include: Option<&str>,
    ) -> Option<(&mut OpenDeck, Option<&mut OpenFile>)> {
        let deck = self.decks.iter_mut().find(|deck| deck.id == id)?;
        let file = include.and_then(|key| {
            self.files
                .iter_mut()
                .find(|held| Self::names(held, id, key))
                .map(|held| &mut held.file)
        });
        Some((deck, file))
    }

    /// Open `file` beside the deck `id`, to show with it, under `key`,
    /// unless a file of that key is open already. The name its tab goes by.
    pub fn open_include(&mut self, id: DeckId, key: FileKey, file: OpenFile) -> String {
        if let Some(held) = self.files.iter().find(|held| held.key == key) {
            return held.file.key();
        }
        let name = file.key();
        self.files.push(SharedFile {
            key,
            deck: id,
            file,
        });
        name
    }

    /// Let go of the open include files the deck `id` names among `keys`;
    /// whether one was open.
    pub fn let_go(&mut self, id: DeckId, keys: &[Option<String>]) -> bool {
        let held = self.files.len();
        self.files
            .retain(|held| !keys.iter().flatten().any(|key| Self::names(held, id, key)));
        self.files.len() != held
    }

    /// The name the tab of the open include file of `key` goes by.
    #[must_use]
    pub fn opened(&self, key: &FileKey) -> Option<String> {
        self.files
            .iter()
            .find(|held| held.key == *key)
            .map(|held| held.file.key())
    }

    /// The first file of the deck `id` holding edits not yet saved: its
    /// own file, then the include files that show with it.
    #[must_use]
    pub fn unsaved(&self, id: DeckId) -> Option<&OpenFile> {
        self.files_of(id).find(|file| file.dirty)
    }

    /// The include files open that the deck `id` reads: those that show
    /// with it, and those that show with another deck that its last check
    /// read.
    pub fn read_by(&self, id: DeckId) -> impl Iterator<Item = &OpenFile> + '_ {
        let read = self
            .get(id)
            .map(|deck| &*deck.read_includes)
            .unwrap_or_default();
        self.files
            .iter()
            .filter(move |held| held.deck == id || held.in_disk_reads(read))
            .map(|held| &held.file)
    }

    /// The files open that a check of the deck `id` reads as they stand: its
    /// own includes, and every file on disk open on the page, which a check
    /// of a deck on disk lays over what is on disk whichever deck the file
    /// shows with. Wider than [`Self::read_by`]: a check that lays files
    /// over the disk does not say which of them its include lines read.
    pub fn checked_with(&self, id: DeckId) -> impl Iterator<Item = &OpenFile> + '_ {
        self.files
            .iter()
            .filter(move |held| held.deck == id || matches!(held.key, FileKey::Disk(_)))
            .map(|held| &held.file)
    }

    /// The files the deck `id`'s include lines read that no tab holds, as
    /// the last check of the deck read them.
    pub fn unopened_includes(&self, id: DeckId) -> impl Iterator<Item = &ReadInclude> + '_ {
        self.get(id)
            .into_iter()
            .flat_map(|deck| deck.read_includes.iter())
            .filter(move |read| {
                !self
                    .files
                    .iter()
                    .any(|held| Self::seen_by(held, id) && held.file.matches_read(read))
            })
    }
}

impl<'a> IntoIterator for &'a OpenDecks {
    type Item = &'a OpenDeck;
    type IntoIter = std::slice::Iter<'a, OpenDeck>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
