//! An include file on disk opened on its own tab, read away from the frame.
//!
//! An include can be a foundry's library of hundreds of megabytes, or lie on
//! a network share that answers late or never. So its tab comes to the front
//! at once, saying it is reading, and a frame after the read puts its text
//! there, on the line asked for meanwhile. A tab closed meanwhile lets the
//! read go.

use super::{
    DeckId, HashSet, Landed, MessageCatalog, Model, NetlistDocumentState, NetlistTab, OpenFile,
    Path, PathBuf, ReadAway, RunsState, WorkspaceDocumentId, deck_tab_id, file_identity, file_name,
    read_include, unreadable,
};
use crate::workbench::documents::netlist_document::{
    close_active_dependency_in, put_dependency_in_front,
};
use crate::workbench::documents::open_decks::{FileKey, OpenDecks};

/// An include file being read away from the frame, which a later frame takes
/// ([`land_include_reads`]).
#[derive(Debug, Clone)]
pub struct IncludeRead {
    /// The open deck it was asked for from, which its tab shows with.
    pub deck: DeckId,
    path: PathBuf,
    /// Whether the page says why, should the file not read, as it does for
    /// one the reader opened; else the log does.
    told: bool,
    read: ReadAway<Result<Found, String>>,
}

/// What reading an include came to.
#[derive(Debug)]
pub(super) enum Found {
    /// The file of this identity on disk, open already by another path.
    Open(PathBuf),
    Read(Box<OpenFile>),
}

impl IncludeRead {
    /// The file's name, as its tab names it.
    #[must_use]
    pub fn name(&self) -> String {
        file_name(&self.path)
    }

    /// The file's tab.
    #[must_use]
    pub fn tab(&self) -> WorkspaceDocumentId {
        WorkspaceDocumentId::NetlistDependency {
            root: deck_tab_id(self.deck),
            logical_identity: self.key(),
        }
    }

    /// Whether its tab is the one `front` names.
    #[must_use]
    pub fn is(&self, front: &NetlistTab) -> bool {
        matches!(front, NetlistTab::Include { deck: Some(deck), path }
            if *deck == self.deck && *path == self.key())
    }

    /// Should the file not read, the log says so, not the page: the last
    /// launch's tabs are opened again without a press.
    pub fn quietly(&mut self) {
        self.told = false;
    }

