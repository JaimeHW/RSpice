//! The question whether to keep a file as UTF-8: a character typed in it
//! has no bytes in the encoding the file was read in.

use super::*;
use crate::product::TransactionId;
use crate::state::UnencodableCharacter;
use crate::state::command_catalog::CommandKey;
use crate::workbench::slots::code::SourceState;

/// A file of a deck with a character its encoding cannot hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnfitFile {
    pub deck: DeckId,
    /// The include it is, or `None` for the deck itself.
    pub include: Option<String>,
    pub name: String,
    /// The first such character.
    pub character: UnencodableCharacter,
}

/// What goes on once the files are UTF-8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterUtf8 {
    /// The command that found them.
    Command(CommandKey),
    /// The save of the project that waits as this transaction.
    ProjectSave(TransactionId),
    /// Save, as the question about unsaved files of a deck was answered.
    DeckChoice,
    /// Save As, with what its form says.
    SaveAsForm,
}

/// The question, until what follows it goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Utf8Question {
    pub files: Vec<UnfitFile>,
    pub then: AfterUtf8,
    /// Whether to keep the files as UTF-8, once the reader has said.
    pub answer: Option<bool>,
}

impl Utf8Question {
    /// What the question says: its sentence, and each file with its line,
    /// when it asks about more than one.
    #[must_use]
    pub fn words(&self, messages: MessageCatalog) -> (String, Vec<String>) {
        let words = |id, file: &UnfitFile| {
            messages.format(
                id,
                &[
                    ("name", &file.name),
                    ("line", &file.character.line.to_string()),
                    ("character", &file.character.character.to_string()),
                    ("encoding", file.character.encoding.label()),
                ],
            )
        };
        match &self.files[..] {
            [file] => (words(MessageId::NetlistUtf8Question, file), Vec::new()),
            files => (
                messages.text(MessageId::NetlistUtf8QuestionFiles),
                files
                    .iter()
                    .map(|file| words(MessageId::NetlistUtf8QuestionFile, file))
                    .collect(),
            ),
        }
    }
}

/// `file`, the include `include` names of `deck` or the deck itself, when
/// its encoding cannot hold its text.
#[must_use]
pub fn unfit(deck: DeckId, include: Option<String>, file: &OpenFile) -> Option<UnfitFile> {
    Some(UnfitFile {
        deck,
        include,
        name: file.name(),
        character: file.encoding.unencodable(&file.text)?,
    })
}

impl SourceState {
    /// Ask about `files` before `then` goes on; whether there is anything to
    /// ask.
    pub fn ask_for_utf8(&mut self, files: Vec<UnfitFile>, then: AfterUtf8) -> bool {
        if files.is_empty() {
            return false;
        }
        self.utf8_question = Some(Box::new(Utf8Question {
            files,
            then,
            answer: None,
        }));
        true
    }

    /// The deck in front, and with `files` every file it keeps or that is
    /// open with it, where its encoding cannot hold its text.
    #[must_use]
    pub fn unfit_in_front(&self, files: bool) -> Vec<UnfitFile> {
        let Some(deck) = self.netlist.front_deck() else {
            return Vec::new();
        };
        let mut unfit: Vec<_> = self::unfit(deck.id, None, &deck.root).into_iter().collect();
        if let Some(kept) = deck.stored_files.as_ref().filter(|_| files) {
            unfit.extend(kept.iter().filter_map(|file| {
                Some(UnfitFile {
                    deck: deck.id,
                    include: Some(file.path.clone()),
                    name: file.path.clone(),
                    character: file.encoding.unencodable(&file.text)?,
                })
            }));
        } else if files {
            unfit.extend(
                self.netlist
                    .decks
                    .includes_of(deck.id)
                    .filter_map(|file| self::unfit(deck.id, Some(file.key()), file)),
            );
        }
        unfit
    }

    /// The files with edits that the next save of every deck writes, or of
    /// the deck and files `named`, where their encoding cannot hold them. A
    /// file changed on disk waits for the reader first.
    #[cfg(not(target_arch = "wasm32"))]
    #[must_use]
    pub fn unfit_unsaved(&self, named: Option<(DeckId, &[Option<String>])>) -> Vec<UnfitFile> {
        let decks = &self.netlist.decks;
        let mut unfit: Vec<UnfitFile> = Vec::new();
        for deck in decks
            .iter()
            .filter(|deck| !deck.is_stored() && named.is_none_or(|(id, _)| id == deck.id))
        {
            let files = std::iter::once((None, &deck.root)).chain(
                decks
                    .includes_of(deck.id)
                    .map(|file| (Some(file.key()), file)),
            );
            for (key, file) in files {
                if file.holds_unsaved_work()
                    && file.disk_change.is_none()
                    && named.is_none_or(|(_, files)| files.contains(&key))
                    && !(key.is_some() && unfit.iter().any(|other| other.include == key))
                {
                    unfit.extend(self::unfit(deck.id, key, file));
                }
            }
        }
        unfit
    }
}

/// Keep `files` as UTF-8 from now on: the tabs, and what the project keeps
/// of a deck of its own.
pub fn keep_as_utf8(model: &mut Model, netlist: &mut NetlistDocumentState, files: &[UnfitFile]) {
    for file in files {
        if let Some(open) = netlist.decks.file_mut(file.deck, file.include.as_deref()) {
            open.encoding = TextEncoding::Utf8;
        }
        let kept = |files: &mut Vec<StoredDeckFile>| {
            files
                .iter_mut()
                .filter(|kept| Some(&kept.path) == file.include.as_ref())
                .for_each(|kept| kept.encoding = TextEncoding::Utf8);
        };
        if let Some(files) = netlist
            .decks
            .get_mut(file.deck)
            .and_then(|deck| deck.stored_files.as_mut())
        {
            kept(files);
        }
        let content = &mut *model.workspace.content;
        if let Some(stored) = content
            .decks
            .iter_mut()
            .find(|deck| deck.id == file.deck)
            .and_then(crate::state::ProjectDeck::stored_deck_mut)
        {
            if file.include.is_none() {
                stored.encoding = TextEncoding::Utf8;
            }
            kept(&mut stored.files);
            content.decks_dirty = true;
        }
    }
}
