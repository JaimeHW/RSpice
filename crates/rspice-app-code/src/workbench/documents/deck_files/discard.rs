//! Save, Don't save or Cancel: the question asked before unsaved work in
//! the open deck's files would be left behind, by a tab closing or by
//! another deck taking the open one's place, and letting that work go.

use super::jobs::{Job, JobError};
use super::*;

/// What goes on once the question is answered with Save or Don't save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AfterDeckChoice {
    /// The tab closes: an include's, or the deck's, whose include tabs
    /// close with it.
    CloseTab(WorkspaceDocumentId),
    /// Open deck… asks for the deck to open.
    OpenDeckPicker,
    /// New deck… asks where the new deck goes.
    NewDeck,
    /// New deck from netlist… asks where the deck goes.
    SaveGeneratedAsDeck,
    /// The generated netlist is written to this file and opens as a deck.
    SaveGeneratedAsDeckAt(PathBuf),
    /// The deck file at this path opens, in a new project around it when
    /// the flag says so.
    OpenDeckAt(PathBuf, bool),
    /// The project's deck of this id, named so, opens.
    OpenProjectDeck(DeckId, String),
    /// The file `include` names (the deck itself for `None`) takes back
    /// what is on disk, as a step Undo takes back.
    Revert(Option<String>),
}

impl AfterDeckChoice {
    /// The name of the deck that takes the open one's place, when it is
    /// known before any file is asked for; `None` when nothing takes its
    /// place, or a picker asks which.
    fn next(&self) -> Option<String> {
        match self {
            Self::OpenDeckAt(path, _) | Self::SaveGeneratedAsDeckAt(path) => {
                Some(path.file_name().map_or_else(
                    || path.display().to_string(),
                    |name| name.to_string_lossy().into_owned(),
                ))
            }
            Self::OpenProjectDeck(_, name) => Some(name.clone()),
            Self::CloseTab(_)
            | Self::OpenDeckPicker
            | Self::NewDeck
            | Self::SaveGeneratedAsDeck
            | Self::Revert(_) => None,
        }
    }
}

/// The answer to the question, while what follows it is carried out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeckAnswer {
    /// The files are being saved, and what follows waits for the save.
    Save,
    /// The files' unsaved work is let go as what follows goes on.
    DontSave,
}

/// A question about files of the open deck that hold unsaved work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeckChoice {
    /// The deck the files are of.
    pub deck: DeckId,
    /// The files asked about, the deck itself first: an include by its key,
    /// the deck itself as `None`.
    pub files: Vec<Option<String>>,
    /// What follows the answer.
    pub then: AfterDeckChoice,
    /// The answer, once given.
    pub answer: Option<DeckAnswer>,
}

