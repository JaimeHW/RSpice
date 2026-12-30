//! The decks a session has open.
//!
//! A deck is a file. The project keeps where it is
//! ([`ProjectDeck`](crate::state::ProjectDeck)); the
//! session keeps its text while it is open, read when it opens and written
//! back, in its own encoding and with its own line separators, when it is
//! saved. An include the deck reads is a file too, opened on its own tab
//! and saved the same way.
//!
//! Where there is no file system, the project keeps a deck's text
//! ([`StoredDeck`](crate::state::StoredDeck)) and the text of the files its
//! include lines read. An edit to one of those is the project's at once,
//! and saving the project keeps it.

#[cfg(not(target_arch = "wasm32"))]
pub mod discard;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod drafts;
pub mod include_reads;
#[cfg(not(target_arch = "wasm32"))]
mod jobs;
#[cfg(not(target_arch = "wasm32"))]
pub use jobs::{Cancel as FileCancellation, Job as FileJob};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod writes;
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
pub use jobs::hold_next_file_task;
#[cfg(not(target_arch = "wasm32"))]
pub use writes::SaveScope;
#[cfg(not(target_arch = "wasm32"))]
pub mod save_as;
pub mod utf8_question;

#[cfg(not(target_arch = "wasm32"))]
use crate::io::source_file;
use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, mpsc};

use rspice_app_runs::workbench::slots::runs::RunsState;
use rspice_app_state::workbench::app_state::model::Model;

use crate::state::{
    DeckId, DeckText, NetlistDocumentId, RevisedText, StoredDeck, StoredDeckFile, TextEncoding,
};
use crate::workbench::documents::netlist_document::{
    NetlistDocumentState, NetlistTab, OwnedNetlistReplacement,
};
use crate::workbench::state::WorkspaceDocumentId;
use crate::workbench::{MessageCatalog, MessageId};

/// A path as a sentence shows it: without the prefix Windows gives a path
/// resolved to its full form.
#[must_use]
pub fn path_text(path: &Path) -> String {
    shown(path).to_string_lossy().into_owned()
}

fn shown(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else {
        text.strip_prefix(r"\\?\")
            .map(PathBuf::from)
            .unwrap_or_else(|| path.to_owned())
    }
}

/// The line separators a file was read with, which the inspector shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum LineEnding {
    #[default]
    None,
    Lf,
    CrLf,
    Cr,
    Mixed,
}

impl LineEnding {
    /// The separators' name, as the inspector shows it.
    #[must_use]
    pub fn label(self, messages: MessageCatalog) -> String {
        messages.text(match self {
            Self::None => MessageId::SourceLineEndingsNone,
            Self::Lf => MessageId::SourceLineEndingsLf,
            Self::CrLf => MessageId::SourceLineEndingsCrLf,
            Self::Cr => MessageId::SourceLineEndingsCr,
            Self::Mixed => MessageId::SourceLineEndingsMixedAny,
        })
    }

    /// The separators `text` uses.
    #[must_use]
    pub fn detect(text: &str) -> Self {
        let bytes = text.as_bytes();
        let (mut lf, mut crlf, mut cr) = (0usize, 0usize, 0usize);
        let mut index = 0;
        while index < bytes.len() {
            match bytes[index] {
                b'\r' if bytes.get(index + 1) == Some(&b'\n') => {
                    crlf += 1;
                    index += 1;
                }
                b'\r' => cr += 1,
                b'\n' => lf += 1,
                _ => {}
            }
            index += 1;
        }
        match (lf > 0, crlf > 0, cr > 0) {
            (false, false, false) => Self::None,
            (true, false, false) => Self::Lf,
            (false, true, false) => Self::CrLf,
            (false, false, true) => Self::Cr,
            _ => Self::Mixed,
        }
    }

    /// `text` as the editor holds it, and the separators it was written
    /// with: every line ends in `\n`, except in a file whose lines end in
    /// more than one way, which is kept exactly as it is.
    #[must_use]
    pub fn read(text: String) -> (String, Self) {
        let ending = Self::detect(&text);
        let text = match ending {
            Self::CrLf => text.replace("\r\n", "\n"),
            Self::Cr => text.replace('\r', "\n"),
            Self::None | Self::Lf | Self::Mixed => text,
        };
        (text, ending)
    }

    /// `text`, as the editor holds it, with these separators again: what is
    /// written to the file.
    #[must_use]
    pub fn write(self, text: &str) -> std::borrow::Cow<'_, str> {
        match self {
            Self::CrLf => text.replace('\n', "\r\n").into(),
            Self::Cr => text.replace('\n', "\r").into(),
            Self::None | Self::Lf | Self::Mixed => text.into(),
        }
    }
}

/// What a file on disk was when the session last read or wrote it, so a
/// save can tell that something else changed it meanwhile.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiskStamp {
    /// Canonical destination seen when reading these bytes.
    pub identity: PathBuf,
    pub digest: crate::product::ContentDigest,
    /// Before decoding and normalizing line endings, for overwrite checks.
    pub bytes: [u8; 32],
    pub modified: Option<std::time::SystemTime>,
    pub len: u64,
    /// The length of the text, as the editor holds it, that `digest` was
    /// taken of.
    pub text_len: usize,
}

/// One open file: a deck or an include it reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenFile {
    /// Where the file is.
    pub path: PathBuf,
    /// Its text, every line ending in `\n` (see [`LineEnding::read`]).
    pub text: RevisedText,
    /// The encoding it was read in and is written back in.
    pub encoding: TextEncoding,
    /// The separators it was read with.
    pub line_ending: LineEnding,
    /// What was last read from or written to disk.
    pub disk: Option<DiskStamp>,
    /// A Run save in flight. The disk baseline remains valid until it lands.
    pub pending_save: Option<u64>,
    /// Whether the text holds edits not yet saved.
    pub dirty: bool,
    /// Whether the file was deleted on disk since it was last read or
    /// written: its tab says so, and Save writes it again.
    pub deleted: bool,
    /// What the file on disk became while the tab held edits, until the
    /// reader reloads it, keeps theirs or compares the two.
    pub disk_change: Option<Box<DiskChange>>,
    /// The digest of the text at a revision, taken away from the frame
    /// ([`OpenFile::take_digest`]): what tells a text edited back to what was
    /// last read or written.
    digest: Option<(u64, crate::product::ContentDigest)>,
}

/// A file as it stands on disk after something else changed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskChange {
    /// The text read, made ready for the editor where it was read.
    pub text: RevisedText,
    pub encoding: TextEncoding,
    pub line_ending: LineEnding,
    pub stamp: DiskStamp,
}

impl OpenFile {
    /// The file at `path` whose content is `bytes`.
    pub fn from_bytes(
        path: PathBuf,
        bytes: &[u8],
        messages: MessageCatalog,
    ) -> Result<Self, String> {
        let (text, encoding, line_ending) = decoded(bytes, messages)
            .map_err(|error| unreadable(messages, &file_name(&path), &error))?;
        Ok(Self {
            line_ending,
            path,
            text,
            encoding,
            disk: None,
            pending_save: None,
            dirty: false,
            deleted: false,
            disk_change: None,
            digest: None,
        })
    }

    /// The file's name, as its tab shows it.
    #[must_use]
    pub fn name(&self) -> String {
        file_name(&self.path)
    }

    /// Take `path` as where the file is now. A save goes on checking the disk
    /// against what was read last, whatever name that had.
    fn goes_by(&mut self, path: PathBuf) {
        let identity = file_identity(&path);
        let change = self.disk_change.as_mut().map(|change| &mut change.stamp);
        for stamp in self.disk.iter_mut().chain(change) {
            stamp.identity.clone_from(&identity);
        }
        self.path = path;
    }

    /// The identity the session names the file by: its path.
    #[must_use]
    pub fn key(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }

    /// A check resolves disk paths through symlinks and Windows short names.
    /// Match that identity from the last read or save without asking the disk
    /// during a frame. Use the tab path only when there is no stamp, since
    /// a link may have changed targets since the deck was checked.
    pub(crate) fn matches_read(&self, read: &ReadInclude) -> bool {
        let Some(stamp) = &self.disk else {
            return same_file_path(&self.path, &read.path);
        };
        stamp.identity == read.path
            || (cfg!(windows) && same_file_path(&stamp.identity, &read.path))
    }

    /// Whether the file holds work not on disk: edits not yet saved, or the
    /// text of a file deleted on disk, which Save writes again.
    #[must_use]
    pub fn holds_unsaved_work(&self) -> bool {
        self.dirty || self.deleted
    }

    /// A UTF-8 file of `text` at `path`, read from nowhere: what a test
    /// opens.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn in_memory(path: impl Into<PathBuf>, text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            line_ending: LineEnding::detect(&text),
            path: path.into(),
            text: RevisedText::new(text),
            encoding: TextEncoding::Utf8,
            disk: None,
            pending_save: None,
            dirty: false,
            deleted: false,
            disk_change: None,
            digest: None,
        }
    }

    /// Replace the text with `text`; whether that changed it.
    pub fn edit(&mut self, text: String) -> bool {
        if self.text == text {
            return false;
        }
        let mut edited = self.text.clone();
        edited.set(text);
        self.hold(&edited, true)
    }

    /// Hold `text`, shared rather than copied; whether that changed it.
    /// Whichever way, the file and `text` then share one revision.
    pub fn edit_to(&mut self, text: &RevisedText) -> bool {
        let changed = !self.text.same_text(text);
        self.hold(text, changed)
    }

    /// Hold the text an editor left after an edit, shared rather than
    /// copied; whether that changed it. The editor gives a text a revision
    /// of its own only when it changes it, so the two revisions say so
    /// without the two texts being compared, as an edit that keeps the
    /// length, typing over a selection, would otherwise compare them.
    pub fn take_typed(&mut self, text: &RevisedText) -> bool {
        let changed = self.text.revision() != text.revision();
        self.hold(text, changed)
    }

    /// Hold `text`, which `changed` the file's or not. The one rule of
    /// whether a file holds edits not yet saved: an edit leaves it holding
    /// some until its text is found to be what was last read from or
    /// written to disk again.
    fn hold(&mut self, text: &RevisedText, changed: bool) -> bool {
        self.text = text.clone();
        self.dirty = (self.dirty || changed) && !self.reads_as_on_disk();
        changed
    }

    /// Whether the text is what was last read from or written to disk: as
    /// long, and of the same digest, taken of this revision away from the
    /// frame. Never while the file changed on disk under the edits, whose
    /// text is no longer what is on disk.
    fn reads_as_on_disk(&self) -> bool {
        let Some(stamp) = &self.disk else {
            return false;
        };
        self.pending_save.is_none()
            && self.disk_change.is_none()
            && self.text.len() == stamp.text_len
            && self.digest == Some((self.text.revision(), stamp.digest))
    }

    /// Whether the text, holding edits, might be what was last read from or
    /// written to disk again, which only its digest can tell: it is as long,
    /// and no digest was taken of this revision yet.
    #[must_use]
    pub fn wants_digest(&self) -> bool {
        self.dirty
            && self.disk_change.is_none()
            && self.disk.as_ref().is_some_and(|stamp| {
                self.text.len() == stamp.text_len
                    && self
                        .digest
                        .is_none_or(|(revision, _)| revision != self.text.revision())
            })
    }

    /// Take `digest`, taken away from the frame of the text at `revision`
    /// ([`editor_text_digest`]): should the text still stand there and be
    /// what was last read from or written to disk, it reads as saved.
    pub fn take_digest(&mut self, revision: u64, digest: crate::product::ContentDigest) {
        if revision != self.text.revision() {
            return;
        }
        self.digest = Some((revision, digest));
        let text = self.text.clone();
        self.edit_to(&text);
    }

    /// The file's text as the project keeps it, with the file's own
    /// separators: shared with the file, not copied.
    fn kept_text(&self) -> DeckText {
        DeckText::new(EditedText {
            text: self.text.clone(),
            line_ending: self.line_ending,
            written: OnceLock::new(),
        })
    }
}

/// The text of a file of a deck the project keeps, as the editor left it:
/// the editor's text, shared, and the separators the file is written with.
/// It is put in one piece with those separators only when something reads
/// it so, a save of the project, an export or a run, so a key typed in the
/// deck copies nothing.
struct EditedText {
    text: RevisedText,
    line_ending: LineEnding,
    written: OnceLock<String>,
}

impl crate::state::DeckTextBody for EditedText {
    fn text(&self) -> &str {
        match self.line_ending {
            LineEnding::CrLf | LineEnding::Cr => self
                .written
                .get_or_init(|| self.line_ending.write(&self.text).into_owned()),
            LineEnding::None | LineEnding::Lf | LineEnding::Mixed => self.text.as_str(),
        }
    }
}

/// A text the project keeps as the editor holds it, with the separators it
/// was written with: the editor's own text when the editor gave it, else
/// read from it.
fn editor_text(text: &DeckText) -> (RevisedText, LineEnding) {
    match text.body::<EditedText>() {
        Some(edited) => (edited.text.clone(), edited.line_ending),
        None => {
            let (text, line_ending) = LineEnding::read(text.as_str().to_owned());
            (RevisedText::new(text), line_ending)
        }
    }
}

/// A deck open in the Netlist workspace: its own file, and what the last
/// check of it read. The include files opened beside it are the page's,
/// held once however many decks read them ([`super::open_decks::OpenDecks`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenDeck {
    pub id: DeckId,
    pub root: OpenFile,
    /// For a deck the project keeps as text, the files its include lines
    /// read, as the project keeps them; `None` for a deck that is a file.
    pub stored_files: Option<Vec<StoredDeckFile>>,
    /// The files the deck's include lines read, as the last check of the
    /// deck read them, each once, whether open beside it or not.
    pub read_includes: Arc<[ReadInclude]>,
    /// The deck's language features, off when it was weighed with indexes
    /// the machine had no memory free for, until the reader asks for them.
    /// Read through [`NetlistDocumentState::language_off`].
    pub(crate) language_off: Option<super::deck_memory::LanguageOff>,
    /// Whether the reader asked to index the deck anyway, as its band
    /// offers: the files its include lines read are not weighed against it
    /// again.
    pub(crate) indexed_anyway: bool,
}

/// A file a deck's `.include` and `.lib` lines read, as a check of the deck
/// read it: the lines outside every inline section and those of the
/// sections the lines select, each other line blank, so every line keeps
/// its number. What the deck's language features read of a file no tab
/// holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadInclude {
    /// The file, by the path opening it reads: for a deck the project keeps
    /// as text, its path from the deck.
    pub path: PathBuf,
    /// The file's text as the deck reads it.
    pub text: RevisedText,
    /// The file's length and time on disk when the check read it: a look
    /// at the disk that finds either moved has the deck checked again.
    pub seen: Option<(u64, Option<std::time::SystemTime>)>,
    /// The file whose line first reads it, and that line, from 1.
    pub included_at: (PathBuf, usize),
}

impl ReadInclude {
    /// The identity the file goes by once open: its path.
    #[must_use]
    pub fn key(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }

    /// The file's name, as its tab would show it.
    #[must_use]
    pub fn name(&self) -> String {
        file_name(&self.path)
    }
}

impl OpenDeck {
    /// The deck `id` the project keeps as `deck`. Its file is named by the
    /// deck's name and read from nowhere.
    #[must_use]
    pub fn from_stored(id: DeckId, deck: &StoredDeck) -> Self {
        let (text, line_ending) = editor_text(&deck.text);
        Self {
            id,
            root: OpenFile {
                path: PathBuf::from(&deck.name),
                text,
                encoding: deck.encoding,
                line_ending,
                disk: None,
                pending_save: None,
                dirty: false,
                deleted: false,
                disk_change: None,
                digest: None,
            },
            stored_files: Some(deck.files.clone()),
            read_includes: Arc::from([]),
            language_off: None,
            indexed_anyway: false,
        }
    }

    /// Whether the project keeps the deck as text rather than as a file.
    #[must_use]
    pub const fn is_stored(&self) -> bool {
        self.stored_files.is_some()
    }

    /// The identity the deck's tabs go by.
    #[must_use]
    pub fn tab_id(&self) -> NetlistDocumentId {
        deck_tab_id(self.id)
    }

    /// A deck of `text` at `path`, read from nowhere: what a test opens.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn in_memory(path: impl Into<PathBuf>, text: impl Into<String>) -> Self {
        Self {
            id: DeckId::new(),
            root: OpenFile::in_memory(path, text),
            stored_files: None,
            read_includes: Arc::from([]),
            language_off: None,
            indexed_anyway: false,
        }
    }
}

/// A deck with the include files opened beside it, held apart from the
/// page: what a worker reads away from the frame, what a deck closed gives
/// back, and what a deck brings when it is put back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeckFiles {
    pub deck: OpenDeck,
    pub includes: Vec<OpenFile>,
}

impl From<OpenDeck> for DeckFiles {
    fn from(deck: OpenDeck) -> Self {
        Self {
            deck,
            includes: Vec::new(),
        }
    }
}

impl std::ops::Deref for DeckFiles {
    type Target = OpenDeck;

    fn deref(&self) -> &OpenDeck {
        &self.deck
    }
}

impl std::ops::DerefMut for DeckFiles {
    fn deref_mut(&mut self) -> &mut OpenDeck {
        &mut self.deck
    }
}