    fn key(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
}

/// Read the include file at `path`, unless it is one of `held`, the files
/// open by their identities on disk.
pub(super) fn find(
    path: &Path,
    held: &[PathBuf],
    messages: MessageCatalog,
) -> Result<Found, String> {
    let identity = file_identity(path);
    if held.contains(&identity) {
        return Ok(Found::Open(identity));
    }
    read_include(path, messages).map(|file| Found::Read(Box::new(file)))
}

/// The include files open, by the identities their files had on disk as they
/// were last read or written: no path is looked up again.
pub(super) fn held(decks: &OpenDecks) -> Vec<PathBuf> {
    decks
        .shared()
        .filter_map(|held| held.file.disk.as_ref())
        .map(|stamp| stamp.identity.clone())
        .collect()
}

/// Hold `found`, asked for from the deck `deck` as `key`, among the open
/// include files, and its name there: the file open already, whichever path
/// named it. `None` when the one it was found open as was closed since.
pub(super) fn hold(
    netlist: &mut NetlistDocumentState,
    deck: DeckId,
    key: FileKey,
    found: Found,
) -> Option<String> {
    let open = |decks: &OpenDecks, identity: &Path| {
        decks
            .shared()
            .find(|held| {
                held.file
                    .disk
                    .as_ref()
                    .is_some_and(|stamp| stamp.identity == identity)
            })
            .map(|held| held.file.key())
    };
    match found {
        Found::Open(identity) => open(&netlist.decks, &identity),
        Found::Read(file) => file
            .disk
            .as_ref()
            .and_then(|stamp| open(&netlist.decks, &stamp.identity))
            .or_else(|| Some(netlist.decks.open_include(deck, key, *file))),
    }
}

fn start(
    netlist: &NetlistDocumentState,
    deck: DeckId,
    path: &Path,
    messages: MessageCatalog,
) -> Result<IncludeRead, String> {
    let held = held(&netlist.decks);
    let file = path.to_path_buf();
    let read = ReadAway::start(move || {
        find(&file, &held, messages).inspect(|found| {
            if let Found::Read(file) = found {
                file.text.ready_for_editor();
            }
        })
    })
    .map_err(|error| unreadable(messages, &path.display().to_string(), &error))?;
    Ok(IncludeRead {
        deck,
        path: path.to_path_buf(),
        told: true,
        read,
    })
}

/// Put the tab of the include file at `path`, read from now on or already
/// being read, in front, in the context of the open deck `deck`.
pub(super) fn show(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    deck: DeckId,
    path: &Path,
    messages: MessageCatalog,
) -> Result<(), String> {
    let key = FileKey::disk(path);
    let reading = netlist
        .reading_includes
        .iter()
        .position(|read| FileKey::disk(&read.path) == key && open_documents.contains(&read.tab()));
    let started = match reading {
        // One tab per file: it goes to the deck that asks for it now.
        Some(at) => {
            let read = &mut netlist.reading_includes[at];
            open_documents.remove(&read.tab());
            read.deck = deck;
            None
        }
        None => {
            let started = start(netlist, deck, path, messages)?;
            netlist
                .reading_includes
                .retain(|read| FileKey::disk(&read.path) != key);
            Some(started)
        }
    };
    let name = started
        .as_ref()
        .or_else(|| netlist.reading_includes.get(reading?))
        .map(IncludeRead::key)
        .unwrap_or_default();
    put_dependency_in_front(
        model,
        netlist,
        open_documents,
        Some(deck),
        deck_tab_id(deck),
        &name,
        crate::state::RevisedText::default(),
        messages,
    )?;
    netlist.reading_includes.extend(started);
    Ok(())
}

/// Take the include files read away from the frame whose reads are done:
/// each one's text goes in its tab, in front on the line asked for when the
/// tab is in front. A file that did not read takes its tab with it: why is
/// returned for the page to say when the reader opened it, and the log says
/// it otherwise. A read whose tab was closed is let go.
#[must_use]
pub fn land_include_reads(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    messages: MessageCatalog,
) -> Vec<String> {
    let mut refusals = Vec::new();
    for read in std::mem::take(&mut netlist.reading_includes) {
        let tab = read.tab();
        if !open_documents.contains(&tab) || !netlist.decks.contains(read.deck) {
            continue;
        }
        let found = match read.read.landed(false) {
            Landed::Reading => {
                netlist.reading_includes.push(read);
                continue;
            }
            Landed::Read(found) => found,
            Landed::Lost => Err(unreadable(
                messages,
                &read.path.display().to_string(),
                &std::io::Error::from(std::io::ErrorKind::Interrupted),
            )),
        };
        let in_front = read.is(&netlist.front);
        let landed = found.and_then(|found| {
            let key = FileKey::disk(&read.path);
            match hold(netlist, read.deck, key, found) {
                Some(name) => Ok(Some(name)),
                None => {
                    let mut again = start(netlist, read.deck, &read.path, messages)?;
                    again.told = read.told;
                    netlist.reading_includes.push(again);
                    Ok(None)
                }
            }
        });
        let refusal = match landed {
            Ok(None) => continue,
            Ok(Some(name)) => {
                open_documents.remove(&tab);
                take_place(
                    model,
                    netlist,
                    open_documents,
                    &read,
                    &name,
                    in_front,
                    messages,
                )
                .err()
            }
            Err(refusal) => {
                open_documents.remove(&tab);
                if in_front {
                    close_active_dependency_in(model, netlist, runs);
                }
                Some(refusal)
            }
        };
        match refusal {
            Some(refusal) if read.told => refusals.push(refusal),
            Some(refusal) => {
                model.record(
                    crate::diagnostics::LogSeverity::Warning,
                    crate::diagnostics::LogSource::Netlist,
                    refusal,
                );
            }
            None => {}
        }
    }
    refusals
}

/// Give the open include file `name` the tab `read` had, in front with the
/// caret on the line asked for when that was in front.
fn take_place(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    read: &IncludeRead,
    name: &str,
    in_front: bool,
    messages: MessageCatalog,
) -> Result<(), String> {
    let root = deck_tab_id(netlist.decks.holder(read.deck, name).unwrap_or(read.deck));
    if !in_front {
        open_documents.insert(WorkspaceDocumentId::NetlistDependency {
            root,
            logical_identity: name.to_owned(),
        });
        return Ok(());
    }
    let text = netlist
        .decks
        .include(read.deck, name)
        .map(|file| file.text.clone())
        .unwrap_or_default();
    let (line, column) = (netlist.requested_line, netlist.requested_column);
    let caret = netlist.cursor_line;
    put_dependency_in_front(
        model,
        netlist,
        open_documents,
        Some(read.deck),
        root,
        name,
        text,
        messages,
    )?;
    netlist.requested_line = line;
    netlist.requested_column = column;
    netlist.cursor_line = caret;
    Ok(())
}