impl DeckChoice {
    /// The question closing `tab` asks, when files behind it hold unsaved
    /// work: the include on an include's tab; on the deck's tab, the deck
    /// and every include of it, whose tabs close with it. None for a deck
    /// the project keeps as text: its edits are the project's, which the
    /// project's own questions cover.
    #[must_use]
    pub fn closing(netlist: &NetlistDocumentState, tab: &WorkspaceDocumentId) -> Option<Self> {
        let root = match tab {
            WorkspaceDocumentId::NetlistOwned(id) => *id,
            WorkspaceDocumentId::NetlistDependency { root, .. } => *root,
            _ => return None,
        };
        let deck = netlist
            .decks
            .iter()
            .find(|deck| deck.tab_id() == root)
            .filter(|deck| !deck.is_stored())?;
        let files = match tab {
            WorkspaceDocumentId::NetlistOwned(id) if *id == deck.tab_id() => unsaved_files(deck),
            WorkspaceDocumentId::NetlistDependency {
                root,
                logical_identity,
            } if *root == deck.tab_id() => deck
                .include(logical_identity)
                .filter(|file| file.holds_unsaved_work())
                .map(|file| vec![Some(file.key())])
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        (!files.is_empty()).then(|| Self {
            deck: deck.id,
            files,
            then: AfterDeckChoice::CloseTab(tab.clone()),
            answer: None,
        })
    }

    /// The question `then` asks first, when it would put the open deck,
    /// holding unsaved work, away for another: about every file of the
    /// deck that holds some. None when the deck `then` opens is the open
    /// one, which only comes to the front, and for a deck the project keeps
    /// as text, whose edits are the project's.
    #[must_use]
    pub fn replacing(netlist: &NetlistDocumentState, then: AfterDeckChoice) -> Option<Self> {
        let deck = netlist.decks.iter().find(|deck| !deck.is_stored())?;
        let same = match &then {
            AfterDeckChoice::OpenDeckAt(path, _) => {
                std::path::absolute(path).is_ok_and(|path| path == deck.root.path)
            }
            AfterDeckChoice::OpenProjectDeck(id, _) => *id == deck.id,
            AfterDeckChoice::CloseTab(_) | AfterDeckChoice::Revert(_) => true,
            _ => false,
        };
        let files = unsaved_files(deck);
        (!same && !files.is_empty()).then_some(Self {
            deck: deck.id,
            files,
            then,
            answer: None,
        })
    }

    /// Revert to saved on the file in front of the Netlist page, a file of
    /// a deck on disk holding edits, whose file is still on disk: the
    /// question asks first.
    #[must_use]
    pub fn reverting(netlist: &NetlistDocumentState) -> Option<Self> {
        let deck = netlist.front_deck()?;
        let (include, file) = front_file(netlist)?;
        reverts(file).then(|| Self {
            deck: deck.id,
            files: vec![include.map(str::to_owned)],
            then: AfterDeckChoice::Revert(include.map(str::to_owned)),
            answer: None,
        })
    }

    /// Whether the question asks to revert a file to what is on disk.
    #[must_use]
    pub fn reverts(&self) -> bool {
        matches!(self.then, AfterDeckChoice::Revert(_))
    }

    /// Whether any file the question names still holds unsaved work: one
    /// edited again while it was being saved.
    #[must_use]
    pub fn still_unsaved(&self, netlist: &NetlistDocumentState) -> bool {
        netlist.decks.get(self.deck).is_some_and(|deck| {
            self.files
                .iter()
                .filter_map(|key| deck.file(key.as_deref()))
                .any(OpenFile::holds_unsaved_work)
        })
    }

    /// Whether the question asks about closing `tab`.
    #[must_use]
    pub fn closes(&self, tab: &WorkspaceDocumentId) -> bool {
        matches!(&self.then, AfterDeckChoice::CloseTab(closing) if closing == tab)
    }

    /// What the question says: its title, its sentence, and the names of
    /// the files, one per line, when it asks about more than one.
    #[must_use]
    pub fn words(
        &self,
        netlist: &NetlistDocumentState,
        messages: MessageCatalog,
    ) -> (String, String, Vec<String>) {
        let deck = netlist.decks.get(self.deck);
        let names = self
            .files
            .iter()
            .filter_map(|key| deck?.file(key.as_deref()).map(OpenFile::name))
            .collect::<Vec<_>>();
        let name = names.first().cloned().unwrap_or_default();
        if self.reverts() {
            return (
                messages.format(MessageId::NetlistRevertFileTitle, &[("name", &name)]),
                messages.format(MessageId::NetlistRevertFileBody, &[("name", &name)]),
                Vec::new(),
            );
        }
        // A deck taking the open one's place says so first.
        let replaced = match (&self.then, self.then.next()) {
            (AfterDeckChoice::CloseTab(_) | AfterDeckChoice::Revert(_), _) => None,
            (_, Some(next)) => {
                Some(messages.format(MessageId::NetlistOneDeckAtATimeNext, &[("next", &next)]))
            }
            (_, None) => Some(messages.text(MessageId::NetlistOneDeckAtATime)),
        };
        let sentence = |lost: String| match &replaced {
            Some(replaced) => format!("{replaced} {lost}"),
            None => lost,
        };
        match names.len() {
            0 | 1 => (
                messages.format(MessageId::NetlistSaveChangesTo, &[("name", &name)]),
                sentence(
                    messages.format(MessageId::NetlistChangesLostUnlessSaved, &[("name", &name)]),
                ),
                Vec::new(),
            ),
            count => (
                if count == 2 {
                    messages.format(
                        MessageId::NetlistSaveChangesToAndOneOther,
                        &[("name", &name)],
                    )
                } else {
                    messages.format(
                        MessageId::NetlistSaveChangesToAndOthers,
                        &[("name", &name), ("count", &(count - 1).to_string())],
                    )
                },
                sentence(messages.text(MessageId::NetlistChangesToFilesLostUnlessSaved)),
                names,
            ),
        }
    }
}

impl crate::workbench::slots::code::SourceState {
    /// Whether `then`, which puts the open deck away for another, waits
    /// for the reader to answer the question about the deck's unsaved work,
    /// asked now unless one is asked already. Never once the reader has
    /// answered Don't save, while what follows the answer goes on.
    pub fn asks_before_another_deck(&mut self, then: AfterDeckChoice) -> bool {
        if self
            .deck_choice
            .as_ref()
            .is_some_and(|choice| choice.answer == Some(DeckAnswer::DontSave))
        {
            return false;
        }
        let Some(question) = DeckChoice::replacing(&self.netlist, then) else {
            return false;
        };
        if self.deck_choice.is_none() {
            self.deck_choice = Some(Box::new(question));
        }
        true
    }
}

/// The file of a deck on disk in front of the Netlist page, and the include
/// it is (none for the deck itself).
#[must_use]
pub fn front_file(netlist: &NetlistDocumentState) -> Option<(Option<&str>, &OpenFile)> {
    if !netlist.front.shows_deck() {
        return None;
    }
    let include = netlist.front.include();
    netlist
        .front_deck()
        .filter(|deck| !deck.is_stored())?
        .file(include)
        .map(|file| (include, file))
}

/// Whether Revert to saved can put back what is on disk in place of the
/// edits in `file`: it holds some, and its file is on disk.
#[must_use]
pub fn reverts(file: &OpenFile) -> bool {
    file.dirty && file.disk.is_some() && !file.deleted
}

/// The files of `deck` that hold unsaved work, the deck itself first.
fn unsaved_files(deck: &OpenDeck) -> Vec<Option<String>> {
    std::iter::once((None, &deck.root))
        .chain(deck.includes.iter().map(|file| (Some(file.key()), file)))
        .filter(|(_, file)| file.holds_unsaved_work())
        .map(|(key, _)| key)
        .collect()
}

/// Don't save: let the unsaved work in `files` of the open deck `deck` go. An
/// include is no longer held open, so the check and a run read it from
/// disk, as they read any include not opened, and its Undo steps go with
/// it. The deck itself is read again from disk away from the frame
/// ([`Reread`]), which replaces its text with no Undo step; a deck deleted
/// on disk keeps its text, marked deleted, until another deck takes its
/// place. The read of the deck, when one was started.
pub fn drop_edits(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    deck: DeckId,
    files: &[Option<String>],
    messages: MessageCatalog,
) -> Result<Option<Reread>, String> {
    let id = deck;
    let Some(deck) = netlist.decks.get_mut(id) else {
        return Ok(None);
    };
    let held = deck.includes.len();
    deck.includes
        .retain(|file| !files.contains(&Some(file.key())));
    let dropped_includes = deck.includes.len() != held;
    let reread_root = files.contains(&None) && deck.root.dirty && !deck.root.deleted;
    if dropped_includes {
        let dropped = files
            .iter()
            .filter(|key| key.is_some())
            .cloned()
            .collect::<Vec<_>>();
        crate::workbench::documents::netlist_document::forget_edits_to(netlist, &dropped);
        netlist.revision = netlist.revision.wrapping_add(1);
        model.invalidate_source_evidence();
    }
    if !reread_root {
        return Ok(None);
    }
    Reread::start(netlist, id, None, false, messages).map(Some)
}

/// A file of the open deck read again from disk away from the frame, to
/// take the place of the text on its tab: the deck's own text once Don't
/// save let its edits go, or a file Revert puts back.
#[derive(Debug, Clone)]
pub struct Reread {
    deck: DeckId,
    include: Option<String>,
    path: PathBuf,
    /// The revision of the text the read replaces: a tab typed in since
    /// keeps what was typed.
    revision: u64,
    /// Whether Undo brings back the text replaced (Revert) or not (Don't
    /// save).
    undoable: bool,
    job: Job<DiskChange>,
    messages: MessageCatalog,
}

impl Reread {
    /// Read the file `include` names (the deck itself for `None`) of the
    /// open deck `deck` again, away from the frame; `undoable` says whether
    /// Undo brings back the text it replaces.
    pub fn start(
        netlist: &NetlistDocumentState,
        deck: DeckId,
        include: Option<&str>,
        undoable: bool,
        messages: MessageCatalog,
    ) -> Result<Self, String> {
        let deck = netlist
            .decks
            .get(deck)
            .ok_or_else(|| not_open(messages, include))?;
        let file = deck
            .file(include)
            .ok_or_else(|| not_open(messages, include))?;
        let path = file.path.clone();
        let read = path.clone();
        let job = Job::start(move |cancel| {
            let OpenFile {
                text,
                encoding,
                line_ending,
                disk,
                ..
            } = read_file(&read, messages)?;
            cancel.check()?;
            let stamp = disk.ok_or_else(|| {
                unreadable(
                    messages,
                    &read.display().to_string(),
                    &std::io::Error::from(std::io::ErrorKind::InvalidData),
                )
            })?;
            // What the editor reads of the text when it first shows it is
            // made here, away from the frame that puts it in the tab.
            text.ready_for_editor();
            Ok(DiskChange {
                text,
                encoding,
                line_ending,
                stamp,
            })
        })
        .map_err(|error| error.text(messages))?;
        Ok(Self {
            deck: deck.id,
            include: include.map(str::to_owned),
            path,
            revision: file.text.revision(),
            undoable,
            job,
            messages,
        })
    }