impl DeckFiles {
    /// Compare the editor versions read by a worker in time proportional
    /// to the number of open tabs, independent of their byte lengths.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn same_revision(&self, snapshot: &Self) -> bool {
        self.id == snapshot.id
            && self.is_stored() == snapshot.is_stored()
            && self.includes.len() == snapshot.includes.len()
            && std::iter::once(&self.root)
                .chain(&self.includes)
                .zip(std::iter::once(&snapshot.root).chain(&snapshot.includes))
                .all(|(now, then)| {
                    now.path == then.path
                        && now.text.revision() == then.text.revision()
                        && now.pending_save == then.pending_save
                        && now.disk.as_ref().map(|stamp| stamp.bytes)
                            == then.disk.as_ref().map(|stamp| stamp.bytes)
                        && now.disk_change.as_ref().map(|change| change.stamp.bytes)
                            == then.disk_change.as_ref().map(|change| change.stamp.bytes)
                })
    }

    /// The open include named `key`.
    #[must_use]
    pub fn include(&self, key: &str) -> Option<&OpenFile> {
        self.includes.iter().find(|file| file.key() == key)
    }

    /// The files the deck's include lines read that no tab of it holds, as
    /// the last check of the deck read them.
    pub fn unopened_includes(&self) -> impl Iterator<Item = &ReadInclude> + '_ {
        self.read_includes
            .iter()
            .filter(|read| !self.includes.iter().any(|open| open.matches_read(read)))
    }

    /// The first of the deck's open files holding edits not yet saved.
    #[must_use]
    pub fn unsaved(&self) -> Option<&OpenFile> {
        std::iter::once(&self.root)
            .chain(&self.includes)
            .find(|file| file.dirty)
    }

    /// The deck itself with no `include`, else the open include named so.
    pub fn file_mut(&mut self, include: Option<&str>) -> Option<&mut OpenFile> {
        match include {
            None => Some(&mut self.root),
            Some(key) => self.includes.iter_mut().find(|file| file.key() == key),
        }
    }

    /// The deck itself with no `include`, else the open include named so.
    #[must_use]
    pub fn file(&self, include: Option<&str>) -> Option<&OpenFile> {
        match include {
            None => Some(&self.root),
            Some(key) => self.include(key),
        }
    }
}

/// The text of a file's `bytes` and the encoding it is in, or why they are
/// not text.
pub(crate) fn decode_text(
    bytes: &[u8],
    messages: MessageCatalog,
) -> Result<(String, TextEncoding), String> {
    TextEncoding::decode(bytes).map_err(|error| {
        messages.format(
            MessageId::NetlistFileNotReadAsText,
            &[("error", &error.to_string())],
        )
    })
}

/// A file's `bytes` as the editor holds them: its text, every line ending in
/// `\n`, the encoding it is in and the separators it was written with. Why
/// they are not text, when they are not.
fn decoded(
    bytes: &[u8],
    messages: MessageCatalog,
) -> Result<(RevisedText, TextEncoding, LineEnding), String> {
    let (text, encoding) = decode_text(bytes, messages)?;
    let (text, line_ending) = LineEnding::read(text);
    Ok((RevisedText::new(text), encoding, line_ending))
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Why the file `name` was not read.
fn unreadable(messages: MessageCatalog, name: &str, error: &dyn std::fmt::Display) -> String {
    messages.format(
        MessageId::NetlistFileUnreadable,
        &[("name", name), ("error", &error.to_string())],
    )
}

/// Why the file `name` was not saved.
#[cfg(not(target_arch = "wasm32"))]
fn not_saved(messages: MessageCatalog, name: &str, error: &dyn std::fmt::Display) -> String {
    messages.format(
        MessageId::NetlistFileNotSaved,
        &[("name", name), ("error", &error.to_string())],
    )
}

/// The file `include` names (the deck for `None`) is not open.
fn not_open(messages: MessageCatalog, include: Option<&str>) -> String {
    match include {
        Some(key) => messages.format(
            MessageId::NetlistIncludeNotOpen,
            &[("file", &file_name(Path::new(key)))],
        ),
        None => messages.text(MessageId::NetlistNoDeckOpen),
    }
}

/// `file` holds no change on disk to reload or compare.
fn nothing_newer(messages: MessageCatalog, file: &OpenFile) -> String {
    messages.format(
        MessageId::NetlistDiskNothingNewer,
        &[("name", &file.name())],
    )
}

/// Read the file at `path`. What a save that is gone left beside it is
/// cleared away from the frame ([`source_file::clear_leftovers_away`]).
#[cfg(not(target_arch = "wasm32"))]
pub fn read_file(path: &Path, messages: MessageCatalog) -> Result<OpenFile, String> {
    if let Some(refused) = super::deck_memory::refusal_before_reading(path, messages) {
        return Err(refused);
    }
    source_file::clear_leftovers_away(path.to_owned(), reads_away());
    let (bytes, seen) = read_settled(path, |path| std::fs::read(path))
        .map_err(|error| unreadable(messages, &path.display().to_string(), &error))?;
    let mut file = OpenFile::from_bytes(path.to_path_buf(), &bytes, messages)?;
    file.disk = Some(stamp_of(path, &file.text, &bytes, Some(seen)));
    Ok(file)
}

/// A file's length and time on disk.
pub type Seen = (u64, Option<std::time::SystemTime>);

/// How many times a file is read that another program writes meanwhile.
#[cfg(not(target_arch = "wasm32"))]
const READS_OF_A_MOVING_FILE: usize = 3;

/// The bytes `read` gives of the file at `path`, and the length and time
/// that stand for them. A file written while it was read is read again, a
/// few times only, since a log may be written without pause: what was read
/// last then stands under the time from before that read, so the next look
/// sees that the file has moved.
#[cfg(not(target_arch = "wasm32"))]
fn read_settled(
    path: &Path,
    mut read: impl FnMut(&Path) -> std::io::Result<Vec<u8>>,
) -> std::io::Result<(Vec<u8>, Seen)> {
    let seen = || -> std::io::Result<Seen> {
        let metadata = std::fs::metadata(path)?;
        Ok((metadata.len(), metadata.modified().ok()))
    };
    let mut before = seen()?;
    let mut reads = 1;
    loop {
        let bytes = read(path)?;
        let after = seen()?;
        let len = bytes.len() as u64;
        if before == after && after.0 == len {
            return Ok((bytes, after));
        }
        if reads == READS_OF_A_MOVING_FILE {
            return Ok((bytes, (len, before.1)));
        }
        reads += 1;
        before = after;
    }
}

/// The stamp of the file at `path`, just written with `bytes`.
#[cfg(not(target_arch = "wasm32"))]
fn disk_stamp(path: &Path, text: &str, bytes: &[u8]) -> DiskStamp {
    stamp_of(path, text, bytes, read_seen(path))
}

#[cfg(not(target_arch = "wasm32"))]
fn stamp_of(path: &Path, text: &str, bytes: &[u8], seen: Option<Seen>) -> DiskStamp {
    use sha2::Digest as _;
    let (len, modified) = seen.unwrap_or_default();
    DiskStamp {
        identity: file_identity(path),
        digest: crate::state::content_digest(text),
        bytes: sha2::Sha256::digest(bytes).into(),
        modified,
        len,
        text_len: text.len(),
    }
}

/// The digest of `text`, as the editor holds it, taken as a deck file's
/// stamp takes it ([`DiskStamp::digest`]): read piece by piece, never put in
/// one piece. A deck file edited back to the text it was read or saved with
/// is told by it, away from the frame.
#[must_use]
pub fn editor_text_digest(text: &RevisedText) -> crate::product::ContentDigest {
    use sha2::Digest as _;
    struct Hashing(sha2::Sha256);
    impl std::fmt::Write for Hashing {
        fn write_str(&mut self, piece: &str) -> std::fmt::Result {
            self.0.update(piece.as_bytes());
            Ok(())
        }
    }
    let mut hashing = Hashing(sha2::Sha256::new());
    let _ = std::fmt::Write::write_fmt(&mut hashing, format_args!("{text}"));
    crate::product::ContentDigest::from_bytes(hashing.0.finalize().into())
}

/// Whether `text`, as the editor holds it, is `saved` once written with
/// `line_ending`'s separators: read piece by piece, never put in one piece,
/// and only as far as the first difference. A deck the project keeps,
/// edited back to the text the project was saved with, is told by it, away
/// from the frame.
#[must_use]
pub fn written_as(text: &RevisedText, line_ending: LineEnding, saved: &str) -> bool {
    /// What is left of the saved text to match, and what a line break is
    /// written as.
    struct Against<'a> {
        rest: &'a [u8],
        newline: &'static [u8],
    }
    impl Against<'_> {
        fn take(&mut self, piece: &[u8]) -> std::fmt::Result {
            let rest: &[u8] = self.rest;
            self.rest = rest.strip_prefix(piece).ok_or(std::fmt::Error)?;
            Ok(())
        }
    }
    impl std::fmt::Write for Against<'_> {
        fn write_str(&mut self, piece: &str) -> std::fmt::Result {
            let mut lines = piece.split('\n');
            if let Some(first) = lines.next() {
                self.take(first.as_bytes())?;
            }
            for line in lines {
                let newline = self.newline;
                self.take(newline)?;
                self.take(line.as_bytes())?;
            }
            Ok(())
        }
    }
    let newline: &'static [u8] = match line_ending {
        LineEnding::CrLf => b"\r\n",
        LineEnding::Cr => b"\r",
        LineEnding::None | LineEnding::Lf | LineEnding::Mixed => b"\n",
    };
    // Written as it is held, the two lengths tell most edits apart at once.
    if newline == b"\n" && text.len() != saved.len() {
        return false;
    }
    let mut against = Against {
        rest: saved.as_bytes(),
        newline,
    };
    std::fmt::Write::write_fmt(&mut against, format_args!("{text}")).is_ok()
        && against.rest.is_empty()
}

/// What a look at the disk found for one open file.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
enum OnDisk {
    /// The same text, written again: the stamp to keep from now on.
    Touched(DiskStamp),
    /// Other text.
    Changed(DiskChange),
    /// A file too large for this machine to read, as an open would refuse
    /// it: why, in the words the open says it in, and its length and time.
    Refused(String, Option<Seen>),
    /// No file there: it was deleted, or moved away.
    Missing,
    /// A file there that did not read, or not as text: why.
    Unreadable(String),
}

/// What the file's length and time on disk say of it.
#[cfg(not(target_arch = "wasm32"))]
enum ByMetadata<'a> {
    /// Enough: the file is as last read or written, or it is still known
    /// to be deleted.
    Settled,
    /// No file there any more, since the stamp was taken.
    Missing(&'a DiskStamp),
    /// They moved since the stamp was taken: the file's text decides.
    Moved(&'a DiskStamp),
    /// They could not be read: why.
    Unreadable(&'a DiskStamp, String),
}

/// Look at the file's length and time on disk: the same as when it was
/// last read or written means unchanged. Nothing of the file is read. A
/// file known to be deleted that is there again is read whatever its
/// length and time, as a file put back where it was keeps both. One whose
/// change waits for the reader's answer is held against that change, so a
/// file put back as it was is noticed.
#[cfg(not(target_arch = "wasm32"))]
fn by_metadata(file: &OpenFile) -> ByMetadata<'_> {
    if file.pending_save.is_some() {
        return ByMetadata::Settled;
    }
    let Some(stamp) = &file.disk else {
        return ByMetadata::Settled;
    };
    let metadata = match std::fs::metadata(&file.path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return if file.deleted {
                ByMetadata::Settled
            } else {
                ByMetadata::Missing(stamp)
            };
        }
        Err(error) => return ByMetadata::Unreadable(stamp, error.to_string()),
    };
    let known = file
        .disk_change
        .as_ref()
        .map_or(stamp, |change| &change.stamp);
    if !file.deleted && metadata.len() == known.len && metadata.modified().ok() == known.modified {
        return ByMetadata::Settled;
    }
    ByMetadata::Moved(stamp)
}

/// The length and time on disk of the file at `path`, as a check that read
/// it notes them; none where there is no such file.
#[must_use]
pub fn read_seen(path: &Path) -> Option<Seen> {
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()))
}

/// Read the file at `path` and tell its text against `since`, what was
/// last read from or written to it. A file grown past what this machine can
/// hold is not read, as an open would not read it.
#[cfg(not(target_arch = "wasm32"))]
fn read_against(path: &Path, since: &DiskStamp, messages: MessageCatalog) -> OnDisk {
    if let Some(refused) = super::deck_memory::refusal_before_reading(path, messages) {
        return OnDisk::Refused(refused, read_seen(path));
    }
    let (bytes, seen) = match read_settled(path, |path| std::fs::read(path)) {
        Ok(read) => read,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return OnDisk::Missing,
        Err(error) => return OnDisk::Unreadable(error.to_string()),
    };
    let (text, encoding, line_ending) = match decoded(&bytes, messages) {
        Ok(decoded) => decoded,
        Err(why) => return OnDisk::Unreadable(why),
    };
    let now = stamp_of(path, &text, &bytes, Some(seen));
    if now.bytes == since.bytes && now.identity == since.identity {
        return OnDisk::Touched(now);
    }
    // What the editor reads of the text when it first shows it is made here,
    // away from the frame that puts it in the tab.
    text.ready_for_editor();
    OnDisk::Changed(DiskChange {
        text,
        encoding,
        line_ending,
        stamp: now,
    })
}

/// The frame collects metadata and changed files as one batch, followed
/// by path resolution for the current version of the deck before Run.
#[derive(Debug, Clone, Default)]
pub struct DiskLooks {
    #[cfg(not(target_arch = "wasm32"))]
    checking: Option<jobs::Job<Looked>>,
    #[cfg(not(target_arch = "wasm32"))]
    resolving: Option<jobs::Job<Resolved>>,
    #[cfg(not(target_arch = "wasm32"))]
    resolved: Option<Result<Resolved, String>>,
    #[cfg(not(target_arch = "wasm32"))]
    failure: Option<String>,
    /// Whether the look under way is made for a run, which then says which
    /// of its files could not be checked.
    #[cfg(not(target_arch = "wasm32"))]
    before_run: bool,
    /// The files too large to read, by their length and time when that was
    /// said: it is said once for each change.
    #[cfg(not(target_arch = "wasm32"))]
    refused: std::collections::HashMap<PathBuf, Option<Seen>>,
    /// Why files could not be checked, to be said.
    warnings: Vec<String>,
}

impl DiskLooks {
    /// Why files looked at could not be checked, each said once.
    pub fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.checking.is_none() && self.resolving.is_none()
        }
        #[cfg(target_arch = "wasm32")]
        true
    }
}

/// What a look at the disk found: the open files that changed, the decks
/// one of whose files no tab holds moved since their check read it, and the
/// project's decks not open whose file is not there.
#[cfg(not(target_arch = "wasm32"))]
type Looked = (Vec<DiskLook>, Vec<DeckId>, Vec<DeckId>);

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
struct DiskLook {
    id: DeckId,
    include: Option<String>,
    path: PathBuf,
    since: DiskStamp,
    found: OnDisk,
}

/// Look at the open deck's files on disk ([`look_at_disk`]), and name once
/// each backup an interrupted Save As left beside one of them, found when
/// the file was opened or saved and kept as it may be the only copy.
#[cfg(not(target_arch = "wasm32"))]
pub fn check_disk(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    looks: &mut DiskLooks,
    messages: MessageCatalog,
) -> Vec<String> {
    let files = netlist
        .decks
        .all_files()
        .map(|file| file.path.as_path())
        .collect::<Vec<_>>();
    let mut notices = source_file::kept_backups(&files)
        .iter()
        .map(|backup| {
            messages.format(
                MessageId::NetlistSaveAsBackupKept,
                &[("path", &backup.display().to_string())],
            )
        })
        .collect::<Vec<_>>();
    notices.extend(look_at_disk(model, netlist, looks, messages));
    notices
}

/// Have each open deck go by the file that the project keeps it in, and look
/// at the disk for what is in there.
pub fn follow_files(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    looks: &mut DiskLooks,
    messages: MessageCatalog,
) -> Vec<String> {
    let content = &model.workspace.content;
    for deck in &content.decks {
        let path = deck.file_path(content.project.data_root());
        if let Some(path) = path
            && let Some(file) = netlist.decks.file_mut(deck.id, None)
            && !same_file_path(&file.path, &path)
        {
            file.goes_by(path);
        }
    }
    check_disk(model, netlist, looks, messages)
}

/// Stat and read on the same worker. A network stat can block just as
/// long as a read. A batch uses one worker independent of the tab count.
#[cfg(not(target_arch = "wasm32"))]
fn look_at_disk(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    looks: &mut DiskLooks,
    messages: MessageCatalog,
) -> Vec<String> {
    let decks = netlist
        .decks
        .iter()
        .filter(|deck| !deck.is_stored())
        .filter_map(|deck| netlist.decks.snapshot(deck.id))
        .collect::<Vec<_>>();
    // The project's decks no tab holds are looked for too, by whether their
    // file is there: the list marks one that is not.
    let folder = model.workspace.content.project.data_root();
    let unopened = model
        .workspace
        .content
        .decks
        .iter()
        .filter(|deck| !netlist.decks.contains(deck.id))
        .filter_map(|deck| Some((deck.id, deck.file_path(folder)?)))
        .collect::<Vec<_>>();
    if looks.checking.is_some() {
        return Vec::new();
    }
    if decks.is_empty() && unopened.is_empty() {
        looks.before_run = false;
        return Vec::new();
    }
    looks.failure = None;
    let job = jobs::Job::start(move |cancel| {
        let mut changes = Vec::new();
        let mut moved = Vec::new();
        let mut missing = Vec::new();
        for (id, path) in &unopened {
            cancel.check()?;
            if !path.exists() {
                missing.push(*id);
            }
        }
        for deck in &decks {
            for (index, file) in std::iter::once(&deck.root)
                .chain(&deck.includes)
                .enumerate()
            {
                cancel.check()?;
                let (since, found) = match by_metadata(file) {
                    ByMetadata::Settled => continue,
                    ByMetadata::Missing(since) => (since, OnDisk::Missing),
                    ByMetadata::Moved(since) => (since, read_against(&file.path, since, messages)),
                    ByMetadata::Unreadable(since, why) => (since, OnDisk::Unreadable(why)),
                };
                changes.push(DiskLook {
                    id: deck.id,
                    include: (index > 0).then(|| file.key()),
                    path: file.path.clone(),
                    since: since.clone(),
                    found,
                });
            }
            // A file the deck reads that no tab holds is looked at the same
            // way: its length and time, nothing of its text.
            for read in deck.unopened_includes() {
                cancel.check()?;
                if read_seen(&read.path) != read.seen {
                    moved.push(deck.id);
                    break;
                }
            }
        }
        Ok((changes, moved, missing))
    });
    match job {
        Ok(job) => looks.checking = Some(job),
        Err(error) => {
            let error = error.text(messages);
            looks.failure = Some(error.clone());
            return vec![error];
        }
    }
    if reads_away() {
        Vec::new()
    } else {
        land_disk_looks(model, netlist, looks, messages)
    }
}