    /// Stop the read: what it read is never taken in.
    pub fn cancel(&self) {
        self.job.cancel();
    }

    /// Take the read in once it is done: the text read takes the place of
    /// the tab's, unless the tab moved on meanwhile, typed in, saved, or
    /// another deck opened, and keeps what it holds. Why the file could not
    /// be read, when it could not.
    pub fn land(
        &self,
        model: &mut Model,
        netlist: &mut NetlistDocumentState,
    ) -> Option<Result<(), String>> {
        let change = match self.job.poll()? {
            Ok(change) => change,
            // A cancelled read is never taken in, and there is nothing to
            // tell.
            Err(JobError::Cancelled) => return Some(Ok(())),
            Err(error) => return Some(Err(error.text(self.messages))),
        };
        let current = netlist
            .decks
            .get(self.deck)
            .and_then(|deck| deck.file(self.include.as_deref()))
            .is_some_and(|file| {
                file.path == self.path
                    && file.text.revision() == self.revision
                    && file.pending_save.is_none()
            });
        if current {
            if self.undoable {
                take_disk_text(
                    model,
                    netlist,
                    self.deck,
                    self.include.as_deref(),
                    change,
                    self.messages,
                );
            } else {
                self.replace_text(model, netlist, change);
            }
        }
        Some(Ok(()))
    }