/// Where there is no file system, nothing on disk changes.
#[cfg(target_arch = "wasm32")]
pub fn check_disk(
    _model: &mut Model,
    _netlist: &mut NetlistDocumentState,
    _looks: &mut DiskLooks,
    _messages: crate::workbench::MessageCatalog,
) -> Vec<String> {
    Vec::new()
}

/// Take in the looks at the disk that have ended, as [`check_disk`] takes
/// what it finds: each for a file of the open deck still as it was when its
/// look started; a file read, written or reloaded since keeps what that
/// gave it. The notices to show: one for each file read again.
#[cfg(not(target_arch = "wasm32"))]
pub fn land_disk_looks(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    looks: &mut DiskLooks,
    messages: crate::workbench::MessageCatalog,
) -> Vec<String> {
    if let Some(result) = looks.resolving.as_ref().and_then(jobs::Job::poll) {
        looks.resolved = Some(result.map_err(|error| error.text(messages)));
        looks.resolving = None;
    }
    let Some(result) = looks.checking.as_ref().and_then(jobs::Job::poll) else {
        return Vec::new();
    };
    looks.checking = None;
    let before_run = std::mem::take(&mut looks.before_run);
    let run_deck = netlist
        .run_deck()
        .map(|deck| deck.id)
        .filter(|_| before_run);
    let (changes, moved, missing) = match result {
        Ok(found) => found,
        Err(error) => {
            let error = error.text(messages);
            looks.failure = Some(error.clone());
            return vec![error];
        }
    };
    netlist.missing_decks = missing;
    // The check reads the deck again, and with it the file that moved.
    if moved.iter().any(|id| netlist.decks.contains(*id)) {
        netlist.reads_changed = netlist.reads_changed.wrapping_add(1);
    }
    let mut notices = Vec::new();
    for look in changes {
        let current = netlist
            .decks
            .file(look.id, look.include.as_deref())
            .is_some_and(|file| {
                file.pending_save.is_none()
                    && file.path == look.path
                    && file.disk.as_ref() == Some(&look.since)
            });
        if current {
            looks.warnings.extend(unchecked(
                netlist,
                &look,
                run_deck == Some(look.id),
                &mut looks.refused,
                messages,
            ));
            notices.extend(take_look(
                model,
                netlist,
                look.id,
                look.include.as_deref(),
                look.found,
                messages,
            ));
        }
    }
    notices
}

/// Where there is no file system, no look at the disk is under way.
#[cfg(target_arch = "wasm32")]
pub fn land_disk_looks(
    _model: &mut Model,
    _netlist: &mut NetlistDocumentState,
    _looks: &mut DiskLooks,
    _messages: crate::workbench::MessageCatalog,
) -> Vec<String> {
    Vec::new()
}

/// What is said of the file `look` could not check. Made for a run, it says
/// that the run takes the text shown; a file with edits is saved first, and
/// that says why it cannot be. Otherwise only a file grown past what this
/// machine can read is told, once for each change (`refused`): one that did
/// not read may be held by another program for a moment.
#[cfg(not(target_arch = "wasm32"))]
fn unchecked(
    netlist: &NetlistDocumentState,
    look: &DiskLook,
    before_run: bool,
    refused: &mut std::collections::HashMap<PathBuf, Option<Seen>>,
    messages: MessageCatalog,
) -> Option<String> {
    let (why, told) = match &look.found {
        OnDisk::Unreadable(why) => (why, true),
        OnDisk::Refused(why, seen) => (
            why,
            refused.insert(look.path.clone(), *seen).as_ref() == Some(seen),
        ),
        OnDisk::Touched(_) | OnDisk::Changed(_) | OnDisk::Missing => {
            refused.remove(&look.path);
            return None;
        }
    };
    let edited = netlist
        .decks
        .file(look.id, look.include.as_deref())
        .is_some_and(|file| file.dirty);
    if before_run && !edited {
        return Some(messages.format(
            MessageId::NetlistRunUnchecked,
            &[("name", &file_name(&look.path)), ("why", why)],
        ));
    }
    (!told).then(|| why.clone())
}

/// Take what a look at the disk found for the file `include` names (the
/// deck for `None`) of the open deck `deck`: the stamp of the same text
/// written again; a change on
/// disk read into a tab with no edits, or shown on one holding edits; a
/// file deleted, whose tab keeps its text and says so until Save writes it
/// again or the file is back. The notice to show for a file read again or
/// for one deleted. A file that could not be read keeps what its tab holds
/// ([`unchecked`] says so).
#[cfg(not(target_arch = "wasm32"))]
fn take_look(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    deck: DeckId,
    include: Option<&str>,
    found: OnDisk,
    messages: crate::workbench::MessageCatalog,
) -> Option<String> {
    let file = netlist.decks.file_mut(deck, include)?;
    match found {
        OnDisk::Unreadable(_) | OnDisk::Refused(..) => None,
        OnDisk::Missing if file.deleted => None,
        OnDisk::Missing => {
            // What changed on disk under the edits is gone with the file.
            file.deleted = true;
            file.disk_change = None;
            Some(messages.format(
                MessageId::NetlistDeckDeletedOnDisk,
                &[("name", &file.name())],
            ))
        }
        OnDisk::Touched(stamp) => {
            // The disk holds what the tab was read from, so nothing is left
            // to ask about a change seen before.
            file.deleted = false;
            file.disk_change = None;
            file.disk = Some(stamp);
            None
        }
        OnDisk::Changed(change) if file.dirty => {
            file.deleted = false;
            file.disk_change = Some(Box::new(change));
            None
        }
        OnDisk::Changed(change) => {
            file.deleted = false;
            let name = file.name();
            take_disk_text(model, netlist, deck, include, change, messages);
            Some(messages.format(MessageId::NetlistDeckReloadedChanged, &[("name", &name)]))
        }
    }
}

/// A file of an open deck that changed on disk while its tab held edits,
/// and waits for the reader to reload it or keep theirs, with its deck.
fn changed_under_edits<'a>(
    netlist: &'a NetlistDocumentState,
    path: Option<&Path>,
) -> Option<(&'a OpenDeck, &'a OpenFile)> {
    netlist.decks.iter().find_map(|deck| {
        netlist
            .decks
            .files_of(deck.id)
            .find(|file| file.disk_change.is_some() && path.is_none_or(|path| path == file.path))
            .map(|file| (deck, file))
    })
}

/// Bring the changed file to the front, including when the initiating
/// command ran from another page or the include's tab was hidden.
pub fn show_conflict(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    messages: MessageCatalog,
) -> bool {
    show_conflict_at(model, netlist, open_documents, messages, None)
}

/// Focus the conflict of the pending Run, even if other tabs also have conflicts.
pub(crate) fn show_conflict_at(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    messages: MessageCatalog,
    path: Option<&Path>,
) -> bool {
    let Some((deck, file)) = changed_under_edits(netlist, path) else {
        return false;
    };
    let (id, path) = (deck.id, file.path.clone());
    if deck.root.path == path {
        show_deck(model, netlist, id)
    } else {
        show_include(model, netlist, open_documents, id, &path, messages).is_ok()
    }
}

/// Whether a file of the open deck changed on disk while its tab held
/// edits, and waits for the reader to reload it or keep theirs.
#[must_use]
pub fn waits_for_answer(netlist: &NetlistDocumentState, path: &Path) -> bool {
    changed_under_edits(netlist, Some(path)).is_some()
}

/// Put what is on disk in the tab of the file `include` names (the deck for
/// `None`) of the open deck `deck`, as an edit Undo takes back; the file
/// then holds no edits.
fn take_disk_text(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    deck: DeckId,
    include: Option<&str>,
    change: DiskChange,
    messages: MessageCatalog,
) {
    let Some(original) = netlist
        .decks
        .file(deck, include)
        .map(|file| file.text.clone())
    else {
        return;
    };
    let DiskChange {
        text,
        encoding,
        line_ending,
        stamp,
    } = change;
    // The tab's text and the text read, shared: what the tab held is what
    // Undo puts back, and nothing of either is copied.
    let replacement = OwnedNetlistReplacement::of_texts(include, original, text, 1);
    let _ = crate::workbench::documents::netlist_document::apply_deck_replacements_as(
        model,
        netlist,
        deck,
        vec![replacement],
        messages.text(MessageId::NetlistRereadStep),
    );
    if let Some(file) = netlist.decks.file_mut(deck, include) {
        file.encoding = encoding;
        file.line_ending = line_ending;
        file.disk = Some(stamp);
        file.dirty = false;
        file.deleted = false;
        file.disk_change = None;
    }
    // The deck read again is weighed as an open weighs it: its language
    // features are off when its indexes need more memory than is free.
    super::deck_memory::weigh(&mut netlist.decks, deck);
}

/// Reload: drop the edits on the tab of the file `include` names (the deck
/// for `None`) of the deck in front for what is on disk.
pub fn reload_from_disk(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    include: Option<&str>,
    messages: MessageCatalog,
) -> Result<(), String> {
    let deck = netlist
        .front_deck_id()
        .ok_or_else(|| not_open(messages, include))?;
    let file = netlist
        .decks
        .file_mut(deck, include)
        .ok_or_else(|| not_open(messages, include))?;
    let change = file
        .disk_change
        .take()
        .ok_or_else(|| nothing_newer(messages, file))?;
    take_disk_text(model, netlist, deck, include, *change, messages);
    Ok(())
}

/// Keep mine: the tab of the deck in front keeps its edits, and the next
/// Save writes them over what is on disk.
pub fn keep_mine(netlist: &mut NetlistDocumentState, include: Option<&str>) {
    if let Some(deck) = netlist.front_deck_id()
        && let Some(file) = netlist.decks.file_mut(deck, include)
        && let Some(change) = file.disk_change.take()
    {
        file.disk = Some(change.stamp);
    }
}

/// Compare: the file on disk against the tab's text, side by side in the
/// comparison view, the tab's edits kept.
pub fn compare_with_disk(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    include: Option<&str>,
    messages: MessageCatalog,
) -> Result<(), String> {
    let deck = netlist
        .front_deck_id()
        .ok_or_else(|| not_open(messages, include))?;
    let file = netlist
        .decks
        .file(deck, include)
        .ok_or_else(|| not_open(messages, include))?;
    let change = file
        .disk_change
        .as_deref()
        .ok_or_else(|| nothing_newer(messages, file))?;
    let name = file.name();
    let disk = messages.format(MessageId::NetlistDiffOnDisk, &[("name", &name)]);
    let yours = messages.format(MessageId::NetlistDiffInRSpice, &[("name", &name)]);
    let diff = similar::TextDiff::from_lines(change.text.as_str(), file.text.as_str())
        .unified_diff()
        .context_radius(3)
        .header(&disk, &yours)
        .to_string();
    netlist.generated_diff_source = diff;
    // Closing the view goes back to the tab it was opened from.
    if !netlist.front.is_comparison() && !netlist.front.is_run_input() {
        netlist.comparison_return = netlist.front.clone();
    }
    netlist.comparison_sides = Some((
        crate::workbench::documents::netlist_document::CompareSide::DiskFile(deck),
        crate::workbench::documents::netlist_document::CompareSide::Deck(deck),
    ));
    netlist.comparison_include = include.map(str::to_owned);
    crate::workbench::documents::netlist_document::open_netlist_comparison(model, netlist);
    Ok(())
}

/// Write `file` to its path now: its text, with the separators it was read
/// with, in its encoding, through a temporary file beside it renamed over
/// it; through a symbolic link, to the file it leads to. A file something
/// else changed since it was read is not overwritten, nor one grown past
/// what this machine can read to tell.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_file(file: &mut OpenFile, messages: MessageCatalog) -> Result<(), String> {
    save_file_with(file, messages, &jobs::Cancel::default()).map_err(|error| error.text(messages))
}

#[cfg(not(target_arch = "wasm32"))]
fn save_file_with(
    file: &mut OpenFile,
    messages: MessageCatalog,
    cancel: &jobs::Cancel,
) -> Result<(), jobs::JobError> {
    let _files = hold_deck_files();
    let save = ask_to_save(&file.path);
    file.pending_save = None;
    if file.disk_change.is_some() {
        return Err(messages
            .format(
                MessageId::NetlistSaveChangedOnDisk,
                &[("name", &file.name())],
            )
            .into());
    }
    let mut edit = EditedFile::capture(None, file, save);
    match write_edited_file(&mut edit, messages, cancel) {
        Ok((stamp, line_ending)) => {
            file.line_ending = line_ending;
            mark_committed(&file.path, save, &stamp);
            file.disk = Some(stamp);
            file.dirty = false;
            file.deleted = false;
            Ok(())
        }
        Err(error) => {
            file.disk_change = edit.conflict;
            Err(error)
        }
    }
}

/// Re-read `target`, where the save of `edit` writes ([`source_file::write_target`]),
/// after staging, without trusting timestamps. A new file is authorized
/// only while its destination remains absent; a file deleted on disk since
/// it was read is written again, as nothing there is lost.
#[cfg(not(target_arch = "wasm32"))]
fn validate_write(
    edit: &mut EditedFile,
    target: &Path,
    messages: MessageCatalog,
) -> Result<(), String> {
    let name = file_name(&edit.path);
    let metadata = match std::fs::symlink_metadata(target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(not_saved(messages, &name, &error)),
    };
    if metadata.permissions().readonly() {
        return Err(not_saved(
            messages,
            &name,
            &messages.text(MessageId::NetlistSaveReadOnlyDestination),
        ));
    }
    if let Some(stamp) = &edit.disk {
        match read_against(target, stamp, messages) {
            OnDisk::Touched(_) | OnDisk::Missing => return Ok(()),
            OnDisk::Changed(change) => edit.conflict = Some(Box::new(change)),
            OnDisk::Refused(why, _) => return Err(why),
            OnDisk::Unreadable(why) => {
                return Err(messages.format(
                    MessageId::NetlistSaveUnreadable,
                    &[("name", &name), ("why", &why)],
                ));
            }
        }
    }
    Err(messages.format(MessageId::NetlistSaveChangedOnDisk, &[("name", &name)]))
}

/// Save as files…: write the deck the project keeps as text to `path`, and
/// each file kept with it where a line of the deck reads it from there,
/// each in its own encoding; the project then keeps the deck as the file
/// at `path`, and the deck is read from there. A file of the deck already
/// on disk with other text is not overwritten, and nothing is written then.
#[cfg(not(target_arch = "wasm32"))]
fn save_stored_deck_as_files(
    manager: &rspice_app_state::state::model_library::ModelLibraryManager,
    deck: &OpenDeck,
    path: &Path,
    messages: MessageCatalog,
    cancel: &jobs::Cancel,
) -> Result<OpenDeck, jobs::JobError> {
    let mut writes = vec![(
        path.to_path_buf(),
        deck.root
            .encoding
            .encode(&deck.root.line_ending.write(&deck.root.text))
            .map_err(|error| not_saved(messages, &deck.root.name(), &error))?,
    )];
    for (at, key) in stored_file_places(manager, deck, path, messages)? {
        let Some(file) = deck
            .stored_files
            .iter()
            .flatten()
            .find(|file| file.path == key)
        else {
            continue;
        };
        let bytes = file
            .encoding
            .encode(&file.text)
            .map_err(|error| not_saved(messages, &key, &error))?;
        if let Some((_, other)) = writes.iter().find(|(there, _)| *there == at) {
            if *other == bytes {
                continue;
            }
            return Err(messages
                .format(
                    MessageId::NetlistSaveAsFilesTwice,
                    &[
                        ("name", &deck.root.name()),
                        ("path", &at.display().to_string()),
                    ],
                )
                .into());
        }
        if std::fs::read(&at).is_ok_and(|there| there != bytes) {
            return Err(messages
                .format(
                    MessageId::NetlistSaveAsFilesTaken,
                    &[
                        ("path", &at.display().to_string()),
                        ("name", &deck.root.name()),
                    ],
                )
                .into());
        }
        writes.push((at, bytes));
    }
    let mut outputs = Vec::new();
    for (at, bytes) in writes {
        match std::fs::read(&at) {
            Ok(existing) if existing == bytes => continue,
            Ok(_) => {
                return Err(messages
                    .format(
                        MessageId::NetlistSaveAsFilesTaken,
                        &[
                            ("path", &at.display().to_string()),
                            ("name", &deck.root.name()),
                        ],
                    )
                    .into());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                outputs.push(save_as::Output::new(at, bytes, messages)?)
            }
            Err(e) => return Err(not_saved(messages, &file_name(&at), &e).into()),
        }
    }
    save_as::stage_and_publish(&outputs, messages, cancel)?;
    Ok(OpenDeck {
        id: deck.id,
        root: read_file(path, messages)?,
        stored_files: None,
        read_includes: Arc::from([]),
        language_off: None,
        indexed_anyway: false,
    })
}

/// Where each file kept with the stored `deck` goes when the deck is saved
/// at `path`, with its path in the deck: where each line of the deck, or of
/// one of its files, reads it from the file the line is in, so the saved
/// deck reads the same files; a file no line reads goes beside the deck at
/// its path. A line that reaches above the top of the disk is refused.
#[cfg(not(target_arch = "wasm32"))]
fn stored_file_places(
    manager: &rspice_app_state::state::model_library::ModelLibraryManager,
    deck: &OpenDeck,
    path: &Path,
    messages: MessageCatalog,
) -> Result<Vec<(PathBuf, String)>, String> {
    let files = deck.stored_files.as_deref().unwrap_or_default();
    let name = deck.root.name();
    let text = deck.root.line_ending.write(&deck.root.text).into_owned();
    let (root, sources) = rspice_design::deck::stored_deck_sources(&name, &text, files);
    let bundle = manager
        .seal_execution_sources()
        .and_then(|sealed| sealed.relative_bundle_with(sources.clone()))
        .or_else(|_| {
            rspice_core::netlist::SealedSourceBundle::try_new_relative(sources)
                .map_err(|error| error.to_string())
        })?;
    let mut processor = rspice_core::netlist::IncludeProcessor::new_sealed(&root, bundle);
    // A line the deck cannot read stops the reading; the files after it go
    // beside the deck.
    let _ = processor.expand_content_with_abort(&text, &root, &rspice_core::abort_signal::NoAbort);
    let root_key = rspice_design::deck::stored_file_path(&root);
    let mut read_at = vec![(root_key, path.to_path_buf())];
    let mut places = Vec::<(PathBuf, String)>::new();
    for dependency in processor.resolved_dependencies() {
        let key = rspice_design::deck::stored_file_path(dependency.resolved_path());
        if !files.iter().any(|file| file.path == key) {
            continue;
        }
        let owner = rspice_design::deck::stored_file_path(dependency.owner_path());
        let owners = read_at
            .iter()
            .filter(|(at_key, _)| *at_key == owner)
            .map(|(_, at)| at.clone())
            .collect::<Vec<_>>();
        let requested = dependency.requested_path().trim_matches(['"', '\'']);
        for owner_at in owners {
            let folder = owner_at.parent().unwrap_or(Path::new("."));
            let at = disk_join(folder, requested).ok_or_else(|| {
                messages.format(
                    MessageId::NetlistSaveAsFilesAboveTop,
                    &[
                        ("line", &dependency.directive_line().to_string()),
                        ("file", &owner),
                        ("path", requested),
                        ("folder", &folder.display().to_string()),
                        ("name", &name),
                    ],
                )
            })?;
            let place = (at.clone(), key.clone());
            if !places.contains(&place) {
                places.push(place);
                read_at.push((key.clone(), at));
            }
        }
    }
    let folder = path.parent().unwrap_or(Path::new("."));
    for file in files {
        if !places.iter().any(|(_, key)| *key == file.path) {
            places.push((
                folder.join(file.path.split('/').collect::<PathBuf>()),
                file.path.clone(),
            ));
        }
    }
    Ok(places)
}

/// `requested`, a path a line of a deck names, from `folder` on disk: `..`
/// goes up a folder, and none goes above the top of the disk.
#[cfg(not(target_arch = "wasm32"))]
fn disk_join(folder: &Path, requested: &str) -> Option<PathBuf> {
    let mut at = folder.to_path_buf();
    for part in requested.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                if !at.pop() {
                    return None;
                }
            }
            part => at.push(part),
        }
    }
    Some(at)
}

/// Where in `text` the zero-based `line` writes the path the engine reads as
/// `requested`: the path alone, inside any quotes.
#[must_use]
pub fn named_path_span(text: &str, line: usize, requested: &str) -> Option<Range<usize>> {
    let start = text
        .split_inclusive('\n')
        .take(line)
        .map(str::len)
        .sum::<usize>();
    let row = text.get(start..)?.split('\n').next()?;
    let mut index = 0;
    while index < row.len() {
        let rest = &row[index..];
        let Some(first) = rest.chars().next() else {
            break;
        };
        if first.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        let (from, to, next) = if matches!(first, '"' | '\'') {
            let to = rest[1..].find(first).map_or(row.len(), |at| index + 1 + at);
            (index + 1, to, to + 1)
        } else {
            let to = rest
                .find(|character: char| character.is_ascii_whitespace())
                .map_or(row.len(), |at| index + at);
            (index, to, to)
        };
        if rspice_core::netlist::normalize_source_path_literal(&row[from..to])
            .is_ok_and(|path| path == requested)
        {
            return Some(start + from..start + to);
        }
        index = next;
    }
    None
}

/// The path in a deck kept as text that a file `owner`, a file of the deck
/// by its path in it, reads as `requested`: from the folder `owner` is in,
/// with `..` stopping at the deck's own folder as the deck reads it; or,
/// for a path `outside` the deck, the file by its name beside `owner`.
#[must_use]
pub fn kept_path(owner: &str, requested: &str, outside: bool) -> String {
    let mut parts = owner
        .rsplit_once('/')
        .map(|(folder, _)| folder.split('/').collect::<Vec<_>>())
        .unwrap_or_default();
    if outside {
        let name = requested.rsplit(['/', '\\']).next().unwrap_or(requested);
        parts.push(name.rsplit(':').next().unwrap_or(name));
    } else {
        for part in requested.split(['/', '\\']) {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                part => parts.push(part),
            }
        }
    }
    parts.join("/")
}

/// Why Add file… cannot keep a file for `request` with the open deck, known
/// before any file is asked for, or `None` when it can: the deck must be
/// one the project keeps as text, and the file must have a name of its own
/// to be kept under.
#[must_use]
pub fn add_file_refusal(
    netlist: &NetlistDocumentState,
    request: &crate::state::netlist_diagnostics::DeckFileRequest,
    messages: crate::workbench::MessageCatalog,
) -> Option<String> {
    let Some(deck) = netlist.front_deck().filter(|deck| deck.is_stored()) else {
        return Some(messages.text(MessageId::NetlistAddFileNeedsStoredDeck));
    };
    let name = deck.root.name();
    let keep_as = request.keep_as.as_str();
    (keep_as.is_empty() || keep_as == name).then(|| {
        messages.format(
            MessageId::NetlistAddFileBadName,
            &[("name", &name), ("path", keep_as)],
        )
    })
}

/// Add file…: keep `text`, the file the reader picked, in `encoding`, with
/// the open deck the project keeps as text, under the path `request` asks
/// for, so the line that names it reads it; a line naming an absolute path
/// is rewritten to name the file by its name, an edit Undo takes back. The
/// deck is checked again. What was added, or why nothing was.
pub fn add_file_to_deck(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    request: &crate::state::netlist_diagnostics::DeckFileRequest,
    text: String,
    encoding: TextEncoding,
    messages: crate::workbench::MessageCatalog,
) -> Result<String, String> {
    if let Some(refusal) = add_file_refusal(netlist, request, messages) {
        return Err(refusal);
    }
    let Some(deck) = netlist.front_deck() else {
        return Err(messages.text(MessageId::NetlistAddFileNeedsStoredDeck));
    };
    let name = deck.root.name();
    let keep_as = request.keep_as.as_str();
    let said = |id| messages.format(id, &[("name", &name), ("path", keep_as)]);
    let kept = deck
        .stored_files
        .iter()
        .flatten()
        .find(|file| file.path == keep_as);
    if kept.is_some_and(|file| file.text != text) {
        return Err(said(MessageId::NetlistAddFileClash));
    }
    let added = kept.is_none();
    if let Some(to) = &request.rewrite_to {
        rewrite_named_path(model, netlist, request, to, messages)?;
    }
    let Some(deck) = netlist.front_deck_mut() else {
        return Err(messages.text(MessageId::NetlistNoDeckOpen));
    };
    let file = StoredDeckFile {
        path: keep_as.to_owned(),
        text: text.into(),
        encoding,
    };
    if added {
        if let Some(files) = deck.stored_files.as_mut() {
            files.push(file.clone());
            files.sort_by(|left, right| left.path.cmp(&right.path));
        }
        let content = &mut *model.workspace.content;
        if let Some(stored) = content
            .decks
            .iter_mut()
            .find(|entry| entry.id == deck.id)
            .and_then(crate::state::ProjectDeck::stored_deck_mut)
        {
            stored.files.push(file);
            stored
                .files
                .sort_by(|left, right| left.path.cmp(&right.path));
        }
        content.decks_dirty = true;
    }
    // The deck reads the file it now keeps.
    netlist.next_revision(&model.simulation.source.netlist_content);
    model.invalidate_source_evidence();
    Ok(said(if added {
        MessageId::NetlistAddFileAdded
    } else {
        MessageId::NetlistAddFileAlreadyKept
    }))
}

/// Name the file `request` asks for as `to` on the line that names it,
/// through the editor where the file is open, so Undo takes it back, else
/// in the text the project keeps.
fn rewrite_named_path(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    request: &crate::state::netlist_diagnostics::DeckFileRequest,
    to: &str,
    messages: crate::workbench::MessageCatalog,
) -> Result<(), String> {
    let deck = netlist
        .front_deck()
        .ok_or_else(|| messages.text(MessageId::NetlistNoDeckOpen))?;
    let id = deck.id;
    let include = (request.owner != deck.root.name()).then_some(request.owner.as_str());
    let open = netlist
        .decks
        .file(id, include)
        .map(|file| file.text.as_str().to_owned());
    let text = match &open {
        Some(text) => text.clone(),
        None => deck
            .stored_files
            .iter()
            .flatten()
            .find(|file| file.path == request.owner)
            .map(|file| file.text.as_str().to_owned())
            .ok_or_else(|| {
                messages.format(
                    MessageId::NetlistAddFileOwnerGone,
                    &[("file", &request.owner)],
                )
            })?,
    };
    let span = named_path_span(&text, request.line, &request.requested).ok_or_else(|| {
        messages.format(
            MessageId::NetlistAddFileLineMoved,
            &[
                ("line", &(request.line + 1).to_string()),
                ("file", &request.owner),
                ("path", &request.requested),
            ],
        )
    })?;
    let mut changed = text.clone();
    changed.replace_range(span, to);
    if open.is_some() {
        let edit = match include {
            None => crate::workbench::documents::netlist_document::OwnedNetlistReplacement::root(
                &text, changed, 1,
            ),
            Some(key) => {
                crate::workbench::documents::netlist_document::OwnedNetlistReplacement::dependency(
                    key, &text, changed, 1,
                )
            }
        };
        crate::workbench::documents::netlist_document::replace_deck_files(
            model,
            netlist,
            vec![edit],
            messages,
        )?;
        return Ok(());
    }
    if let Some(file) = netlist
        .decks
        .get_mut(id)
        .and_then(|deck| deck.stored_files.as_mut())
        .and_then(|files| files.iter_mut().find(|file| file.path == request.owner))
    {
        file.text = changed.clone().into();
    }
    let content = &mut *model.workspace.content;
    if let Some(file) = content
        .decks
        .iter_mut()
        .find(|entry| entry.id == id)
        .and_then(crate::state::ProjectDeck::stored_deck_mut)
        .and_then(|stored| {
            stored
                .files
                .iter_mut()
                .find(|file| file.path == request.owner)
        })
    {
        file.text = changed.into();
    }
    content.decks_dirty = true;
    Ok(())
}

/// Export deck…: the name and bytes of the open deck the project keeps as
/// text, alone in its own encoding, or with `with_files` with the files
/// kept with it as one ZIP named after it.
pub fn export_stored_deck(
    model: &Model,
    netlist: &NetlistDocumentState,
    with_files: bool,
    messages: MessageCatalog,
) -> Result<(String, Vec<u8>), String> {
    let id = netlist
        .front_deck()
        .filter(|deck| deck.is_stored())
        .map(|deck| deck.id)
        .ok_or_else(|| messages.text(MessageId::NetlistExportNeedsStoredDeck))?;
    let deck = model
        .workspace
        .content
        .decks
        .iter()
        .find(|deck| deck.id == id)
        .and_then(crate::state::ProjectDeck::stored_deck)
        .ok_or_else(|| messages.text(MessageId::NetlistDeckNotInProject))?;
    if !with_files {
        let text = deck.encoding.encode(&deck.text);
        return Ok((deck.name.clone(), text.map_err(|error| error.to_string())?));
    }
    let stem = deck
        .name
        .rsplit_once('.')
        .map_or(deck.name.as_str(), |(stem, _)| stem);
    Ok((
        format!("{stem}.zip"),
        crate::workbench::workflows::deck_import::export_zip(deck)?,
    ))
}

/// The text of a deck saved from the generated netlist `source`: a first
/// line naming the design and when, then the netlist as generated.
#[must_use]
pub fn deck_from_generated(source: &str, design: &str, when: &str) -> String {
    let mut deck = format!("* {design} netlist, saved as a deck {when}\n");
    deck.push_str(source);
    if !deck.ends_with('\n') {
        deck.push('\n');
    }
    deck
}

/// The ordered search settings, captured without probing network folders.
/// Construct the resolver, which checks those folders, on a file worker.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
struct Search {
    project: crate::state::ProjectDescriptor,
    libraries: Vec<PathBuf>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Search {
    fn capture(model: &Model) -> Self {
        Self {
            project: model.workspace.content.project.clone(),
            libraries: model.library_folders().to_vec(),
        }
    }

    fn current(&self, model: &Model) -> bool {
        let project = &model.workspace.content.project;
        self.project.data_root() == project.data_root()
            && self.project.include_search_paths() == project.include_search_paths()
            && self.libraries == model.library_folders()
    }

    fn chain(&self) -> rspice_simulation::netlist_preparation::IncludeSearchChain {
        rspice_simulation::netlist_preparation::IncludeSearchChain::for_project(
            &self.project,
            &self.libraries,
        )
    }
}

/// Fingerprint dependencies when Run begins waiting for compilation, then
/// once more when compilation finishes. No frame traverses the include tree.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
pub struct QueuedFiles {
    search: Search,
    job: jobs::Job<[u8; 32]>,
    initial: Option<[u8; 32]>,
}

#[cfg(not(target_arch = "wasm32"))]
impl QueuedFiles {
    fn read(search: Search, deck: DeckFiles) -> Result<jobs::Job<[u8; 32]>, jobs::JobError> {
        jobs::Job::start(move |cancel| {
            use sha2::Digest as _;
            let mut hash = sha2::Sha256::new();
            let edges = dependencies_with(&search.chain(), &deck)?;
            let mut seen = HashSet::new();
            for path in std::iter::once(deck.root.path.as_path())
                .chain(edges.iter().map(|e| e.resolved_path()))
            {
                cancel.check()?;
                let bytes = path.as_os_str().as_encoded_bytes();
                hash.update(bytes.len().to_le_bytes());
                hash.update(bytes);
                if seen.insert(path) {
                    let data = std::fs::read(path).map_err(|e| e.to_string())?;
                    hash.update(sha2::Sha256::digest(data));
                }
            }
            Ok(hash.finalize().into())
        })
    }

    pub fn begin(model: &Model, deck: &DeckFiles) -> Result<Self, jobs::JobError> {
        let search = Search::capture(model);
        let job = Self::read(search.clone(), deck.clone())?;
        Ok(Self {
            search,
            job,
            initial: None,
        })
    }