    /// Put `change` in the tab with no Undo step: the steps over the file
    /// go, since the text they were made on is gone.
    fn replace_text(
        &self,
        model: &mut Model,
        netlist: &mut NetlistDocumentState,
        change: DiskChange,
    ) {
        let Some(file) = netlist
            .decks
            .get_mut(self.deck)
            .and_then(|deck| deck.file_mut(self.include.as_deref()))
        else {
            return;
        };
        let DiskChange {
            text,
            encoding,
            line_ending,
            stamp,
        } = change;
        file.text = text;
        file.encoding = encoding;
        file.line_ending = line_ending;
        file.disk = Some(stamp);
        file.dirty = false;
        file.deleted = false;
        file.disk_change = None;
        if crate::workbench::documents::netlist_document::active_deck_file_in(netlist)
            .is_some_and(|shown| shown.path == self.path)
            && let Some(shown) = netlist
                .decks
                .get(self.deck)
                .and_then(|deck| deck.file(self.include.as_deref()))
        {
            model.simulation.source.netlist_content = shown.text.clone();
        }
        crate::workbench::documents::netlist_document::forget_edits_to(
            netlist,
            std::slice::from_ref(&self.include),
        );
        netlist.revision = netlist.revision.wrapping_add(1);
        model.invalidate_source_evidence();
        if let Some(deck) = netlist.decks.get(self.deck) {
            netlist.language_off = super::super::deck_memory::LanguageOff::as_opened(deck);
        }
    }
}