    pub fn unchanged(&mut self, model: &Model, deck: &DeckFiles) -> Option<bool> {
        if !self.search.current(model) {
            return Some(false);
        }
        let Ok(hash) = self.job.poll()? else {
            return Some(false);
        };
        if let Some(initial) = self.initial {
            return Some(hash == initial);
        }
        self.initial = Some(hash);
        let Ok(recheck) = Self::read(self.search.clone(), deck.clone()) else {
            return Some(false);
        };
        self.job = recheck;
        Some(self.job.poll()? == Ok(hash))
    }
}

/// Resolve dependencies with the same search chain as preparation. Open
/// includes shadow only their own canonical paths, including nested files.
#[cfg(not(target_arch = "wasm32"))]
pub fn dependencies(
    model: &Model,
    deck: &DeckFiles,
) -> Result<Vec<rspice_core::netlist::ResolvedIncludeDependency>, String> {
    dependencies_with(&model.include_search_chain(), deck)
}

/// The deck's text with its includes read in, and [`dependencies`].
#[cfg(not(target_arch = "wasm32"))]
pub fn expanded_with_dependencies(
    model: &Model,
    deck: &DeckFiles,
) -> Result<(String, Vec<rspice_core::netlist::ResolvedIncludeDependency>), String> {
    expanded_with(&model.include_search_chain(), deck)
}

#[cfg(not(target_arch = "wasm32"))]
fn dependencies_with(
    chain: &rspice_simulation::netlist_preparation::IncludeSearchChain,
    deck: &DeckFiles,
) -> Result<Vec<rspice_core::netlist::ResolvedIncludeDependency>, String> {
    expanded_with(chain, deck).map(|(_, dependencies)| dependencies)
}

#[cfg(not(target_arch = "wasm32"))]
fn expanded_with(
    chain: &rspice_simulation::netlist_preparation::IncludeSearchChain,
    deck: &DeckFiles,
) -> Result<(String, Vec<rspice_core::netlist::ResolvedIncludeDependency>), String> {
    if deck.is_stored() {
        return Ok((deck.root.text.to_string(), Vec::new()));
    }
    let mut processor = rspice_core::netlist::IncludeProcessor::new(&deck.root.path);
    chain.apply_to(&mut processor);
    for file in &deck.includes {
        processor.add_editor_source(
            &file.path,
            Arc::from(file.line_ending.write(&file.text).as_ref()),
        );
    }
    let expanded = processor
        .expand_content(&deck.root.text, &deck.root.path)
        .map_err(|error| error.to_string())?;
    Ok((expanded, processor.resolved_dependencies().to_vec()))
}

/// Whether `a` and `b` name one file as a tab and the check write it: the
/// check names a file by its canonical path, which on Windows starts with
/// the verbatim prefix `\\?\` a tab's path does not, and Windows paths
/// ignore ASCII case and accept either slash. Called when drawing a frame,
/// so compare borrowed paths without querying the disk.
pub fn same_file_path(a: &Path, b: &Path) -> bool {
    // Keep UNC paths distinct from relative paths without constructing a
    // new string for the leading slashes of a verbatim UNC path.
    fn plain(path: &Path) -> (bool, &[u8]) {
        let bytes = path.as_os_str().as_encoded_bytes();
        if let Some(share) = bytes.strip_prefix(r"\\?\UNC\".as_bytes()) {
            (true, share)
        } else if let Some(local) = bytes.strip_prefix(r"\\?\".as_bytes()) {
            (false, local)
        } else if let [b'\\' | b'/', b'\\' | b'/', share @ ..] = bytes {
            (true, share)
        } else {
            (false, bytes)
        }
    }
    if !cfg!(windows) {
        return a.as_os_str() == b.as_os_str();
    }
    let (unc_a, a) = plain(a);
    let (unc_b, b) = plain(b);
    unc_a == unc_b
        && a.len() == b.len()
        && a.iter().zip(b).all(|(&x, &y)| {
            x.eq_ignore_ascii_case(&y) || matches!((x, y), (b'\\', b'/') | (b'/', b'\\'))
        })
}

/// Physical identity used for dirty buffers as well as include edges.
pub fn file_identity(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
struct Resolved {
    deck: DeckFiles,
    search: Search,
    paths: HashSet<PathBuf>,
}

#[cfg(not(target_arch = "wasm32"))]
fn run_paths(
    chain: &rspice_simulation::netlist_preparation::IncludeSearchChain,
    deck: &DeckFiles,
    messages: MessageCatalog,
) -> Result<HashSet<PathBuf>, String> {
    let mut paths = HashSet::from([file_identity(&deck.root.path)]);
    let mut seen = std::collections::HashMap::new();
    let mut aliases = Vec::new();
    let mut dirty = HashSet::new();
    for file in std::iter::once(&deck.root).chain(&deck.includes) {
        let key = file_identity(&file.path);
        aliases.push((file.path.clone(), key.clone()));
        if file.dirty {
            dirty.insert(key.clone());
        }
        if let Some(other) = seen.insert(key, &file.text)
            && other != &file.text
        {
            return Err(messages.format(
                MessageId::NetlistRunConflictingEdits,
                &[("path", &file.path.display().to_string())],
            ));
        }
    }
    if deck
        .includes
        .iter()
        .any(|file| file.dirty || file.disk_change.is_some())
    {
        for edge in dependencies_with(chain, deck)? {
            let resolved = file_identity(edge.resolved_path());
            if let Some(other) = edge.resolution().shadowed().find(|candidate| {
                let path = file_identity(candidate.path());
                path != resolved && dirty.contains(&path)
            }) {
                return Err(messages.format(
                    MessageId::NetlistRunShadowedInclude,
                    &[
                        ("requested", edge.requested_path()),
                        ("resolved", &edge.resolved_path().display().to_string()),
                        ("shadowed", &other.path().display().to_string()),
                    ],
                ));
            }
            paths.insert(resolved);
        }
    }
    Ok(aliases
        .into_iter()
        .filter_map(|(path, key)| paths.remove(&key).then_some(path))
        .collect())
}

/// Before a run of the open deck: look at the disk ([`check_disk`]) when
/// `look`, and take each of its files that holds edits as it stands, to be
/// saved before the deck is prepared ([`save_edited_files`]), so the run
/// reads what its tabs show. Until that save is taken in
/// ([`land_saved_before_run`]) a file being saved is not looked at on disk.
/// What the look found, and what the run waits for on disk, when it waits,
/// with no file taken; or why it does not run.
pub fn sync_before_run(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    looks: &mut DiskLooks,
    look: bool,
    messages: crate::workbench::MessageCatalog,
) -> Result<BeforeRun, String> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (model, netlist, looks, look, messages);
        Ok(BeforeRun::default())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        // Another deck's missing file is that deck's: only the deck Run
        // runs holds the run.
        let run_deck = match netlist.run_target() {
            super::netlist_tabs::RunTarget::Deck(id) => Some(id),
            super::netlist_tabs::RunTarget::Plan => None,
        };
        if let Some(missing) = run_deck.and_then(|id| missing_deck_of(model, netlist, id)) {
            return Err(messages.format(
                MessageId::NetlistDeckMissing,
                &[
                    ("name", &missing.name),
                    ("path", &missing.path.display().to_string()),
                ],
            ));
        }
        let notices = if look {
            if let Some(job) = looks.resolving.take() {
                job.cancel();
            }
            looks.resolved = None;
            looks.before_run = true;
            check_disk(model, netlist, looks, messages)
        } else {
            Vec::new()
        };
        if let Some(error) = looks.failure.take() {
            return Err(error);
        }
        let mut paths = HashSet::new();
        if looks.is_empty()
            && let Some(deck) = netlist
                .run_deck()
                .filter(|d| !d.is_stored())
                .and_then(|d| netlist.decks.reading_all(d.id))
        {
            if deck.includes.is_empty() {
                paths.insert(deck.root.path.clone());
            } else {
                if let Some(result) = looks.resolved.take() {
                    let ready = result?;
                    if !deck.same_revision(&ready.deck) || !ready.search.current(model) {
                        return Err(messages.text(MessageId::NetlistRunChangedWhileChecking));
                    }
                    paths = ready.paths;
                } else if reads_away() {
                    let search = Search::capture(model);
                    looks.resolving = Some(
                        jobs::Job::start(move |_| {
                            let paths = run_paths(&search.chain(), &deck, messages)?;
                            Ok(Resolved {
                                deck,
                                search,
                                paths,
                            })
                        })
                        .map_err(|error| error.text(messages))?,
                    );
                } else {
                    paths = run_paths(&model.include_search_chain(), &deck, messages)?;
                }
            }
        }
        let waits = if looks.is_empty() {
            netlist
                .run_deck()
                .and_then(|deck| {
                    std::iter::once(&deck.root)
                        .chain(netlist.decks.shared().map(|held| &held.file))
                        .find(|file| file.disk_change.is_some() && paths.contains(&file.path))
                })
                .map(|changed| {
                    WaitsOnDisk::Answer(
                        messages.format(
                            MessageId::NetlistRunWaitsOnDisk,
                            &[("name", &changed.name())],
                        ),
                        changed.path.clone(),
                    )
                })
        } else {
            Some(WaitsOnDisk::Reading)
        };
        let Some(deck) = netlist
            .run_deck()
            .filter(|deck| waits.is_none() && !deck.is_stored())
            .map(|deck| deck.id)
        else {
            return Ok(BeforeRun {
                notices,
                waits,
                ..BeforeRun::default()
            });
        };
        let unfit = netlist
            .decks
            .run_files_mut(deck)
            .filter(|(_, file)| file.dirty && paths.contains(&file.path))
            .filter_map(|(include, file)| utf8_question::unfit(deck, include, file))
            .collect::<Vec<_>>();
        if !unfit.is_empty() {
            return Ok(BeforeRun {
                notices,
                unfit,
                ..BeforeRun::default()
            });
        }
        let mut edited = Vec::new();
        for (include, file) in netlist.decks.run_files_mut(deck) {
            if !file.dirty || !paths.contains(&file.path) {
                continue;
            }
            let save = ask_to_save(&file.path);
            file.pending_save = Some(save);
            edited.push(EditedFile::capture(include, file, save));
        }
        Ok(BeforeRun {
            notices,
            edited,
            ..BeforeRun::default()
        })
    }
}

/// What a run or check of the open deck finds before it starts: the notices
/// looking at the disk gave, and the files holding edits, as the press took
/// them, which are saved before the deck is prepared; or what it waits for
/// on disk first.
#[derive(Debug, Default)]
pub struct BeforeRun {
    pub notices: Vec<String>,
    pub edited: Vec<EditedFile>,
    /// What the run waits for on the deck's files on disk before the deck
    /// is prepared, when it waits; no file is taken then.
    pub waits: Option<WaitsOnDisk>,
    /// The files to save whose encoding cannot hold what was typed in them,
    /// which the reader is asked about first; no file is taken then.
    pub unfit: Vec<utf8_question::UnfitFile>,
}

/// What a run waits for on the deck's files on disk before the deck is
/// prepared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitsOnDisk {
    /// The read, away from the frame, of files whose length or time moved
    /// since they were read.
    Reading,
    /// The reader's answer for a file changed on disk while its tab held
    /// edits, to reload it or keep theirs: why the run waits, in words.
    Answer(String, PathBuf),
}

/// A file of the open deck holding edits, as a press took it: what saving it
/// before its deck is prepared writes, away from the frame.
#[derive(Debug, Clone)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub struct EditedFile {
    /// The include it is, or `None` for the deck.
    include: Option<String>,
    /// Which save of the file the press asked for ([`ask_to_save`]).
    save: u64,
    path: PathBuf,
    text: RevisedText,
    encoding: TextEncoding,
    line_ending: LineEnding,
    disk: Option<DiskStamp>,
    conflict: Option<Box<DiskChange>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl EditedFile {
    fn capture(include: Option<String>, file: &OpenFile, save: u64) -> Self {
        Self {
            include,
            save,
            path: file.path.clone(),
            text: file.text.clone(),
            encoding: file.encoding,
            line_ending: file.line_ending,
            disk: file.disk.clone(),
            conflict: None,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// What saving a deck's edited files came to: each file, written or not,
/// and why the save stopped, when it did. A failed write stops the save
/// there, as it stops a run.
#[derive(Debug, Default)]
pub struct SavedBeforeRun {
    files: Vec<(EditedFile, Option<(DiskStamp, LineEnding)>)>,
    refusal: Option<String>,
}

impl SavedBeforeRun {
    pub fn written_paths(&self) -> impl Iterator<Item = &Path> {
        self.files
            .iter()
            .filter_map(|(file, result)| result.as_ref().map(|_| file.path.as_path()))
    }

    pub fn canceled(files: Vec<EditedFile>) -> Self {
        Self {
            files: files.into_iter().map(|file| (file, None)).collect(),
            refusal: None,
        }
    }

    /// Why the save stopped, when it did.
    #[must_use]
    pub fn refusal(&self) -> Option<&str> {
        self.refusal.as_deref()
    }
}

/// One save of a deck's files at a time, and none while a run's preparation
/// reads them: a deck's files written away from the frame are written whole
/// before anything else writes or reads them.
#[cfg(not(target_arch = "wasm32"))]
static DECK_FILE_WRITES: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The saves asked of each deck file, counted as they are asked: a save a
/// press asked for writes only while no later save of the same file was
/// asked, so the text a press took never overwrites a newer one the reader
/// saved meanwhile.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default, Clone, Copy)]
struct SaveOrder {
    operation: u64,
    committed: Option<[u8; 32]>,
}

#[cfg(not(target_arch = "wasm32"))]
static DECK_FILE_SAVES_ASKED: std::sync::Mutex<std::collections::BTreeMap<PathBuf, SaveOrder>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

#[cfg(not(target_arch = "wasm32"))]
fn save_order(path: &Path, update: impl FnOnce(&mut SaveOrder)) -> SaveOrder {
    let mut asked = DECK_FILE_SAVES_ASKED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let order = asked.entry(path.to_owned()).or_default();
    update(order);
    *order
}

#[cfg(not(target_arch = "wasm32"))]
fn ask_to_save(path: &Path) -> u64 {
    // One count for every file, so a save is told by its number alone.
    static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    save_order(path, |order| {
        order.operation = ASKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        order.committed = None;
    })
    .operation
}

#[cfg(not(target_arch = "wasm32"))]
fn mark_committed(path: &Path, operation: u64, stamp: &DiskStamp) {
    save_order(path, |order| {
        if order.operation == operation {
            order.committed = Some(stamp.bytes);
        }
    });
}

/// Hold the deck's files for writing, or for reading as a run reads them,
/// until the guard drops.
#[cfg(not(target_arch = "wasm32"))]
fn hold_deck_files() -> std::sync::MutexGuard<'static, ()> {
    DECK_FILE_WRITES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Save `edited`, the files of a deck a press took with edits, in order,
/// away from the frame; the first that does not write stops the save. Holds
/// the deck's files while it writes, so a run pressed again meanwhile reads
/// them once they are written. A file saved again since the press, as the
/// reader's Save saves it, keeps that save: the press's older text is not
/// written over it.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_edited_files(edited: Vec<EditedFile>, messages: MessageCatalog) -> SavedBeforeRun {
    let _files = hold_deck_files();
    let mut saved = SavedBeforeRun::default();
    for mut file in edited {
        let order = save_order(&file.path, |_| {});
        let written = if saved.refusal.is_some() {
            None
        } else if order.operation != file.save {
            // A newer manual Save may win. A *failed* newer Save must
            // never turn into permission to run an unsaved deck.
            use sha2::Digest as _;
            if !order.committed.is_some_and(|digest| {
                std::fs::read(&file.path)
                    .is_ok_and(|bytes| <[u8; 32]>::from(sha2::Sha256::digest(bytes)) == digest)
            }) {
                saved.refusal = Some(messages.format(
                    MessageId::NetlistRunNewerSaveFailed,
                    &[("path", &file.path.display().to_string())],
                ));
            }
            None
        } else {
            match write_edited_file(&mut file, messages, &jobs::Cancel::default()) {
                Ok(written) => {
                    mark_committed(&file.path, file.save, &written.0);
                    Some(written)
                }
                Err(why) => {
                    saved.refusal = Some(why.text(messages));
                    None
                }
            }
        };
        saved.files.push((file, written));
    }
    saved
}

/// Write `file` as [`save_file`] writes a file: its stamp and the line
/// ending it was written with.
#[cfg(not(target_arch = "wasm32"))]
fn write_edited_file(
    file: &mut EditedFile,
    messages: MessageCatalog,
    cancel: &jobs::Cancel,
) -> Result<(DiskStamp, LineEnding), jobs::JobError> {
    let name = file_name(&file.path);
    // A file that had one line and no separator takes the editor's.
    let line_ending = match file.line_ending {
        LineEnding::None => LineEnding::detect(&file.text),
        line_ending => line_ending,
    };
    let bytes = file
        .encoding
        .encode(&line_ending.write(&file.text))
        .map_err(|error| not_saved(messages, &name, &error))?;
    // Staged beside the file the save writes, so it takes that file's place
    // on one file system.
    let target = source_file::write_target(&file.path);
    let staged = source_file::NewText::stage(&target, &bytes).map_err(|error| match error {
        source_file::StageError::NotCreated(temporary, error) => messages.format(
            MessageId::NetlistSaveNotStaged,
            &[
                ("name", &name),
                ("temporary", &temporary.display().to_string()),
                ("error", &error.to_string()),
            ],
        ),
        source_file::StageError::NotWritten(error) => not_saved(messages, &name, &error),
    })?;
    validate_write(file, &target, messages)?;
    cancel.check()?;
    staged
        .publish()
        .map_err(|error| not_saved(messages, &name, &error))?;
    Ok((disk_stamp(&file.path, &file.text, &bytes), line_ending))
}

/// Take what saving the deck's edited files came to into the open deck:
/// each file written is held to what was written, and holds no edits unless
/// it was edited since the press; a file not written is as it was. Why the
/// save stopped, when it did.
pub fn land_saved_before_run(
    netlist: &mut NetlistDocumentState,
    saved: SavedBeforeRun,
) -> Option<String> {
    let SavedBeforeRun { files, refusal } = saved;
    for (edited, written) in files {
        // The file is told by its save, wherever it is now. A save the
        // reader made meanwhile holds the file to what it wrote.
        let Some(file) = netlist.decks.saving_mut(edited.save) else {
            continue;
        };
        file.pending_save = None;
        match written {
            Some((stamp, line_ending)) => {
                file.disk = Some(stamp);
                file.deleted = false;
                if file.line_ending == LineEnding::None {
                    file.line_ending = line_ending;
                }
                file.dirty = file.text.revision() != edited.text.revision();
            }
            None => file.disk_change = edited.conflict,
        }
    }
    refusal
}

/// The saves of decks' files made before their preparation, in flight; the
/// frame loop takes each in once it is made, whether or not the preparation
/// went on.
#[derive(Debug, Clone, Default)]
pub struct DeckSaves(Vec<Arc<Mutex<mpsc::Receiver<SavedBeforeRun>>>>);

impl DeckSaves {
    /// Wait for the save `save` will say it made.
    pub fn push(&mut self, save: mpsc::Receiver<SavedBeforeRun>) {
        self.0.push(Arc::new(Mutex::new(save)));
    }

    /// The saves made since the last call, in the order they were asked for.
    pub fn take_landed(&mut self) -> Vec<SavedBeforeRun> {
        let mut landed = Vec::new();
        self.0.retain(|save| {
            let Ok(save) = save.lock() else {
                return false;
            };
            match save.try_recv() {
                Ok(saved) => {
                    landed.push(saved);
                    false
                }
                Err(mpsc::TryRecvError::Empty) => true,
                Err(mpsc::TryRecvError::Disconnected) => false,
            }
        });
        landed
    }
}

/// How many of the open deck's files hold work not on disk: edits, or the
/// text of a file deleted on disk.
#[must_use]
pub fn unsaved_files(netlist: &NetlistDocumentState) -> usize {
    netlist
        .decks
        .iter()
        .filter(|deck| !deck.is_stored())
        .map(|deck| {
            netlist
                .decks
                .files_of(deck.id)
                .filter(|file| file.holds_unsaved_work())
                .count()
        })
        .sum()
}

/// A deck of the project whose file is not where the project says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingDeck {
    pub id: DeckId,
    pub name: String,
    pub path: PathBuf,
}

/// The first deck whose tab stands in its missing state: the page could not
/// open it because its file is not where the project says.
#[must_use]
pub fn missing_deck(model: &Model, netlist: &NetlistDocumentState) -> Option<MissingDeck> {
    missing_decks(model, netlist).next()
}

/// Every deck whose tab stands in its missing state, in tab order.
pub fn missing_decks<'a>(
    model: &'a Model,
    netlist: &'a NetlistDocumentState,
) -> impl Iterator<Item = MissingDeck> + 'a {
    netlist
        .unreadable_decks
        .iter()
        .filter_map(|id| missing_deck_of(model, netlist, *id))
}

/// The deck `id` when the page could not open it because its file is not
/// where the project says.
#[must_use]
pub fn missing_deck_of(
    model: &Model,
    netlist: &NetlistDocumentState,
    id: DeckId,
) -> Option<MissingDeck> {
    if netlist.decks.contains(id) || !netlist.unreadable_decks.contains(&id) {
        return None;
    }
    let deck = model
        .workspace
        .content
        .decks
        .iter()
        .find(|deck| deck.id == id)?;
    let path = deck.file_path(model.workspace.content.project.data_root())?;
    // In the browser a file deck is not missing: it is on the desktop.
    if cfg!(target_arch = "wasm32") || !netlist.missing_decks.contains(&id) {
        return None;
    }
    Some(MissingDeck {
        id,
        name: deck.name(),
        path,
    })
}

/// The identity the tabs of the deck `id` go by, open or missing.
#[must_use]
pub fn deck_tab_id(id: DeckId) -> NetlistDocumentId {
    NetlistDocumentId::try_from_uuid(id.as_uuid()).unwrap_or_default()
}

/// The missing deck, when it is the one in front: its tab is the page's,
/// and the page stands in its missing state.
#[must_use]
pub fn missing_deck_in_front(model: &Model, netlist: &NetlistDocumentState) -> Option<MissingDeck> {
    match netlist.front {
        NetlistTab::Deck(id) => missing_deck_of(model, netlist, id),
        _ => None,
    }
}

/// Bring the deck `id`, which could not be read, to the front when its file
/// is missing: the page stands on its tab in its missing state, and Run
/// names it, unavailable until the file is found. Whether it did.
pub fn show_missing_deck(model: &Model, netlist: &mut NetlistDocumentState, id: DeckId) -> bool {
    if missing_deck_of(model, netlist, id).is_none() {
        return false;
    }
    netlist.set_front(NetlistTab::Deck(id));
    netlist.active_document_initialized = true;
    true
}

/// The deck of the project the browser could not open because it is a
/// file on the desktop, when it is the one in front.
#[must_use]
pub fn desktop_deck_in_front(model: &Model, netlist: &NetlistDocumentState) -> Option<MissingDeck> {
    match netlist.front {
        NetlistTab::Deck(id) => desktop_deck_of(model, netlist, id, cfg!(target_arch = "wasm32")),
        _ => None,
    }
}

/// The first deck of the project the browser could not open because it is
/// a file on the desktop, where `browser` says whether there is no file
/// system.
#[must_use]
pub fn desktop_deck_in(
    model: &Model,
    netlist: &NetlistDocumentState,
    browser: bool,
) -> Option<MissingDeck> {
    netlist
        .unreadable_decks
        .iter()
        .find_map(|id| desktop_deck_of(model, netlist, *id, browser))
}

/// The deck `id` when the browser could not open it because it is a file on
/// the desktop, where `browser` says whether there is no file system.
#[must_use]
pub fn desktop_deck_of(
    model: &Model,
    netlist: &NetlistDocumentState,
    id: DeckId,
    browser: bool,
) -> Option<MissingDeck> {
    if !browser || netlist.decks.contains(id) || !netlist.unreadable_decks.contains(&id) {
        return None;
    }
    let deck = model
        .workspace
        .content
        .decks
        .iter()
        .find(|deck| deck.id == id)?;
    Some(MissingDeck {
        id,
        name: deck.name(),
        path: deck.file_path(model.workspace.content.project.data_root())?,
    })
}

/// Remove from project: the project no longer lists the deck `id`, and its
/// tabs close and what it last ran is forgotten; its file stays where it is.
/// A deck holding unsaved edits is not removed.
pub fn remove_deck(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    id: DeckId,
    messages: MessageCatalog,
) -> Result<String, String> {
    let name = model
        .workspace
        .content
        .decks
        .iter()
        .find(|deck| deck.id == id)
        .map(crate::state::ProjectDeck::name)
        .ok_or_else(|| messages.text(MessageId::NetlistDeckNotInProject))?;
    if let Some(unsaved) = netlist.decks.unsaved(id) {
        return Err(messages.format(
            MessageId::NetlistSaveBeforeRemoving,
            &[("file", &unsaved.name()), ("name", &name)],
        ));
    }
    close_deck_tab(model, netlist, open_documents, id);
    runs.manual_run.forget(id);
    let content = &mut *model.workspace.content;
    content.decks.retain(|deck| deck.id != id);
    content.decks_dirty = true;
    // With no deck left the project lists the generated netlist, which
    // comes to the front where nothing else is.
    if content.decks.is_empty() && netlist.shows_nothing() {
        netlist.generated_closed = false;
    }
    Ok(name)
}

/// Close the tab of the deck `id`, whichever state it stands in: an open
/// deck closes with its tabs, a deck being read is read no further, and a
/// missing deck's tab goes while the deck stays in the project. The tab
/// beside it comes to the front when it was in front.
pub fn close_deck_tab(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    id: DeckId,
) {
    if netlist.decks.contains(id) {
        let _ = close_deck(model, netlist, open_documents, id);
        return;
    }
    netlist.reading_decks.retain(|reading| reading.id != id);
    netlist
        .unreadable_decks
        .retain(|unreadable| *unreadable != id);
    front_after_close(model, netlist, id, None);
}

/// Close the open deck `id` and its tabs. An include file another open deck
/// reads moves to that deck with its tab rather than closing, and the Undo
/// steps of the files that close go. The tab beside it comes to the front
/// when the deck or one of its includes was in front. The deck closed, with
/// the files that closed with it.
fn close_deck(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    id: DeckId,
) -> Option<DeckFiles> {
    let at = netlist.decks.iter().position(|deck| deck.id == id)?;
    let tab = deck_tab_id(id);
    for (key, to) in netlist.decks.hand_over(id) {
        let from = WorkspaceDocumentId::NetlistDependency {
            root: tab,
            logical_identity: key.clone(),
        };
        if open_documents.remove(&from) {
            open_documents.insert(WorkspaceDocumentId::NetlistDependency {
                root: deck_tab_id(to),
                logical_identity: key.clone(),
            });
        }
        if let NetlistTab::Include { deck, path } = &mut netlist.front
            && *deck == Some(id)
            && *path == key
        {
            *deck = Some(to);
        }
    }
    let previous = netlist.decks.remove(id)?;
    open_documents.retain(|open| match open {
        WorkspaceDocumentId::NetlistOwned(id) => *id != tab,
        WorkspaceDocumentId::NetlistDependency { root, .. } => *root != tab,
        _ => true,
    });
    let closed = std::iter::once(None)
        .chain(previous.includes.iter().map(|file| Some(file.key())))
        .collect::<Vec<_>>();
    super::netlist_document::forget_edits_to(netlist, id, &closed);
    let beside = netlist
        .decks
        .iter()
        .nth(at)
        .or_else(|| netlist.decks.iter().nth(at.wrapping_sub(1)))
        .map(|deck| deck.id);
    front_after_close(model, netlist, id, beside);
    Some(previous)
}

/// Bring the tab beside the closed deck `closed` to the front when the deck
/// or one of its includes was in front: the open deck `beside` when there
/// is one, else another deck's tab, else the generated netlist, which Run
/// runs.
fn front_after_close(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    closed: DeckId,
    beside: Option<DeckId>,
) {
    let in_front = match &netlist.front {
        NetlistTab::Deck(id) | NetlistTab::Include { deck: Some(id), .. } => *id == closed,
        _ => false,
    };
    if !in_front {
        return;
    }
    let open = beside.or_else(|| netlist.decks.first().map(|deck| deck.id));
    if open.is_some_and(|id| show_deck(model, netlist, id)) {
        return;
    }
    if let Some(id) = netlist.reading_decks.first().map(|reading| reading.id) {
        show_deck_being_read(netlist, id);
        return;
    }
    if let Some(id) = netlist.unreadable_decks.first().copied()
        && show_missing_deck(model, netlist, id)
    {
        return;
    }
    netlist.set_front(NetlistTab::Generated);
    model
        .simulation
        .source
        .netlist_content
        .set(model.netlist_artifacts.generated_source.clone());
    netlist.next_revision(&model.simulation.source.netlist_content);
    model.invalidate_source_evidence();
}

/// Locate: the deck `id` is read from `path` from now on, and opens;
/// whether it did now. A deck read away from the frame is read from `path`
/// once it reads, and the frame that opens it says so; a file that does not
/// read leaves the deck where it was.
#[cfg(not(target_arch = "wasm32"))]
pub fn locate_deck(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    id: DeckId,
    path: &Path,
    messages: MessageCatalog,
) -> Result<bool, String> {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if !model
        .workspace
        .content
        .decks
        .iter()
        .any(|deck| deck.id == id)
    {
        return Err(messages.text(MessageId::NetlistDeckNotInProject));
    }
    if reads_away() {
        std::fs::File::open(&path)
            .map_err(|error| unreadable(messages, &path.display().to_string(), &error))?;
        let file = path.clone();
        start_reading(
            model,
            netlist,
            id,
            (true, Some(path)),
            messages,
            move || {
                read_file(&file, messages).map(|root| OpenDeck {
                    id,
                    root,
                    stored_files: None,
                    read_includes: Arc::from([]),
                    language_off: None,
                    indexed_anyway: false,
                })
            },
        )?;
        return Ok(false);
    }
    let root = read_file(&path, messages)?;
    relocate(model, id, &path);
    install_open_deck(
        model,
        netlist,
        open_documents,
        runs,
        OpenDeck {
            id,
            root,
            stored_files: None,
            read_includes: Arc::from([]),
            language_off: None,
            indexed_anyway: false,
        },
    );
    Ok(true)
}

/// The project's deck `id` is read from the file at `path` from now on.
fn relocate(model: &mut Model, id: DeckId, path: &Path) {
    let folder = model
        .workspace
        .content
        .project
        .data_root()
        .map(Path::to_path_buf);
    let content = &mut *model.workspace.content;
    if let Some(deck) = content.decks.iter_mut().find(|deck| deck.id == id) {
        deck.source = crate::state::ProjectDeck::for_file(path, folder.as_deref()).source;
        content.decks_dirty = true;
    }
}

/// Rename the project's deck `id` to `name`. A deck on disk renames its
/// file in its folder, and the project reads it from there; a deck the
/// project keeps as text takes the name. An open deck keeps its text and
/// its edits, still unsaved, under the new name. Refused, with a sentence,
/// for an empty name, one holding a folder, a name another file in that
/// folder has, or for a deck the project keeps as text one another deck or a
/// file it keeps has, a file still being saved, or a rename the disk
/// refused. The notice to show, or none when the name is the deck's own.
pub fn rename_deck(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    id: DeckId,
    name: &str,
    messages: MessageCatalog,
) -> Result<Option<String>, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(messages.text(MessageId::NetlistDeckRenameEmpty));
    }
    if name.contains(['/', '\\']) || matches!(name, "." | "..") {
        return Err(messages.text(MessageId::NetlistDeckRenameNotAName));
    }
    let folder = model
        .workspace
        .content
        .project
        .data_root()
        .map(Path::to_path_buf);
    let content = &mut *model.workspace.content;
    let Some(at) = content.decks.iter().position(|deck| deck.id == id) else {
        return Err(messages.text(MessageId::NetlistDeckNotInProject));
    };
    let old = content.decks[at].name();
    if old == name {
        return Ok(None);
    }
    let renamed = messages.format(
        MessageId::NetlistDeckRenamed,
        &[("old", &old), ("new", name)],
    );
    let Some(path) = content.decks[at].file_path(folder.as_deref()) else {
        let mut others = content.decks.iter().filter(|deck| deck.id != id);
        if others.any(|deck| same_name(&deck.name(), name)) {
            return Err(messages.format(MessageId::NetlistDeckRenameNameTaken, &[("name", name)]));
        }
        if content.decks[at]
            .stored_deck()
            .is_some_and(|deck| deck.files.iter().any(|file| same_name(&file.path, name)))
        {
            return Err(messages.format(MessageId::NetlistDeckRenameFileTaken, &[("name", name)]));
        }
        if let crate::state::DeckSource::Stored(stored) = &mut content.decks[at].source {
            stored.name = name.to_owned();
        }
        content.decks_dirty = true;
        if let Some(file) = netlist.decks.file_mut(id, None) {
            file.path = PathBuf::from(name);
        }
        return Ok(Some(renamed));
    };
    // A save under way writes the file by the name it had when it was asked
    // for, whichever deck's tab it was asked on.
    let key = super::open_decks::FileKey::disk(&path);
    if netlist.decks.all_files().any(|file| {
        file.pending_save.is_some() && super::open_decks::FileKey::disk(&file.path) == key
    }) {
        return Err(messages.format(MessageId::NetlistFileStillSaving, &[("name", &old)]));
    }
    let to = path.with_file_name(name);
    #[cfg(not(target_arch = "wasm32"))]
    let moved = crate::io::durable_file::rename_no_replace(&path, &to);
    #[cfg(target_arch = "wasm32")]
    let moved = std::fs::rename(&path, &to);
    moved.map_err(|error| {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            return messages.format(MessageId::NetlistDeckRenameTaken, &[("name", name)]);
        }
        messages.format(
            MessageId::NetlistDeckRenameFailed,
            &[("name", &old), ("why", &error.to_string())],
        )
    })?;
    relocate(model, id, &to);
    if let Some(file) = netlist.decks.file_mut(id, None) {
        // The file is the one it was, under its new name, a rename of its
        // case alone included.
        file.goes_by(to);
    }
    netlist.missing_decks.retain(|missing| *missing != id);
    Ok(Some(renamed))
}

/// Save the file in front of the Netlist workspace: the deck, or the
/// include on its tab.
#[cfg(not(target_arch = "wasm32"))]
pub fn save_shown_file(
    netlist: &mut NetlistDocumentState,
    messages: MessageCatalog,
) -> Result<(), String> {
    if !netlist.front.shows_deck() {
        return Err(messages.text(MessageId::NetlistSaveNotADeckFile));
    }
    let include = netlist.front.include().map(str::to_owned);
    let deck = netlist
        .front_deck()
        .filter(|deck| !deck.is_stored())
        .map(|deck| deck.id)
        .ok_or_else(|| messages.text(MessageId::NetlistSaveNotADeckFile))?;
    let file = netlist
        .decks
        .file_mut(deck, include.as_deref())
        .ok_or_else(|| not_open(messages, include.as_deref()))?;
    save_file(file, messages)
}

/// What a check of a file of a deck the project keeps as text reads beside
/// the file itself: the deck's name, which of its files is in front, the
/// deck as the editor holds it while an include is in front, and the files
/// kept with it. Each is shared with the open deck, so taking it on the
/// frame reads no text; [`StoredCheck::sources`] puts the files together
/// on the check's worker.
#[derive(Debug, Clone)]
pub struct StoredCheck {
    name: String,
    include: Option<String>,
    root: Option<(RevisedText, LineEnding)>,
    files: Vec<StoredDeckFile>,
}

impl StoredCheck {
    /// Where the engine reads the file in front, and every file of the deck
    /// where the engine reads it, the one in front with `shown`.
    #[must_use]
    pub fn sources(&self, shown: &str) -> (PathBuf, Vec<(PathBuf, String)>) {
        let include = self.include.as_deref();
        let root_text = match &self.root {
            None => shown.to_owned(),
            Some((text, line_ending)) => line_ending.write(text).into_owned(),
        };
        let files = self
            .files
            .iter()
            .map(|file| StoredDeckFile {
                text: if include == Some(file.path.as_str()) {
                    shown.into()
                } else {
                    file.text.clone()
                },
                ..file.clone()
            })
            .collect::<Vec<_>>();
        let (root, sources) =
            rspice_design::deck::stored_deck_sources(&self.name, &root_text, &files);
        let at = include.map_or(root, rspice_design::deck::stored_file_identity);
        (at, sources)
    }
}

/// For a deck the project keeps as text, in front of the page: what a check
/// of the file in front reads beside it. `None` for a deck that is a file.
#[must_use]
pub fn stored_check(netlist: &NetlistDocumentState) -> Option<StoredCheck> {
    let deck = netlist.front_deck()?;
    let files = deck.stored_files.as_ref()?;
    let include = netlist.front.include();
    Some(StoredCheck {
        name: deck.root.name(),
        include: include.map(str::to_owned),
        root: include.map(|_| (deck.root.text.clone(), deck.root.line_ending)),
        files: files.clone(),
    })
}

/// Whether the file in front of the Netlist workspace is a file on disk,
/// which Save writes: a deck that is a file, or an include of one. A deck
/// the project keeps as text is saved with the project.
#[must_use]
pub fn shown_file_is_on_disk(netlist: &NetlistDocumentState) -> bool {
    netlist.front_deck().is_some_and(|deck| !deck.is_stored())
        && crate::workbench::documents::netlist_document::active_deck_file_in(netlist).is_some()
}

/// Put an edit to the file `include` names, or to the deck itself, of a
/// deck the project keeps as text into the project at once, with the file's
/// own line separators: the project then has unsaved changes, and nothing
/// waits for a Save of the file. A deck that is a file waits for Save.
pub fn keep_stored_edit(
    model: &mut Model,
    decks: &mut super::open_decks::OpenDecks,
    deck: DeckId,
    include: Option<&str>,
) {
    let Some((
        OpenDeck {
            id,
            root,
            stored_files: Some(files),
            ..
        },
        opened,
    )) = decks.deck_and_include_mut(deck, include)
    else {
        return;
    };
    let file = match (include, opened) {
        (None, _) => root,
        (Some(_), Some(file)) => file,
        (Some(_), None) => return,
    };
    file.dirty = false;
    let text = file.kept_text();
    if let Some(key) = include
        && let Some(stored) = files.iter_mut().find(|stored| stored.path == key)
    {
        stored.text = text.clone();
    }
    let content = &mut *model.workspace.content;
    let Some(stored) = content
        .decks
        .iter_mut()
        .find(|deck| deck.id == *id)
        .and_then(crate::state::ProjectDeck::stored_deck_mut)
    else {
        return;
    };
    match include {
        None => stored.text = text,
        Some(key) => {
            if let Some(stored) = stored.files.iter_mut().find(|stored| stored.path == key) {
                stored.text = text;
            }
        }
    }
    content.decks_dirty = true;
}

/// Add a new deck the project keeps as text, named `deck<N>.cir` after the
/// first number no deck has, and bring it to the front: what New deck makes
/// where there is no file system, a title line and `.end`, or `text`. Its
/// name. The deck open before it goes: the reader was asked about any
/// unsaved work in it first.
pub fn new_stored_deck(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    text: Option<String>,
) -> String {
    let content = &mut *model.workspace.content;
    let names = content
        .decks
        .iter()
        .map(crate::state::ProjectDeck::name)
        .collect::<Vec<_>>();
    let name = crate::state::new_stored_deck_name(names.iter().map(String::as_str));
    let mut stored = StoredDeck::new(&name);
    if let Some(text) = text {
        stored.text = text.into();
    }
    let deck = crate::state::ProjectDeck::stored(stored.clone());
    let open = OpenDeck::from_stored(deck.id, &stored);
    content.decks.push(deck);
    content.decks_dirty = true;
    install_open_deck(model, netlist, open_documents, runs, open);
    name
}

/// Add `decks`, decks the project keeps as text, to the project, each under
/// a name no other deck of it has, and bring the first to the front. Their
/// names, or why none was added. The deck open before goes: the reader
/// was asked about any unsaved work in it first.
pub fn add_stored_decks(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    decks: Vec<StoredDeck>,
    messages: crate::workbench::MessageCatalog,
) -> Result<Vec<String>, String> {
    let content = &mut *model.workspace.content;
    let mut names = content
        .decks
        .iter()
        .map(crate::state::ProjectDeck::name)
        .collect::<Vec<_>>();
    let mut added = Vec::with_capacity(decks.len());
    let mut first = None;
    for mut deck in decks {
        let files = deck.files.iter().map(|file| &file.path);
        deck.name = unused_name(&deck.name, names.iter().chain(files));
        names.push(deck.name.clone());
        let entry = crate::state::ProjectDeck::stored(deck.clone());
        first.get_or_insert_with(|| OpenDeck::from_stored(entry.id, &deck));
        added.push(deck.name);
        content.decks.push(entry);
    }
    let Some(open) = first else {
        return Err(messages.text(MessageId::NetlistNoDeckToAdd));
    };
    content.decks_dirty = true;
    install_open_deck(model, netlist, open_documents, runs, open);
    Ok(added)
}

/// Whether two decks the project keeps, or such a deck and a file it keeps,
/// could not be called `a` and `b` together: an exported deck goes to a
/// folder, where names that differ only in case are one file on Windows and
/// macOS.
fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// `name`, or where a deck or a file of `taken` has it, `name` with the
/// first number after its stem that none has: `amp.cir`, `amp_2.cir`.
fn unused_name<'a>(name: &str, taken: impl Iterator<Item = &'a String> + Clone) -> String {
    let free = |candidate: &str| !taken.clone().any(|other| same_name(other, candidate));
    if free(name) {
        return name.to_owned();
    }
    let (stem, extension) = name
        .rsplit_once('.')
        .map_or((name, String::new()), |(stem, extension)| {
            (stem, format!(".{extension}"))
        });
    (2_u32..)
        .map(|number| format!("{stem}_{number}{extension}"))
        .find(|candidate| free(candidate))
        .unwrap_or_else(|| name.to_owned())
}

/// Open the deck at `path`, read on this frame: add it to the project
/// unless it is one of the project's decks already, and bring it to the
/// front. The deck open before it goes, so one with unsaved edits stops
/// this. The application reads the file away from the frame instead
/// ([`read_deck_file_away`]).
#[cfg(not(target_arch = "wasm32"))]
pub fn open_deck(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    path: &Path,
    messages: crate::workbench::MessageCatalog,
) -> Result<(), String> {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if shown_if_open(model, netlist, &path) {
        return Ok(());
    }
    let root = read_file(&path, messages)?;
    open_read_deck(model, netlist, open_documents, runs, root);
    Ok(())
}

/// Whether the deck file at `path` is an open deck, now brought to the
/// front. Another deck takes its place otherwise: the reader was asked
/// about any unsaved work in it first.
#[cfg(not(target_arch = "wasm32"))]
fn shown_if_open(model: &mut Model, netlist: &mut NetlistDocumentState, path: &Path) -> bool {
    match netlist.decks.iter().find(|open| open.root.path == path) {
        Some(open) => {
            let id = open.id;
            show_deck(model, netlist, id)
        }
        None => false,
    }
}

/// Open `root`, a deck file already read, as [`open_deck`] opens one.
#[cfg(not(target_arch = "wasm32"))]
fn open_read_deck(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    root: OpenFile,
) {
    if shown_if_open(model, netlist, &root.path) {
        return;
    }
    let folder = model
        .workspace
        .content
        .project
        .data_root()
        .map(Path::to_path_buf);
    let id = match model
        .workspace
        .content
        .decks
        .iter()
        .find(|deck| deck.is_file(&root.path, folder.as_deref()))
    {
        Some(deck) => deck.id,
        None => {
            let deck = crate::state::ProjectDeck::for_file(&root.path, folder.as_deref());
            let id = deck.id;
            let content = &mut *model.workspace.content;
            content.decks.push(deck);
            content.decks_dirty = true;
            id
        }
    };
    install_open_deck(
        model,
        netlist,
        open_documents,
        runs,
        OpenDeck {
            id,
            root,
            stored_files: None,
            read_includes: Arc::from([]),
            language_off: None,
            indexed_anyway: false,
        },
    );
}

/// The project's deck `deck`, opened: its text as the project keeps it, or
/// its file read from disk. A file is not read where there is no file
/// system, and the refusal says where to open it.
fn read_project_deck(
    deck: &crate::state::ProjectDeck,
    project_folder: Option<&Path>,
    messages: MessageCatalog,
) -> Result<OpenDeck, String> {
    if let Some(stored) = deck.stored_deck() {
        return Ok(OpenDeck::from_stored(deck.id, stored));
    }
    let path = deck.file_path(project_folder).unwrap_or_default();
    #[cfg(not(target_arch = "wasm32"))]
    {
        read_file(&path, messages).map(|root| OpenDeck {
            id: deck.id,
            root,
            stored_files: None,
            read_includes: Arc::from([]),
            language_off: None,
            indexed_anyway: false,
        })
    }
    #[cfg(target_arch = "wasm32")]
    Err(messages.format(
        MessageId::NetlistDeckOnDesktop,
        &[
            ("name", &deck.name()),
            ("path", &path.display().to_string()),
        ],
    ))
}

/// Bring the project's deck `id` to the front, reading it when it is not
/// the open one. The open deck's edits are never dropped for another; a
/// deck that cannot be read leaves the page saying why.
pub fn open_deck_by_id(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    id: DeckId,
    messages: crate::workbench::MessageCatalog,
) -> Result<(), String> {
    open_project_deck_by_id(model, netlist, open_documents, runs, id, true, messages)
}

/// Reopen the project's deck `id`, as a restored session does: as
/// [`open_deck_by_id`] opens it, except that the log says why a deck read
/// away from the frame did not read.
pub fn restore_deck(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    id: DeckId,
    messages: crate::workbench::MessageCatalog,
) -> Result<(), String> {
    open_project_deck_by_id(model, netlist, open_documents, runs, id, false, messages)
}

/// [`open_deck_by_id`], the page saying why a deck read away from the frame
/// did not read when `prompt`, else the log.
fn open_project_deck_by_id(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    id: DeckId,
    prompt: bool,
    messages: crate::workbench::MessageCatalog,
) -> Result<(), String> {
    if netlist.decks.contains(id) {
        show_deck(model, netlist, id);
        return Ok(());
    }
    // The deck being read comes to the front, still reading.
    if show_deck_being_read(netlist, id) {
        return Ok(());
    }
    let deck = model
        .workspace
        .content
        .decks
        .iter()
        .find(|deck| deck.id == id)
        .ok_or_else(|| messages.text(MessageId::NetlistDeckNotInProject))?;
    if reads_away() {
        let deck = deck.clone();
        let folder = model
            .workspace
            .content
            .project
            .data_root()
            .map(Path::to_path_buf);
        return start_reading(model, netlist, id, (prompt, None), messages, move || {
            read_project_deck(&deck, folder.as_deref(), messages)
        });
    }
    match read_project_deck(deck, model.workspace.content.project.data_root(), messages) {
        Ok(open) => {
            install_open_deck(model, netlist, open_documents, runs, open);
            Ok(())
        }
        Err(error) => {
            hold_unreadable(model, netlist, id);
            show_missing_deck(model, netlist, id);
            Err(error)
        }
    }
}

/// Bring the project's deck to the front: the deck Run runs, open, being
/// read or missing; else the first open deck; else the deck whose file
/// could not be read, in its missing state; else the project's first deck,
/// read now.
pub fn show_project_deck(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    messages: MessageCatalog,
) {
    let runs_now = match netlist.run_target() {
        super::netlist_tabs::RunTarget::Deck(id) => Some(id),
        super::netlist_tabs::RunTarget::Plan => None,
    };
    show_this_project_deck(model, netlist, open_documents, runs, runs_now, messages);
}

/// [`show_project_deck`], with the deck `wanted` first when the page holds
/// it, open, being read or missing: the deck a row of its setup belongs to.
pub fn show_this_project_deck(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    wanted: Option<DeckId>,
    messages: MessageCatalog,
) {
    if wanted.is_some_and(|id| {
        show_deck(model, netlist, id)
            || show_deck_being_read(netlist, id)
            || show_missing_deck(model, netlist, id)
    }) {
        return;
    }
    let open = netlist.decks.first().map(|deck| deck.id);
    let reading = netlist.reading_decks.first().map(|reading| reading.id);
    if open.is_some_and(|id| show_deck(model, netlist, id))
        || reading.is_some_and(|id| show_deck_being_read(netlist, id))
    {
        return;
    }
    if let Some(id) = netlist.unreadable_decks.first().copied() {
        show_missing_deck(model, netlist, id);
        return;
    }
    open_project_deck(model, netlist, open_documents, runs, messages);
}

/// The deck Run runs away from the Netlist workspace, while the project's
/// simulation is its deck (a project with decks whose top cell draws
/// nothing): the deck [`show_project_deck`] brings to the front, which Run
/// opens first when it is not open yet. `None` for a project whose top cell
/// is drawn, whose Run runs the plan.
#[must_use]
pub fn project_run_deck(
    model: &Model,
    netlist: &NetlistDocumentState,
) -> Option<crate::workbench::framework::feature::ProjectRunDeck> {
    use crate::workbench::framework::feature::ProjectRunDeck;

    if !model.runs_its_deck() {
        return None;
    }
    if let Some(deck) = netlist.run_deck().or_else(|| netlist.decks.iter().next()) {
        return Some(ProjectRunDeck {
            id: deck.id,
            missing: false,
        });
    }
    if let Some(id) = netlist.unreadable_decks.first().copied() {
        return Some(ProjectRunDeck { id, missing: true });
    }
    model
        .workspace
        .content
        .decks
        .first()
        .map(|deck| ProjectRunDeck {
            id: deck.id,
            missing: false,
        })
}

/// Open the project's first deck when the project has decks and none is
/// open, once per project: a deck that cannot be read is reported once.
pub fn open_project_deck(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    messages: MessageCatalog,
) {
    if !netlist.decks.is_empty() || !netlist.reading_decks.is_empty() {
        return;
    }
    let Some(deck) = model.workspace.content.decks.first() else {
        return;
    };
    if netlist.unreadable_decks.contains(&deck.id) {
        return;
    }
    let id = deck.id;
    if reads_away() {
        let deck = deck.clone();
        let folder = model
            .workspace
            .content
            .project
            .data_root()
            .map(Path::to_path_buf);
        if let Err(error) = start_reading(model, netlist, id, (false, None), messages, move || {
            read_project_deck(&deck, folder.as_deref(), messages)
        }) {
            hold_unreadable(model, netlist, id);
            model.record(
                crate::diagnostics::LogSeverity::Error,
                crate::diagnostics::LogSource::Netlist,
                error,
            );
        }
        return;
    }
    match read_project_deck(deck, model.workspace.content.project.data_root(), messages) {
        Ok(open) => install_open_deck(model, netlist, open_documents, runs, open),
        Err(error) => {
            hold_unreadable(model, netlist, id);
            show_missing_deck(model, netlist, id);
            model.record(
                crate::diagnostics::LogSeverity::Error,
                crate::diagnostics::LogSource::Netlist,
                error,
            );
        }
    }
}

/// What asks for a frame once a deck read away from the frame is done. The
/// application sets it as it starts, and decks are read away from the frame
/// from then on; a process that sets none, a test or a command-line run,
/// reads a deck on the frame that opens it.
static DECK_READ_WAKER: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Read the decks opened from now on away from the frame, `waker` asking
/// for the frame that takes each read: what the application does as it
/// starts. Where there are no threads, decks are read on the frame.
pub fn read_decks_away_from_frame(waker: impl Fn() + Send + Sync + 'static) {
    let _ = DECK_READ_WAKER.set(Box::new(waker));
}

pub(crate) fn wake_deck_frame() {
    if let Some(wake) = DECK_READ_WAKER.get() {
        wake();
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Whether the decks this thread opens are read away from the frame.
    static READS_AWAY_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// What holds the next deck this thread reads away from the frame.
    #[cfg(any(test, feature = "test-support"))]
    static READ_HOLD: std::cell::Cell<Option<mpsc::Receiver<()>>> = const { std::cell::Cell::new(None) };
}

/// Read the decks this thread opens from now on away from the frame, as the
/// application does, with no frame asked for: what a test of the frames
/// meanwhile does.
#[cfg(any(test, feature = "test-support"))]
pub fn read_decks_away_here() {
    READS_AWAY_HERE.set(true);
}

/// Hold the next deck this thread reads away from the frame until the
/// returned handle drops: what a test of the frames while a deck is read
/// does.
#[cfg(any(test, feature = "test-support"))]
pub fn hold_next_deck_read() -> mpsc::Sender<()> {
    let (send, receive) = mpsc::channel();
    READ_HOLD.set(Some(receive));
    send
}

/// Whether a deck opened now is read away from the frame, as the
/// application reads one.
#[must_use]
pub fn reads_decks_away() -> bool {
    reads_away()
}

/// Whether a deck opened now is read away from the frame.
fn reads_away() -> bool {
    if cfg!(target_arch = "wasm32") {
        return false;
    }
    #[cfg(any(test, feature = "test-support"))]
    if READS_AWAY_HERE.get() {
        return true;
    }
    DECK_READ_WAKER.get().is_some()
}

/// A project deck being read away from the frame, which a later frame takes
/// ([`land_deck_read`]).
#[derive(Debug, Clone)]
pub struct DeckRead {
    /// The deck read.
    pub id: DeckId,
    /// Whether the page says why, should the deck not read, as it does for a
    /// deck the reader opened; else the log does.
    prompt: bool,
    /// The file a located deck is read from once it reads.
    located: Option<PathBuf>,
    /// For a deck file opened from disk, what the open changed, undone
    /// should the file not read as text.
    from_disk: Option<FromDisk>,
    read: ReadAway<Result<OpenDeck, String>>,
}

/// What opening a deck file from disk changed before the file was read:
/// undone should it not read as text, so that nothing it brought stays.
#[derive(Debug, Clone)]
struct FromDisk {
    /// Whether the project listed the deck for this open.
    listed: bool,
    /// Whether the project's decks held unsaved changes before it did.
    decks_dirty: bool,
}

/// What a thread of its own reads, until a frame takes it.
#[derive(Debug)]
struct ReadAway<T>(Arc<Mutex<mpsc::Receiver<T>>>);

impl<T> Clone for ReadAway<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

/// Where a read away from the frame stands.
enum Landed<T> {
    Reading,
    Read(T),
    /// The read ended with nothing to take.
    Lost,
}

impl<T: Send + 'static> ReadAway<T> {
    /// Read with `read` on a thread of its own, which asks for the frame
    /// that takes it.
    fn start(read: impl FnOnce() -> T + Send + 'static) -> std::io::Result<Self> {
        let (sender, receiver) = mpsc::channel();
        #[cfg(any(test, feature = "test-support"))]
        let (memory, hold) = (
            super::deck_memory::assumed_machine_memory(),
            READ_HOLD.take(),
        );
        std::thread::Builder::new()
            .name("deck-read".to_owned())
            .spawn(move || {
                #[cfg(any(test, feature = "test-support"))]
                {
                    super::deck_memory::assume_machine_memory_here(memory);
                    if let Some(hold) = hold {
                        let _ = hold.recv_timeout(std::time::Duration::from_secs(20));
                    }
                }
                if sender.send(read()).is_ok()
                    && let Some(wake) = DECK_READ_WAKER.get()
                {
                    wake();
                }
            })?;
        Ok(Self(Arc::new(Mutex::new(receiver))))
    }

    /// Where the read stands, waiting for it to end when `wait`.
    fn landed(&self, wait: bool) -> Landed<T> {
        let Ok(receiver) = self.0.lock() else {
            return Landed::Lost;
        };
        let received = if wait {
            receiver
                .recv()
                .map_err(|_| mpsc::TryRecvError::Disconnected)
        } else {
            receiver.try_recv()
        };
        match received {
            Ok(read) => Landed::Read(read),
            Err(mpsc::TryRecvError::Empty) => Landed::Reading,
            Err(mpsc::TryRecvError::Disconnected) => Landed::Lost,
        }
    }
}

impl DeckRead {
    /// Read a deck with `read` on a thread of its own, which also makes its
    /// text ready for the editor, so the frame that shows it reads nothing
    /// in proportion to it.
    fn start(
        id: DeckId,
        (prompt, located): (bool, Option<PathBuf>),
        read: impl FnOnce() -> Result<OpenDeck, String> + Send + 'static,
    ) -> std::io::Result<Self> {
        let read =
            ReadAway::start(move || read().inspect(|deck| deck.root.text.ready_for_editor()))?;
        Ok(Self {
            id,
            prompt,
            located,
            from_disk: None,
            read,
        })
    }
}

/// Why the deck file at `path` cannot be opened, when it cannot: a file
/// opened from disk is refused at once, before anything is made for it.
#[cfg(not(target_arch = "wasm32"))]
#[must_use]
pub fn deck_file_refusal(path: &Path, messages: MessageCatalog) -> Option<String> {
    std::fs::File::open(path)
        .err()
        .map(|error| unreadable(messages, &path.display().to_string(), &error))
}

/// Open the deck file at `path` as the application opens one, beside the
/// decks open: it is read away from the frame, and its tab is in front at
/// once, saying it is reading, as a deck opened from the project's list is.
/// The project lists it while it is read. Should the file not read as text,
/// the frame its read lands in undoes the open: the project lists it no
/// longer, the tab beside it comes to the front, and why is kept for the
/// page to say ([`land_deck_read`]). The deck's identity; a file that does
/// not open is refused at once, before anything changes.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_deck_file_away(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    path: &Path,
    messages: MessageCatalog,
) -> Result<DeckId, String> {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if let Some(refusal) = deck_file_refusal(&path, messages) {
        return Err(refusal);
    }
    let folder = model
        .workspace
        .content
        .project
        .data_root()
        .map(Path::to_path_buf);
    let listed = model
        .workspace
        .content
        .decks
        .iter()
        .find(|deck| deck.is_file(&path, folder.as_deref()))
        .map(|deck| deck.id);
    // A deck open already comes to the front; the deck being read comes to
    // the front still reading.
    if let Some(id) = listed
        && (show_deck(model, netlist, id) || show_deck_being_read(netlist, id))
    {
        return Ok(id);
    }
    let (id, added) = match listed {
        Some(id) => (id, None),
        None => {
            let deck = crate::state::ProjectDeck::for_file(&path, folder.as_deref());
            (deck.id, Some(deck))
        }
    };
    let file = path.clone();
    let mut reading = DeckRead::start(id, (true, None), move || {
        read_file(&file, messages).map(|root| OpenDeck {
            id,
            root,
            stored_files: None,
            read_includes: Arc::from([]),
            language_off: None,
            indexed_anyway: false,
        })
    })
    .map_err(|error| unreadable(messages, &path.display().to_string(), &error))?;
    let content = &mut *model.workspace.content;
    let decks_dirty = content.decks_dirty;
    let listed = added.is_some();
    if let Some(deck) = added {
        content.decks.push(deck);
        content.decks_dirty = true;
    }
    reading.from_disk = Some(FromDisk {
        listed,
        decks_dirty,
    });
    hold_reading(netlist, reading);
    show_deck_being_read(netlist, id);
    Ok(id)
}

/// Undo what opening the deck file `id` from disk changed, its file not
/// read as text: the project lists it no longer, unless it did before, and
/// the tab beside its tab comes to the front when it was in front.
fn undo_disk_open(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    id: DeckId,
    from_disk: FromDisk,
) {
    if from_disk.listed {
        let content = &mut *model.workspace.content;
        content.decks.retain(|deck| deck.id != id);
        content.decks_dirty = from_disk.decks_dirty;
    }
    front_after_close(model, netlist, id, None);
}

/// Read the project's deck `id` away from the frame with `read`, beside
/// the decks open: the deck's tab comes to the front at once, saying it is
/// reading, and a frame after the read takes it. Why it was not read, when
/// no thread could read it. `said` is whether the page says why the deck
/// did not read, and the file a located deck is read from once it reads.
fn start_reading(
    model: &Model,
    netlist: &mut NetlistDocumentState,
    id: DeckId,
    said: (bool, Option<PathBuf>),
    messages: MessageCatalog,
    read: impl FnOnce() -> Result<OpenDeck, String> + Send + 'static,
) -> Result<(), String> {
    let reading = DeckRead::start(id, said, read)
        .map_err(|error| unreadable(messages, &deck_name(model, id), &error))?;
    hold_reading(netlist, reading);
    show_deck_being_read(netlist, id);
    Ok(())
}

/// Keep `reading` as the read of its deck, in the place of the deck's tab
/// when it had one: a read of the same deck started before is let go, and
/// the deck no longer stands missing.
fn hold_reading(netlist: &mut NetlistDocumentState, reading: DeckRead) {
    let id = reading.id;
    netlist
        .unreadable_decks
        .retain(|unreadable| *unreadable != id);
    match netlist.reading_decks.iter().position(|held| held.id == id) {
        Some(at) => netlist.reading_decks[at] = reading,
        None => netlist.reading_decks.push(reading),
    }
}

/// Keep the deck `id`, whose file could not be read, with a tab in its
/// missing state: it is not tried again on every frame.
fn hold_unreadable(model: &Model, netlist: &mut NetlistDocumentState, id: DeckId) {
    netlist.reading_decks.retain(|reading| reading.id != id);
    if !netlist.unreadable_decks.contains(&id) {
        netlist.unreadable_decks.push(id);
    }
    // Whether its file is there is asked once, as its read fails: the tab
    // and the list read the answer from here until the disk is looked at.
    let missing = cfg!(not(target_arch = "wasm32"))
        && model
            .workspace
            .content
            .decks
            .iter()
            .find(|deck| deck.id == id)
            .and_then(|deck| deck.file_path(model.workspace.content.project.data_root()))
            .is_some_and(|path| !path.exists());
    if missing && !netlist.missing_decks.contains(&id) {
        netlist.missing_decks.push(id);
    }
}

/// The name of the project's deck `id`.
fn deck_name(model: &Model, id: DeckId) -> String {
    model
        .workspace
        .content
        .decks
        .iter()
        .find(|deck| deck.id == id)
        .map(crate::state::ProjectDeck::name)
        .unwrap_or_default()
}

/// The decks being read away from the frame, by their ids and names: what
/// their tabs name.
pub fn decks_being_read<'a>(
    model: &'a Model,
    netlist: &'a NetlistDocumentState,
) -> impl Iterator<Item = (DeckId, String)> + 'a {
    netlist
        .reading_decks
        .iter()
        .map(|reading| (reading.id, deck_name(model, reading.id)))
}

/// The deck in front while it is being read away from the frame, by its id
/// and name.
#[must_use]
pub fn deck_being_read_in_front(
    model: &Model,
    netlist: &NetlistDocumentState,
) -> Option<(DeckId, String)> {
    match netlist.front {
        NetlistTab::Deck(id) if netlist.reading_decks.iter().any(|reading| reading.id == id) => {
            Some((id, deck_name(model, id)))
        }
        _ => None,
    }
}

/// Bring the deck `id`, being read, to the front on its tab, which says it
/// is reading; whether it is being read.
pub fn show_deck_being_read(netlist: &mut NetlistDocumentState, id: DeckId) -> bool {
    if !netlist.reading_decks.iter().any(|reading| reading.id == id) {
        return false;
    }
    netlist.set_front(NetlistTab::Deck(id));
    netlist.active_document_initialized = true;
    true
}

/// Whether the file in front, a deck or an include, is being read, so the
/// page says so where its text will be.
#[must_use]
pub fn reading_in_front(netlist: &NetlistDocumentState) -> bool {
    netlist
        .reading_decks
        .iter()
        .any(|reading| netlist.front == NetlistTab::Deck(reading.id))
        || netlist
            .reading_includes
            .iter()
            .any(|reading| reading.is(&netlist.front))
}

/// Take the deck read away from the frame once its read is done, waiting
/// for it when `wait`: it becomes the open deck, in front unless its tab
/// was closed meanwhile, and a located deck is read from its new file from
/// then on, which is returned for the page to say. A deck that did not read
/// is left unreadable, as one read on the frame is: why is returned, as an
/// error, for the page to say when the reader opened the deck, and the log
/// says it otherwise. A deck file opened from disk that did not read as
/// text leaves nothing behind ([`read_deck_file_away`]), and why is kept as
/// well, for the shell, which made a project around it
/// ([`NetlistDocumentState::refused_open`]).
pub fn land_deck_read(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    wait: bool,
    messages: MessageCatalog,
) -> Option<Result<String, String>> {
    let (at, read) = netlist
        .reading_decks
        .iter()
        .enumerate()
        .find_map(|(at, reading)| match reading.read.landed(wait) {
            Landed::Reading => None,
            Landed::Read(read) => Some((at, read)),
            Landed::Lost => Some((
                at,
                Err(unreadable(
                    messages,
                    &deck_name(model, reading.id),
                    &std::io::Error::from(std::io::ErrorKind::Interrupted),
                )),
            )),
        })?;
    let reading = netlist.reading_decks.remove(at);
    match read {
        Ok(deck) => {
            let located = reading.located.as_deref().map(|path| {
                let said = messages.format(
                    MessageId::NetlistDeckLocated,
                    &[
                        ("name", &deck_name(model, reading.id)),
                        ("path", &path.display().to_string()),
                    ],
                );
                relocate(model, reading.id, path);
                said
            });
            // The deck opens in its tab's place; it comes to the front only
            // when its tab was in front as it read.
            if netlist.front == NetlistTab::Deck(deck.id) {
                install_open_deck(model, netlist, open_documents, runs, deck);
            } else {
                hold_open_deck(netlist, deck);
            }
            located.map(Ok)
        }
        Err(error) => {
            let id = reading.id;
            if let Some(from_disk) = reading.from_disk {
                undo_disk_open(model, netlist, id, from_disk);
                netlist.refused_open = Some((id, error.clone()));
                return Some(Err(error));
            }
            let in_front = netlist.front == NetlistTab::Deck(id);
            hold_unreadable(model, netlist, id);
            if in_front && !show_missing_deck(model, netlist, id) {
                front_after_close(model, netlist, id, None);
            }
            if reading.prompt {
                Some(Err(error))
            } else {
                model.record(
                    crate::diagnostics::LogSeverity::Error,
                    crate::diagnostics::LogSource::Netlist,
                    error,
                );
                None
            }
        }
    }
}

/// Open `deck`, with the files opened beside it, beside the decks open, and
/// put it in front. A deck of its id open already gives way to it, with
/// the include tabs and Undo steps of the files it held.
pub fn install_open_deck(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    deck: impl Into<DeckFiles>,
) {
    let deck = deck.into();
    let id = deck.id;
    if netlist.decks.contains(id) {
        let tab = deck_tab_id(id);
        open_documents.retain(|open| {
            !matches!(open, WorkspaceDocumentId::NetlistDependency { root, .. } if *root == tab)
        });
        let held = std::iter::once(None)
            .chain(netlist.decks.includes_of(id).map(|file| Some(file.key())))
            .collect::<Vec<_>>();
        super::netlist_document::forget_edits_to(netlist, id, &held);
    }
    hold_open_deck(netlist, deck);
    show_deck(model, netlist, id);
    super::netlist_document::mark_changed_lines(model, netlist, runs);
}

/// Hold `deck` open beside the decks open, in the place of its tab: it is
/// read no more and stands missing no longer. Nothing comes to the front.
fn hold_open_deck(netlist: &mut NetlistDocumentState, deck: impl Into<DeckFiles>) {
    let deck = deck.into();
    let id = deck.id;
    netlist.reading_decks.retain(|reading| reading.id != id);
    netlist
        .unreadable_decks
        .retain(|unreadable| *unreadable != id);
    netlist.missing_decks.retain(|missing| *missing != id);
    netlist.decks.put(deck);
    super::deck_memory::weigh(&mut netlist.decks, id);
}

/// Bring the open deck `id` to the front of the editor; whether it is open.
pub fn show_deck(model: &mut Model, netlist: &mut NetlistDocumentState, id: DeckId) -> bool {
    let Some(deck) = netlist.decks.get(id) else {
        return false;
    };
    // Asking again for the deck already in front changes nothing but what
    // Run runs: a fresh revision would throw away the deck's settled check.
    if netlist.front == NetlistTab::Deck(deck.id)
        && model.simulation.source.netlist_content == deck.root.text
    {
        netlist.set_front(NetlistTab::Deck(id));
        return true;
    }
    model.simulation.source.netlist_content = deck.root.text.clone();
    netlist.set_front(NetlistTab::Deck(deck.id));
    netlist.active_document_initialized = true;
    netlist.close_completion();
    netlist.next_revision(&model.simulation.source.netlist_content);
    model.invalidate_source_evidence();
    true
}

/// Bring the include file at `path` of the open deck `deck` to the front on
/// its own tab, reading it first when it is not open yet: the application
/// reads one on disk away from the frame, its tab saying so meanwhile
/// ([`include_reads`]).
pub fn show_include(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    deck: DeckId,
    path: &Path,
    messages: crate::workbench::MessageCatalog,
) -> Result<(), String> {
    let id = deck;
    let deck = netlist
        .decks
        .get(id)
        .ok_or_else(|| messages.text(MessageId::NetlistNoDeckOpen))?;
    // A file of a deck kept as text is named by its path from the deck,
    // whether asked for so or by where the engine read it. A file open
    // already, whichever path named it, is the one its tab shows.
    let file_key = super::open_decks::FileKey::of(deck, path);
    let key = match netlist.decks.opened(&file_key) {
        Some(key) => key,
        None => {
            // A deck the project keeps as text reads its includes from
            // what the project keeps beside it.
            if let Some(files) = &deck.stored_files {
                let kept = rspice_design::deck::stored_file_path(path);
                let path = PathBuf::from(&kept);
                let stored = files.iter().find(|file| file.path == kept).ok_or_else(|| {
                    messages.format(
                        MessageId::NetlistIncludeNotKept,
                        &[("file", &file_name(&path))],
                    )
                })?;
                let (text, line_ending) = editor_text(&stored.text);
                let file = OpenFile {
                    path,
                    text,
                    encoding: stored.encoding,
                    line_ending,
                    disk: None,
                    pending_save: None,
                    dirty: false,
                    deleted: false,
                    disk_change: None,
                    digest: None,
                };
                netlist.decks.open_include(id, file_key, file)
            } else if reads_away() {
                return include_reads::show(model, netlist, open_documents, id, path, messages);
            } else {
                let held = include_reads::held(&netlist.decks);
                let found = include_reads::find(path, &held, messages)?;
                include_reads::hold(netlist, id, file_key, found)
                    .ok_or_else(|| not_open(messages, Some(&path.to_string_lossy())))?
            }
        }
    };
    // One tab per file: the one it shows with beside the deck that holds
    // it, read in the context of the deck it was opened from.
    let root = deck_tab_id(netlist.decks.holder(id, &key).unwrap_or(id));
    let text = netlist
        .decks
        .include(id, &key)
        .map(|file| file.text.clone())
        .unwrap_or_default();
    crate::workbench::documents::netlist_document::put_dependency_in_front(
        model,
        netlist,
        open_documents,
        Some(id),
        root,
        &key,
        text,
        messages,
    )
}

/// The include file at `path`, read: on the desktop from disk; in the
/// browser, which keeps every deck in the project, never.
fn read_include(path: &Path, messages: MessageCatalog) -> Result<OpenFile, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        read_file(path, messages)
    }
    #[cfg(target_arch = "wasm32")]
    {
        Err(messages.format(
            MessageId::NetlistIncludeNotOpen,
            &[("file", &file_name(path))],
        ))
    }
}

/// What tells apart the project's decks that share a name, for each such
/// deck kept in a file: the shortest end of its folder's path that no other
/// deck of that name ends in, as "sub" or "a/x". A deck whose name is its
/// own, or one the project stores, has none. Read from the project's list
/// of decks: no disk is looked at.
#[must_use]
pub fn deck_folder_hints(model: &Model) -> Vec<(DeckId, String)> {
    let content = &model.workspace.content;
    let folder = content.project.data_root();
    let decks = content
        .decks
        .iter()
        .filter_map(|deck| Some((deck.id, deck.name(), deck.file_path(folder)?)))
        .collect::<Vec<_>>();
    let mut hints = Vec::new();
    for (id, name, path) in &decks {
        let others = decks
            .iter()
            .filter(|(other, other_name, _)| other != id && other_name == name)
            .map(|(_, _, path)| folders_of(path))
            .collect::<Vec<_>>();
        if others.is_empty() {
            continue;
        }
        let own = folders_of(path);
        let depth = (1..=own.len())
            .find(|depth| {
                others
                    .iter()
                    .all(|other| other.get(..*depth) != own.get(..*depth))
            })
            .unwrap_or(own.len());
        let hint = own[..depth]
            .iter()
            .rev()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(std::path::MAIN_SEPARATOR_STR);
        hints.push((*id, hint));
    }
    hints
}

/// The names of the folders `path` sits in, the nearest first.
fn folders_of(path: &Path) -> Vec<String> {
    path.parent().map_or_else(Vec::new, |parent| {
        parent
            .components()
            .rev()
            .filter_map(|component| match component {
                std::path::Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect()
    })
}

/// The open decks that read the include file the deck `deck` names `key`,
/// each with its name: the decks its tab can read it in the context of, in
/// the order they opened.
#[must_use]
pub fn included_by(
    netlist: &NetlistDocumentState,
    deck: DeckId,
    key: &str,
) -> Vec<(DeckId, String)> {
    netlist
        .decks
        .reading_decks(deck, key)
        .map(|reader| (reader.id, reader.root.name()))
        .collect()
}

/// The file an include line of the file at `owner` names as `requested`:
/// beside that file, else in the project's include search chain, the first
/// one that exists, as the engine looks.
#[cfg(not(target_arch = "wasm32"))]
#[must_use]
pub fn resolve_include(model: &Model, owner: &Path, requested: &str) -> Option<PathBuf> {
    let requested = Path::new(requested.trim_matches(|c| c == '"' || c == '\''));
    if requested.is_absolute() {
        return requested.is_file().then(|| requested.to_path_buf());
    }
    owner
        .parent()
        .map(Path::to_path_buf)
        .into_iter()
        .chain(model.include_search_chain().directories())
        .map(|directory| directory.join(requested))
        .find(|candidate| candidate.is_file())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod typed_back_tests;
