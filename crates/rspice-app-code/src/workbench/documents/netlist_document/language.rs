//! Project-scoped SPICE symbols and cross-file references.
//!
//! The index is the engine's index of the authenticated root/dependency
//! closure, built away from the editor's thread. It never reads an ambient
//! filesystem path, so native and browser builds answer completion and
//! navigation from the same exact source set.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use rspice_core::netlist::{
    DeckIndex, DeckIndexSource, DeckLocation, DeckNameAt, DeckSymbol, DeckSymbolKind,
    DeckTextChange, LineReading, NetlistSourceMap, NetlistValueKind, NetlistValueSpan, RootReading,
    SharedDeckText, SourceKind, UnreadSourceReason,
};

use super::index_worker::BackgroundIndex;
use super::{Model, NetlistDocumentState, NetlistRoot, canonical_root_document_in};
use crate::state::RevisedText;
use crate::workbench::documents::deck_files::{IncludeLine, same_file_path};
use crate::workbench::state::WorkspaceDocumentId;
use crate::workbench::{MessageCatalog, MessageId};

mod details;

pub(crate) use details::{KeptCard, kept_card};

#[derive(Debug, Clone, Default)]
pub struct NetlistSignatureHelpState {
    pub open: bool,
    pub(crate) revision: u64,
    pub(crate) cursor_char_index: usize,
    pub(crate) title: String,
    pub(crate) detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ProjectSymbolKind {
    Model,
    Subcircuit,
    Parameter,
    Function,
}

impl ProjectSymbolKind {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Subcircuit => "subckt",
            Self::Parameter => "param",
            Self::Function => "function",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectSourceLocation {
    pub(crate) root: NetlistRoot,
    pub(crate) dependency_identity: Option<String>,
    pub(crate) line: usize,
    pub(crate) column: usize,
}

/// A definition as the navigator lists it, read from the index when it is
/// asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectSymbol {
    pub(crate) name: String,
    pub(crate) kind: ProjectSymbolKind,
    pub(crate) detail: String,
    pub(crate) definition: ProjectSourceLocation,
}

/// An instance a subcircuit writes in its own body, as the outline lists it
/// beneath the `X` row that opens the subcircuit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectInstance {
    /// The instance's name as written.
    pub(crate) name: String,
    /// Its subcircuit or model, or the value it is written with.
    pub(crate) detail: String,
    /// Where it is written.
    pub(crate) location: ProjectSourceLocation,
    /// The subcircuit it is an instance of, by its definition's position
    /// among the deck's symbols: its row opens that.
    pub(crate) opens: Option<usize>,
}

/// A name a file defines at its top level, as the outline lists it beneath
/// the file's include row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectDefinition {
    pub(crate) name: String,
    pub(crate) kind: DeckSymbolKind,
    /// A model's type, a subcircuit's port count, a parameter's value or a
    /// function's formals.
    pub(crate) detail: String,
    pub(crate) location: ProjectSourceLocation,
}

/// One row of the outline's search: a name a file of the deck defines or
/// reads, or a line found by its number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectSearchHit {
    /// The name as written, or the line's number in words.
    pub(crate) label: String,
    /// What the name is there, or the card on the line, and on which line.
    pub(crate) meta: String,
    /// Where it is written.
    pub(crate) location: ProjectSourceLocation,
}

/// What the outline's search finds in one file of the deck.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectSearchFile {
    /// The file's name, as its tab shows it.
    pub(crate) name: String,
    /// The hits, in the order of the file's lines.
    pub(crate) hits: Vec<ProjectSearchHit>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectSymbolHover {
    pub(crate) title: String,
    pub(crate) detail: String,
}

/// The names the root and its SPICE includes define and read, as the
/// engine's index of them binds each read under SPICE scoping.
///
/// It holds the engine's index, which shares the texts, and tables of
/// positions into it; a name, a detail or a place is read from the index
/// when it is asked for. What it lists of the whole deck, the node names
/// each scope sees, is its [`ProjectTables`],
/// worked out apart and kept up to date behind the index as the deck is
/// edited.
#[derive(Debug, Clone, Default)]
pub(crate) struct NetlistProjectIndex {
    deck: DeckIndex,
    /// The files indexed, in the order the index numbers them: the root,
    /// then its SPICE includes.
    files: Vec<IndexedFile>,
    /// The files the include lines of each read, as [`files_read`] finds
    /// them.
    includes: Arc<[Vec<(String, usize)>]>,
    /// The definitions, by their position among the deck's, in the order
    /// the navigator lists them: by name ignoring case, then file and line.
    /// An edit that keeps them shares them.
    symbols: Arc<[u32]>,
    tables: Arc<TablesCell>,
}

/// The index of a large deck holds large tables: whoever lets go of it last,
/// it is freed away from that thread, a page at a time.
impl Drop for NetlistProjectIndex {
    fn drop(&mut self) {
        rspice_design::freed_away::free_away_with(self, |index, release| {
            std::mem::take(&mut index.deck).let_go(release);
        });
    }
}

/// One file of the index: where it opens, and the text it was indexed from.
#[derive(Debug, Clone)]
struct IndexedFile {
    root: NetlistRoot,
    dependency_identity: Option<String>,
    /// The check's name for the file, only when it differs from the tab's.
    checked_alias: Option<Arc<Path>>,
    display_name: String,
    kind: SourceKind,
    /// The text indexed, and its revision: a text at it is that text, told
    /// without reading it.
    text: RevisedText,
}

/// The tables a project index lists of the whole deck, read from the index
/// of one revision of it.
#[derive(Debug, Default)]
pub(crate) struct ProjectTables {
    deck: DeckIndex,
    /// The node names each scope sees, by the scope: the positions in the
    /// deck's nodes of the first written of each name, in the order of the
    /// names ignoring case, so the names a prefix starts are found by a
    /// search.
    nodes_by_name: Vec<Vec<u32>>,
    /// The devices written in each scope, by their positions in the deck's
    /// symbols, likewise.
    devices_by_name: Vec<Vec<u32>>,
}

/// One of the lists of names a scope sees that [`ProjectTables`] holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NameList {
    Nodes,
    Devices,
}

/// The tables share the index of their revision with the project index:
/// whichever lets go of it last, its pages are freed away from that thread,
/// a page at a time.
impl Drop for ProjectTables {
    fn drop(&mut self) {
        rspice_design::freed_away::free_away_with(self, |tables, release| {
            std::mem::take(&mut tables.deck).let_go(release);
        });
    }
}

/// The tables of the latest revision worked out, shared by the indexes of
/// one root from one edit to the next, and the index whose tables are being
/// worked out next.
#[derive(Debug, Default)]
struct TablesCell {
    state: Mutex<TablesState>,
}

#[derive(Debug, Default)]
struct TablesState {
    latest: Option<Arc<ProjectTables>>,
    /// The turn given out last ([`TablesCell::turn`]), and the turn of the
    /// newest index whose tables were asked for.
    given: u64,
    newest: u64,
    building: bool,
    /// The deck of the newest revision, when it came while another's
    /// tables were being worked out.
    pending: Option<DeckIndex>,
    /// What wakes the frame once the tables are worked out: the last wake a
    /// frame gave, kept for an edit an action follows, which has none.
    wake: Option<TablesWake>,
}

/// Wakes the frame that shows the tables.
#[derive(Clone)]
struct TablesWake(Arc<dyn Fn() + Send + Sync>);

impl TablesWake {
    fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self(Arc::new(wake))
    }
}

impl std::fmt::Debug for TablesWake {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("TablesWake").finish_non_exhaustive()
    }
}

impl TablesCell {
    /// A cell holding the tables of `deck`, worked out here.
    fn worked_out(deck: &DeckIndex) -> Self {
        Self {
            state: Mutex::new(TablesState {
                latest: Some(Arc::new(ProjectTables::of(deck.clone()))),
                ..TablesState::default()
            }),
        }
    }

    fn latest(&self) -> Option<Arc<ProjectTables>> {
        self.state.lock().ok()?.latest.clone()
    }

    /// The place of an index about to be built among those built from one
    /// another, taken before its build starts. A build whose text has moved
    /// on is let finish, so it can end after the build of the newer text.
    fn turn(&self) -> u64 {
        self.state.lock().map_or(0, |mut state| {
            state.given += 1;
            state.given
        })
    }

    /// Work out the tables of `deck`, whose index was built at `turn`, away
    /// from this thread, after those being worked out; `wake` once they are,
    /// or without one, the last wake given. The tables of a newer index
    /// asked for already stay.
    fn refresh(self: &Arc<Self>, deck: DeckIndex, turn: u64, wake: Option<TablesWake>) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if turn < state.newest {
            return;
        }
        state.newest = turn;
        if wake.is_some() {
            state.wake = wake;
        }
        if state.building {
            state.pending = Some(deck);
            return;
        }
        state.building = true;
        drop(state);
        let cell = Arc::clone(self);
        let mut next = Some(deck);
        let spawned = std::thread::Builder::new()
            .name("netlist-tables".to_owned())
            .spawn(move || {
                let mut wake = None;
                while let Some(deck) = next.take() {
                    let tables = Arc::new(ProjectTables::of(deck));
                    let Ok(mut state) = cell.state.lock() else {
                        return;
                    };
                    if let Some(old) = state.latest.replace(tables) {
                        drop(state);
                        drop(old);
                        state = match cell.state.lock() {
                            Ok(state) => state,
                            Err(_) => return,
                        };
                    }
                    next = state.pending.take();
                    if next.is_none() {
                        state.building = false;
                        wake = state.wake.clone();
                    }
                }
                if let Some(TablesWake(wake)) = wake {
                    wake();
                }
            });
        if spawned.is_err()
            && let Ok(mut state) = self.state.lock()
        {
            state.building = false;
        }
    }
}

impl ProjectTables {
    fn of(deck: DeckIndex) -> Self {
        Self {
            nodes_by_name: nodes_by_name(&deck),
            devices_by_name: devices_by_name(&deck),
            deck,
        }
    }

    /// The names of `list` a reader in `scope` sees, by their positions in
    /// the deck: of nodes, those written in the scope, the deck's global
    /// ones and ground; of devices, those written in the scope; each once as
    /// first written, in the order of the names ignoring case.
    fn names_in(&self, list: NameList, scope: usize) -> &[u32] {
        let by_scope = match list {
            NameList::Nodes => &self.nodes_by_name,
            NameList::Devices => &self.devices_by_name,
        };
        by_scope.get(scope).map_or(&[], Vec::as_slice)
    }

    fn name_of(&self, list: NameList, id: u32) -> Cow<'_, str> {
        match list {
            NameList::Nodes => self.deck.node(id as usize).map(|node| node.name()),
            NameList::Devices => self.deck.symbol(id as usize).map(|device| device.name()),
        }
        .unwrap_or(Cow::Borrowed(""))
    }

    /// The name at `position` of those of `list` a reader in `scope` sees,
    /// and for a device the subcircuit, model or value its line gives it.
    pub(crate) fn name_at(
        &self,
        list: NameList,
        scope: usize,
        position: usize,
    ) -> Option<(String, String)> {
        let id = *self.names_in(list, scope).get(position)? as usize;
        match list {
            NameList::Nodes => {
                let node = self.deck.node(id)?;
                Some((node.name().into_owned(), String::new()))
            }
            NameList::Devices => {
                let device = self.deck.symbol(id)?;
                Some((device.name().into_owned(), device.detail().into_owned()))
            }
        }
    }

    /// The positions, as [`Self::name_at`] reads them, of the names of
    /// `list` a reader in `scope` sees that start with `prefix`, ignoring
    /// case.
    pub(crate) fn names_starting(
        &self,
        list: NameList,
        scope: usize,
        prefix: &str,
    ) -> std::ops::Range<usize> {
        let names = self.names_in(list, scope);
        let start = names.partition_point(|&id| by_name(&self.name_of(list, id), prefix).is_lt());
        let starting = names[start..].partition_point(|&id| {
            self.name_of(list, id)
                .as_bytes()
                .get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
        });
        start..start + starting
    }

    /// The position, as [`Self::name_at`] reads it, of the name `name` of
    /// `list` a reader in `scope` sees, ignoring case.
    pub(crate) fn position_of(&self, list: NameList, scope: usize, name: &str) -> Option<usize> {
        self.names_in(list, scope)
            .binary_search_by(|&id| by_name(&self.name_of(list, id), name))
            .ok()
    }
}

impl ProjectSymbolKind {
    /// The project's kind of a name the index records; an instance is none.
    const fn of(kind: DeckSymbolKind) -> Option<Self> {
        match kind {
            DeckSymbolKind::Parameter => Some(Self::Parameter),
            DeckSymbolKind::Function => Some(Self::Function),
            DeckSymbolKind::Subcircuit => Some(Self::Subcircuit),
            DeckSymbolKind::Model => Some(Self::Model),
            DeckSymbolKind::Instance => None,
        }
    }
}

/// One file the project index reads: the root first, then the SPICE files
/// it includes, each with the identity its tab opens by.
#[derive(Debug, Clone)]
struct IndexText {
    dependency_identity: Option<String>,
    checked_alias: Option<Arc<Path>>,
    display_name: String,
    path: std::path::PathBuf,
    /// The file's text, shared with the editor rather than copied.
    text: crate::state::RevisedText,
    /// What the lines of [`Self::read_at`] call this file when they are in
    /// it.
    owner: std::path::PathBuf,
    /// The lines of the deck that read this file.
    read_at: Arc<[IncludeLine]>,
}

/// The files the index of `root` reads: the generated netlist and the files
/// it includes, or the open deck, the includes open beside it and the files
/// its include lines read that no tab holds, as the last check of it read
/// them.
fn index_texts_in(
    model: &Model,
    netlist: &NetlistDocumentState,
    root: NetlistRoot,
) -> Option<Vec<IndexText>> {
    match root {
        NetlistRoot::Generated => Some(document_texts(canonical_root_document_in(
            model, netlist, root,
        )?)),
        NetlistRoot::Deck => {
            let deck = netlist.front_deck()?;
            let open = &netlist.decks;
            let file = |file: &crate::workbench::documents::deck_files::OpenFile,
                        identity: Option<String>| IndexText {
                checked_alias: file
                    .disk
                    .as_ref()
                    .filter(|stamp| {
                        identity.is_some() && !same_file_path(&file.path, &stamp.identity)
                    })
                    .map(|stamp| Arc::from(stamp.identity.as_path())),
                dependency_identity: identity,
                display_name: file.name(),
                path: file.path.clone(),
                text: file.text.clone(),
                owner: file
                    .disk
                    .as_ref()
                    .map_or_else(|| file.path.clone(), |stamp| stamp.identity.clone()),
                read_at: deck
                    .read_includes
                    .iter()
                    .find(|read| file.matches_read(read))
                    .map_or_else(|| Arc::from([]), |read| Arc::clone(&read.read_at)),
            };
            Some(
                std::iter::once(file(&deck.root, None))
                    .chain(
                        open.read_by(deck.id)
                            .map(|include| file(include, Some(include.key()))),
                    )
                    .chain(open.unopened_includes(deck.id).map(|read| IndexText {
                        dependency_identity: Some(read.key()),
                        checked_alias: None,
                        display_name: read.name(),
                        path: read.path.clone(),
                        text: read.text.clone(),
                        owner: read.path.clone(),
                        read_at: Arc::clone(&read.read_at),
                    }))
                    .collect(),
            )
        }
        NetlistRoot::Comparison | NetlistRoot::RunInput => None,
    }
}

/// The generated netlist `document` and the SPICE files it includes, each
/// once with every line that reads it.
fn document_texts(document: &crate::state::NetlistDocument) -> Vec<IndexText> {
    let mut texts = vec![IndexText {
        dependency_identity: None,
        checked_alias: None,
        // No file holds it: the page names it, through `file_name`.
        display_name: String::new(),
        path: std::path::PathBuf::new(),
        text: document.source().into(),
        owner: std::path::PathBuf::new(),
        read_at: Arc::from([]),
    }];
    let mut read_at = std::collections::HashMap::<&str, Vec<IncludeLine>>::new();
    for dependency in document.dependencies() {
        if document.is_veriloga_dependency(dependency) {
            continue;
        }
        let Some(source) = dependency.source() else {
            continue;
        };
        let locator = dependency.locator();
        let identity = locator.logical_identity();
        let lines = read_at.entry(identity).or_default();
        if lines.is_empty() {
            texts.push(IndexText {
                dependency_identity: Some(identity.to_owned()),
                checked_alias: None,
                display_name: locator.display_name().to_owned(),
                path: std::path::PathBuf::from(locator.native_origin().unwrap_or(identity)),
                text: source.into(),
                owner: std::path::PathBuf::from(identity),
                read_at: Arc::from([]),
            });
        }
        lines.push(IncludeLine {
            file: dependency.parent().map_or_else(Default::default, |parent| {
                std::path::PathBuf::from(parent.logical_identity())
            }),
            line: 0,
            written: dependency
                .requested_locator()
                .trim_matches(['"', '\''])
                .to_owned(),
        });
    }
    for text in &mut texts {
        if let Some(lines) = text
            .dependency_identity
            .as_deref()
            .and_then(|identity| read_at.remove(identity))
        {
            text.read_at = lines.into();
        }
    }
    texts
}

/// The files each of `texts` reads, by the path as its line writes it and
/// the position among them of the file that path found: what the engine's
/// index places each definition by. A line of a file `texts` does not hold
/// by its own path is the root's.
fn files_read(texts: &[IndexText]) -> Vec<Vec<(String, usize)>> {
    let mut read = vec![Vec::new(); texts.len()];
    let mut positions = std::collections::HashMap::<&Path, usize>::new();
    for (position, text) in texts.iter().enumerate() {
        for line in &*text.read_at {
            let owner = *positions.entry(&line.file).or_insert_with(|| {
                texts
                    .iter()
                    .position(|text| same_file_path(&text.owner, &line.file))
                    .unwrap_or(0)
            });
            read[owner].push((line.written.clone(), position));
        }
    }
    read
}

/// Whether an edit from `old` to `new` can change how the engine reads the
/// text as a whole, SPICE or Spectre: whether the text it removes or puts in,
/// or the bytes beside them, could open or close a block comment or write a
/// `simulator lang=` switch.
fn may_change_language(change: DeckTextChange, old: &RevisedText, new: &RevisedText) -> bool {
    let lines = |text: &RevisedText, start: usize, end: usize| {
        text.slice(text.line_start_at(start)..text.line_end_at(end))
            .to_ascii_lowercase()
    };
    [
        lines(old, change.start, change.old_end),
        lines(new, change.start, change.new_end),
    ]
    .iter()
    .any(|written| written.contains("/*") || written.contains("*/") || written.contains("lang"))
}

impl NetlistProjectIndex {
    /// The index of `texts`, the root `root` first, then the SPICE files it
    /// includes.
    fn build(root: NetlistRoot, texts: &[IndexText]) -> Self {
        let files = texts
            .iter()
            .enumerate()
            .map(|(position, text)| IndexedFile {
                root,
                dependency_identity: text.dependency_identity.clone(),
                checked_alias: text.checked_alias.clone(),
                display_name: text.display_name.clone(),
                kind: SourceKind::of(&text.path, &text.text, position == 0),
                text: text.text.clone(),
            })
            .collect::<Vec<_>>();
        let includes = files_read(texts);
        let sources = files
            .iter()
            .zip(&includes)
            .map(|(file, includes)| {
                DeckIndexSource::new(
                    file.dependency_identity.as_deref().unwrap_or(""),
                    Arc::new(file.text.clone()) as SharedDeckText,
                    file.kind,
                )
                .including(includes.clone())
            })
            .collect::<Vec<_>>();
        let deck = DeckIndex::build(&sources);
        let tables = Arc::new(TablesCell::worked_out(&deck));
        Self::of(deck, files, includes, tables)
    }

    fn of(
        deck: DeckIndex,
        files: Vec<IndexedFile>,
        includes: Vec<Vec<(String, usize)>>,
        tables: Arc<TablesCell>,
    ) -> Self {
        let mut symbols = (0..deck.definition_count() as u32).collect::<Vec<_>>();
        let definitions = deck.definitions().collect::<Vec<_>>();
        symbols.sort_by(|left, right| {
            let (left, right) = (&definitions[*left as usize], &definitions[*right as usize]);
            by_name(&left.name(), &right.name())
                .then_with(|| {
                    file_name_of(&files, left.file()).cmp(file_name_of(&files, right.file()))
                })
                .then_with(|| left.line().cmp(&right.line()))
        });
        drop(definitions);
        Self {
            deck,
            files,
            includes: includes.into(),
            symbols: symbols.into(),
            tables,
        }
    }

    /// The index of `texts` built from this one, the index of the same
    /// files before an edit: when one file was edited and the edit leaves
    /// what the deck defines as it was, the part of the engine's index it
    /// touched is read again and the rest shared, the definitions keep their
    /// order, and the tables follow away from this thread, unless those of
    /// an index with a later `turn` do; else it is built anew.
    fn edited(
        &self,
        root: NetlistRoot,
        texts: &[IndexText],
        turn: u64,
        wake: Option<TablesWake>,
    ) -> Self {
        let same_files = self.files.len() == texts.len()
            && self.files.iter().zip(texts).all(|(file, text)| {
                file.root == root
                    && file.dependency_identity == text.dependency_identity
                    && file.checked_alias == text.checked_alias
            })
            && *self.includes == *files_read(texts);
        if !same_files {
            return Self::build(root, texts);
        }
        let mut edited = None;
        for (position, (file, text)) in self.files.iter().zip(texts).enumerate() {
            if file.text.same_text(&text.text) {
                continue;
            }
            let change = text
                .text
                .edit_since(file.text.revision())
                .or_else(|| DeckTextChange::between(&file.text, &text.text));
            let Some(change) = change else {
                continue;
            };
            if edited.is_some() || may_change_language(change, &file.text, &text.text) {
                return Self::build(root, texts);
            }
            edited = Some((position, change));
        }
        let mut files = self.files.clone();
        for (file, text) in files.iter_mut().zip(texts) {
            file.text = text.text.clone();
        }
        let deck = match edited {
            None => self.deck.clone(),
            Some((position, change)) => {
                let text = Arc::new(files[position].text.clone()) as SharedDeckText;
                match self.deck.edited(position, change, text) {
                    Some(deck) => deck,
                    None => return Self::build(root, texts),
                }
            }
        };
        self.tables.refresh(deck.clone(), turn, wake);
        Self {
            deck,
            files,
            includes: Arc::clone(&self.includes),
            // The definitions are the same, in the same order: an edit that
            // changes them is built anew.
            symbols: Arc::clone(&self.symbols),
            tables: Arc::clone(&self.tables),
        }
    }

    /// The tables of the latest revision worked out: this index's, or until
    /// they are, an earlier one's.
    pub(crate) fn tables(&self) -> Arc<ProjectTables> {
        self.tables.latest().unwrap_or_default()
    }

    /// The definition at `position` of the order the navigator lists them
    /// in.
    pub(crate) fn symbol(&self, position: usize) -> Option<ProjectSymbol> {
        let symbol = self
            .deck
            .nth_definition(*self.symbols.get(position)? as usize)?;
        let kind = ProjectSymbolKind::of(symbol.kind())?;
        let detail = symbol.detail();
        let detail = match kind {
            ProjectSymbolKind::Parameter if detail.is_empty() => ".param".to_owned(),
            ProjectSymbolKind::Parameter => format!("= {detail}"),
            _ => detail.into_owned(),
        };
        Some(ProjectSymbol {
            name: symbol.name().into_owned(),
            kind,
            detail,
            definition: location_in(&self.files, &symbol.location()),
        })
    }

    /// The definitions named `name`, ignoring case, found by a search of
    /// the order the navigator lists them in.
    pub(crate) fn definitions_named(&self, name: &str) -> Vec<ProjectSymbol> {
        let name_of = |at: &u32| {
            self.deck
                .nth_definition(*at as usize)
                .map(|symbol| symbol.name())
                .unwrap_or_default()
        };
        let start = self
            .symbols
            .partition_point(|at| by_name(&name_of(at), name).is_lt());
        let end =
            start + self.symbols[start..].partition_point(|at| by_name(&name_of(at), name).is_eq());
        (start..end)
            .filter_map(|position| self.symbol(position))
            .collect()
    }

    /// The reads of `name`, ignoring case: each bound to a definition, or a
    /// name that can only be a subcircuit or a model. Elsewhere a name
    /// nothing defines may be a node or a keyword, and is no read.
    #[cfg(test)]
    pub(crate) fn references_named(&self, name: &str) -> Vec<DeckLocation> {
        self.deck
            .references()
            .filter(|read| {
                read.name().eq_ignore_ascii_case(name)
                    && (read.target().is_some()
                        || matches!(
                            read.kind(),
                            DeckSymbolKind::Subcircuit | DeckSymbolKind::Model
                        ))
            })
            .map(|read| read.location())
            .collect()
    }

    /// The engine's index of the deck and its SPICE includes.
    pub(crate) const fn deck(&self) -> &DeckIndex {
        &self.deck
    }

    /// The index of `text`, read as a generated netlist with no includes.
    #[cfg(test)]
    pub(crate) fn of_generated_text(text: &str) -> Self {
        Self::of_generated_texts(text, &[])
    }

    /// The index of `text`, read as a generated netlist that includes
    /// `includes`, each by its name and text.
    #[cfg(test)]
    pub(crate) fn of_generated_texts(text: &str, includes: &[(&str, &str)]) -> Self {
        let file = |identity: Option<&str>, name: &str, text: &str| IndexText {
            dependency_identity: identity.map(str::to_owned),
            checked_alias: None,
            display_name: name.to_owned(),
            path: std::path::PathBuf::from(name),
            text: text.into(),
            owner: std::path::PathBuf::from(name),
            // The root reads every one.
            read_at: Arc::from([IncludeLine {
                file: std::path::PathBuf::new(),
                line: 0,
                written: name.to_owned(),
            }]),
        };
        let texts = std::iter::once(file(None, "", text))
            .chain(
                includes
                    .iter()
                    .map(|(name, text)| file(Some(name), name, text)),
            )
            .collect::<Vec<_>>();
        Self::build(NetlistRoot::Generated, &texts)
    }

    /// The names the source `dependency_identity` names defines outside
    /// every subcircuit, in the order written: its subcircuits, models,
    /// parameters and functions. Read once its include row is opened.
    pub(crate) fn definitions_in(&self, dependency_identity: &str) -> Vec<ProjectDefinition> {
        // An include row names its file by the path the check read, an open
        // include goes by its tab's.
        let Some(file) = self.files.iter().position(|file| {
            file.dependency_identity.as_deref().is_some_and(|identity| {
                same_file_path(
                    file.checked_alias
                        .as_deref()
                        .unwrap_or_else(|| Path::new(identity)),
                    Path::new(dependency_identity),
                )
            })
        }) else {
            return Vec::new();
        };
        self.deck
            .definitions()
            .filter(|symbol| symbol.file() == file && symbol.scope() == self.deck.file_scope(file))
            .map(|symbol| ProjectDefinition {
                name: symbol.name().into_owned(),
                kind: symbol.kind(),
                detail: symbol.detail().into_owned(),
                location: location_in(&self.files, &symbol.location()),
            })
            .collect()
    }

    /// The subcircuit the instance `name`, written on `line` of the source
    /// `dependency_identity` names, is an instance of, as the engine binds
    /// it: its definition's position among the deck's symbols.
    pub(crate) fn subcircuit_of(
        &self,
        dependency_identity: Option<&str>,
        line: usize,
        name: &str,
    ) -> Option<usize> {
        let file = self
            .files
            .iter()
            .position(|file| file.dependency_identity.as_deref() == dependency_identity)?;
        self.deck
            .symbols_on_line(file, line)
            .find(|(_, symbol)| {
                symbol.kind() == DeckSymbolKind::Instance
                    && symbol.name().eq_ignore_ascii_case(name)
            })
            .and_then(|(_, symbol)| symbol.target())
            .filter(|target| self.is_subcircuit(*target))
    }

    fn is_subcircuit(&self, symbol: usize) -> bool {
        self.deck
            .symbol(symbol)
            .is_some_and(|symbol| symbol.kind() == DeckSymbolKind::Subcircuit)
    }

    /// The instances the subcircuit `definition` writes in its own body, in
    /// the order written: one level, read from where its body starts to
    /// where it ends, and nothing of the subcircuits it writes instances of.
    pub(crate) fn instances_of(&self, definition: usize) -> Vec<ProjectInstance> {
        let Some(scope) = self
            .deck
            .symbol(definition)
            .and_then(|symbol| symbol.opens())
        else {
            return Vec::new();
        };
        let mut found = Vec::new();
        // A body's names follow its `.subckt` card's, and a subcircuit it
        // defines inside it is still within it.
        for id in definition + 1..self.deck.symbol_count() {
            let Some(symbol) = self.deck.symbol(id) else {
                break;
            };
            if !self
                .deck
                .scope_chain(symbol.scope())
                .any(|level| level == scope)
            {
                break;
            }
            if symbol.scope() == scope && symbol.kind() == DeckSymbolKind::Instance {
                found.push(ProjectInstance {
                    name: symbol.name().into_owned(),
                    detail: symbol.detail().into_owned(),
                    location: location_in(&self.files, &symbol.location()),
                    opens: symbol.target().filter(|target| self.is_subcircuit(*target)),
                });
            }
        }
        found
    }

    /// What the outline's search finds in every file the index reads, the
    /// root's first, each file's in the order of its lines: the names it
    /// defines, its devices' among them, or reads that hold `query`,
    /// ignoring case, and with a `line` number, that line, where the file is
    /// long enough to have it. A subcircuit's `.ends` is its definition's
    /// end, not a use of it.
    pub(crate) fn search(
        &self,
        query: &str,
        line: Option<usize>,
        messages: MessageCatalog,
    ) -> Vec<ProjectSearchFile> {
        let mut found = vec![Vec::<ProjectSearchHit>::new(); self.files.len()];
        let mut hit = |file: usize, label: String, meta: String, location: &DeckLocation| {
            if let Some(hits) = found.get_mut(file) {
                hits.push(ProjectSearchHit {
                    label,
                    meta,
                    location: location_in(&self.files, location),
                });
            }
        };
        let numbered = |id: MessageId, words: &str, line: usize| {
            messages.format(id, &[("words", words), ("line", &line.to_string())])
        };
        if !query.is_empty() {
            for symbol in self.deck.symbols() {
                let name = symbol.name();
                if holds_folded(&name, query) {
                    let kind = messages.text(super::references::kind_words(symbol.kind()).0);
                    hit(
                        symbol.file(),
                        name.into_owned(),
                        numbered(MessageId::NetlistSearchDefined, &kind, symbol.line()),
                        &symbol.location(),
                    );
                }
            }
            for read in self.deck.references() {
                let name = read.name();
                if read.kind() != DeckSymbolKind::Instance && holds_folded(&name, query) {
                    let card = self
                        .deck
                        .card(read.card())
                        .map(|card| card.head())
                        .unwrap_or_default();
                    if card.eq_ignore_ascii_case(".ends") {
                        continue;
                    }
                    hit(
                        read.file(),
                        name.into_owned(),
                        numbered(MessageId::NetlistSearchUsed, &card, read.line()),
                        &read.location(),
                    );
                }
            }
        }
        if let Some(line) = line.filter(|line| *line > 0) {
            for file in 0..self.files.len() {
                if line > self.deck.line_count(file) {
                    continue;
                }
                let card = self
                    .deck
                    .card_on_line(file, line)
                    .and_then(|card| self.deck.card(card))
                    .map(|card| card.head().into_owned())
                    .unwrap_or_default();
                hit(
                    file,
                    messages.format(MessageId::NetlistSearchLine, &[("line", &line.to_string())]),
                    card,
                    &DeckLocation {
                        file,
                        span: 0..0,
                        line,
                        column: 1,
                    },
                );
            }
        }
        found
            .into_iter()
            .enumerate()
            .filter(|(_, hits)| !hits.is_empty())
            .map(|(file, mut hits)| {
                hits.sort_by_key(|hit| (hit.location.line, hit.location.column));
                let name = self.file_name(file, messages).into_owned();
                ProjectSearchFile { name, hits }
            })
            .collect()
    }

    /// The include file `file` of the index is, by its identity in the deck;
    /// `None` for the deck itself.
    pub(crate) fn file_dependency(&self, file: usize) -> Option<&str> {
        self.files.get(file)?.dependency_identity.as_deref()
    }

    /// The name the reader knows file `file` of the index by, as the page
    /// names it: the Generated netlist by that name, every other file by
    /// its own.
    pub(crate) fn file_name(
        &self,
        file: usize,
        messages: MessageCatalog,
    ) -> std::borrow::Cow<'_, str> {
        match self.files.get(file) {
            Some(indexed) if file == 0 && indexed.root == NetlistRoot::Generated => {
                std::borrow::Cow::Owned(messages.text(MessageId::CodeGeneratedNetlist))
            }
            _ => std::borrow::Cow::Borrowed(file_name_of(&self.files, file)),
        }
    }

    /// The root the index was built for.
    pub(crate) fn root(&self) -> Option<NetlistRoot> {
        self.files.first().map(|file| file.root)
    }

    /// Whether `texts`, one to a file of the index in its order, are still
    /// the texts it was built from.
    pub(crate) fn indexed(&self, texts: &[&str]) -> bool {
        texts.len() == self.files.len()
            && self
                .files
                .iter()
                .zip(texts)
                .all(|(file, text)| file.text == **text)
    }

    /// The file the index numbers the source `dependency_identity` names
    /// (the root for `None`), while `text` is still the text it indexed: at
    /// once when it is at the revision indexed, else by comparing the two.
    pub(crate) fn file_holding(
        &self,
        dependency_identity: Option<&str>,
        text: &RevisedText,
    ) -> Option<usize> {
        let file = self
            .files
            .iter()
            .position(|file| file.dependency_identity.as_deref() == dependency_identity)?;
        self.files[file].text.same_text(text).then_some(file)
    }

    /// What the name at character `char_index` of `text`, the source
    /// `dependency_identity` names, is bound to: `None` when the index has no
    /// name there or was built from other text, `Some(None)` when it has the
    /// name and nothing in scope defines it.
    pub(crate) fn definition_at(
        &self,
        dependency_identity: Option<&str>,
        text: &RevisedText,
        char_index: usize,
    ) -> Option<Option<ProjectSourceLocation>> {
        let file = self.file_holding(dependency_identity, text)?;
        let byte = text.byte_of_char(char_index).unwrap_or(text.len());
        let target = match self.deck.name_at(file, byte)? {
            DeckNameAt::Definition(symbol) => Some(symbol),
            DeckNameAt::Reference(reference) => self.deck.reference(reference)?.target(),
        };
        Some(
            target
                .and_then(|symbol| self.deck.symbol(symbol))
                .filter(|symbol| symbol.kind() != DeckSymbolKind::Instance)
                .map(|symbol| location_in(&self.files, &symbol.location())),
        )
    }

    /// What a hover on the name at character `char_index` of `text`, the
    /// source `dependency_identity` names, says: the definition the engine
    /// binds the name to, the file and line it is written on and how many
    /// references the index binds to it; or that nothing in scope defines
    /// it. `None` where the
    /// index has no such name, or was built from other text.
    pub(crate) fn hover_at(
        &self,
        dependency_identity: Option<&str>,
        text: &RevisedText,
        char_index: usize,
        messages: MessageCatalog,
    ) -> Option<ProjectSymbolHover> {
        let file = self.file_holding(dependency_identity, text)?;
        let byte = text.byte_of_char(char_index).unwrap_or(text.len());
        let symbol = match self.deck.name_at(file, byte)? {
            DeckNameAt::Definition(symbol) => symbol,
            DeckNameAt::Reference(reference) => {
                let read = self.deck.reference(reference)?;
                let Some(symbol) = read.target() else {
                    let name = read.name();
                    return Some(ProjectSymbolHover {
                        title: name.clone().into_owned(),
                        detail: messages
                            .format(MessageId::NetlistNothingInScopeDefines, &[("name", &name)]),
                    });
                };
                symbol
            }
        };
        let definition = self.deck.symbol(symbol)?;
        let detail = definition.detail();
        let (kind, what) = match definition.kind() {
            DeckSymbolKind::Instance => return None,
            DeckSymbolKind::Parameter if detail.is_empty() => {
                (MessageId::NetlistSymbolParameter, String::new())
            }
            DeckSymbolKind::Parameter => (MessageId::NetlistSymbolParameter, format!("= {detail}")),
            DeckSymbolKind::Subcircuit => (
                MessageId::NetlistSymbolSubcircuit,
                definition
                    .opens()
                    .and_then(|scope| self.deck.scope(scope))
                    .map(|scope| {
                        messages.format(
                            MessageId::NetlistSymbolPorts,
                            &[("ports", &scope.ports().join(" "))],
                        )
                    })
                    .unwrap_or_default(),
            ),
            DeckSymbolKind::Model => (MessageId::NetlistSymbolModel, detail.into_owned()),
            DeckSymbolKind::Function => (MessageId::NetlistSymbolFunction, detail.into_owned()),
        };
        let read = match self.deck.references_to(symbol).count() {
            0 => messages.text(MessageId::NetlistNoReferences),
            reads => messages.counted(
                reads,
                MessageId::CountOneReference,
                MessageId::CountReferences,
            ),
        };
        let place = format!(
            "{} · {read}",
            messages.format(
                MessageId::NetlistSymbolPlace,
                &[
                    ("file", &self.file_name(definition.file(), messages)),
                    ("line", &definition.line().to_string()),
                ],
            )
        );
        Some(ProjectSymbolHover {
            title: messages.format(kind, &[("name", &definition.name())]),
            detail: if what.is_empty() {
                place
            } else {
                format!("{what} · {place}")
            },
        })
    }

    /// The signature of the call at character `char_index` of `text`, the
    /// source `dependency_identity` names, as the engine's scoping binds it:
    /// the definition a name there is bound to, or, anywhere else on an
    /// instance's card, the subcircuit or model the instance is of. So a
    /// subcircuit defined in an include, or one a subcircuit's own definition
    /// shadows, shows its own ports and parameters. `None` where the index
    /// has no name or call there, or was built from other text;
    /// `Some(Err(name))` when nothing in scope defines the name.
    pub(crate) fn signature_at(
        &self,
        dependency_identity: Option<&str>,
        text: &RevisedText,
        char_index: usize,
        messages: MessageCatalog,
    ) -> Option<Result<ProjectSymbolHover, String>> {
        let file = self.file_holding(dependency_identity, text)?;
        let byte = text.byte_of_char(char_index).unwrap_or(text.len());
        let bound = match self.deck.name_at(file, byte) {
            Some(DeckNameAt::Definition(symbol))
                if self
                    .deck
                    .symbol(symbol)
                    .is_some_and(|symbol| symbol.kind() != DeckSymbolKind::Instance) =>
            {
                Ok(symbol)
            }
            Some(DeckNameAt::Reference(reference)) => {
                let read = self.deck.reference(reference)?;
                read.target().ok_or_else(|| read.name().into_owned())
            }
            _ => {
                let line = self.deck.line_of(file, byte)?;
                self.call_on_line(file, line)?
            }
        };
        let symbol = match bound {
            Ok(symbol) => self.deck.symbol(symbol)?,
            Err(name) => return Some(Err(name)),
        };
        let symbol_name = symbol.name();
        let name = [("name", &*symbol_name)];
        let detail = symbol.detail();
        let mut parts = Vec::new();
        let title = match symbol.kind() {
            DeckSymbolKind::Instance => return None,
            DeckSymbolKind::Parameter => {
                if !detail.is_empty() {
                    parts.push(format!("= {detail}"));
                }
                messages.format(MessageId::NetlistSymbolParameter, &name)
            }
            DeckSymbolKind::Subcircuit => {
                let ports = self.ports_of(&symbol);
                if !ports.is_empty() {
                    parts.push(messages.format(
                        MessageId::NetlistSymbolPorts,
                        &[("ports", &ports.join(" "))],
                    ));
                }
                // Its formals: the parameters its own card defines.
                let formals = symbol
                    .card_view()
                    .symbols()
                    .filter(|formal| {
                        formal.kind() == DeckSymbolKind::Parameter
                            && Some(formal.scope()) == symbol.opens()
                    })
                    .map(|formal| {
                        let value = formal.detail();
                        if value.is_empty() {
                            formal.name().into_owned()
                        } else {
                            format!("{}={value}", formal.name())
                        }
                    })
                    .collect::<Vec<_>>();
                if !formals.is_empty() {
                    parts.push(messages.format(
                        MessageId::NetlistSignatureParameters,
                        &[("parameters", &formals.join(" "))],
                    ));
                }
                messages.format(MessageId::NetlistSymbolSubcircuit, &name)
            }
            DeckSymbolKind::Model => {
                if !detail.is_empty() {
                    parts.push(detail.clone().into_owned());
                }
                messages.format(MessageId::NetlistSymbolModel, &name)
            }
            DeckSymbolKind::Function => {
                if !detail.is_empty() {
                    parts.push(detail.clone().into_owned());
                }
                messages.format(MessageId::NetlistSymbolFunction, &name)
            }
        };
        parts.push(messages.format(
            MessageId::NetlistSymbolPlace,
            &[
                ("file", &self.file_name(symbol.file(), messages)),
                ("line", &symbol.line().to_string()),
            ],
        ));
        Some(Ok(ProjectSymbolHover {
            title,
            detail: parts.join(" · "),
        }))
    }

    /// The subcircuit or model the instance written on one-based `line` of
    /// `file` is of: the definition the engine binds, or `Err` with the name
    /// when nothing in scope defines it. `None` when no instance that names
    /// one is written there.
    fn call_on_line(&self, file: usize, line: usize) -> Option<Result<usize, String>> {
        let card = self.deck.card(self.deck.card_on_line(file, line)?)?;
        if let Some(target) = card
            .symbols()
            .find(|symbol| symbol.kind() == DeckSymbolKind::Instance)
            .and_then(|instance| instance.target())
        {
            return Some(Ok(target));
        }
        let read = card.references().find(|read| {
            matches!(
                read.kind(),
                DeckSymbolKind::Subcircuit | DeckSymbolKind::Model
            )
        })?;
        Some(read.target().ok_or_else(|| read.name().into_owned()))
    }

    /// The parameters a reader on one-based `line` of the source
    /// `dependency_identity` names sees, each the definition the engine binds
    /// there: a subcircuit's own and its formals inside it, the deck's
    /// outside.
    pub(crate) fn parameters_visible_at(
        &self,
        dependency_identity: Option<&str>,
        line: usize,
    ) -> Vec<DeckSymbol<'_>> {
        let scope = self.scope_at(dependency_identity, line);
        self.deck
            .parameters_visible_in(scope, "")
            .into_iter()
            .filter_map(|symbol| self.deck.symbol(symbol))
            .collect()
    }

    /// What `expression`, on one-based `line` of the source
    /// `dependency_identity` names, comes to when a name it reads, itself or
    /// through the definitions it reads, is bound in another file of the
    /// deck; `None` when none is, and the source alone has the answer.
    ///
    /// `context` binds what the source alone does. The definitions bound
    /// elsewhere, and those that read them, take their place in it.
    fn value_across_files(
        &self,
        dependency_identity: Option<&str>,
        line: usize,
        expression: &str,
        context: rspice_core::netlist::ParamContext,
    ) -> Option<ValueAcrossFiles> {
        let file = self
            .files
            .iter()
            .position(|file| file.dependency_identity.as_deref() == dependency_identity)?;
        let scope = self.deck.scope_on_line(file, line);
        let mut across = AcrossFiles {
            index: self,
            file,
            scope,
            visible: self
                .parameters_visible_at(dependency_identity, line)
                .into_iter()
                .map(|symbol| (symbol.name().to_ascii_uppercase(), symbol))
                .collect(),
            context,
            moved: std::collections::HashMap::new(),
            elsewhere: None,
            settled: true,
        };
        let moved = across.settle_names(expression);
        let elsewhere = across.elsewhere.filter(|_| moved)?;
        let value = across
            .settled
            .then(|| rspice_core::netlist::expr::eval_expression(expression, &across.context).ok())
            .flatten();
        Some(ValueAcrossFiles { value, elsewhere })
    }

    /// Whether line `line` of file `file` stands in an `.if` block, whose
    /// branches only a run chooses between.
    fn in_conditional(&self, file: usize, line: usize) -> bool {
        self.deck
            .cards_of(file)
            .take_while(|card| *card.lines().start() < line)
            .filter(|card| card.kind() == rspice_core::netlist::DeckCardKind::Conditional)
            .fold(0_usize, |open, card| {
                match card.head().to_ascii_lowercase().as_str() {
                    ".if" => open + 1,
                    ".endif" => open.saturating_sub(1),
                    _ => open,
                }
            })
            > 0
    }

    /// The scope a reader on one-based `line` of the source
    /// `dependency_identity` names is in: the deck's top level, or the
    /// subcircuit whose body the line is in.
    pub(crate) fn scope_at(&self, dependency_identity: Option<&str>, line: usize) -> usize {
        self.files
            .iter()
            .position(|file| file.dependency_identity.as_deref() == dependency_identity)
            .map_or(0, |file| self.deck.scope_on_line(file, line))
    }

    /// Whether one-based `line` of the source `dependency_identity` names is
    /// read as Spectre.
    pub(crate) fn reads_spectre(&self, dependency_identity: Option<&str>, line: usize) -> bool {
        self.files
            .iter()
            .position(|file| file.dependency_identity.as_deref() == dependency_identity)
            .is_some_and(|file| self.deck.reads_spectre(file, line))
    }

    /// The ports of the subcircuit `symbol`, in order.
    pub(crate) fn ports_of<'a>(&'a self, symbol: &DeckSymbol<'_>) -> Vec<Cow<'a, str>> {
        symbol
            .opens()
            .and_then(|scope| self.deck.scope(scope))
            .map_or_else(Vec::new, |scope| scope.ports())
    }

    /// The subcircuit, model or function `symbol` as completion lists it.
    pub(crate) fn completion_entry(
        &self,
        symbol: &DeckSymbol<'_>,
        messages: MessageCatalog,
    ) -> Option<super::completion::SymbolEntry> {
        let kind = ProjectSymbolKind::of(symbol.kind())?;
        let definition = symbol.location();
        Some(super::completion::SymbolEntry {
            name: symbol.name().into_owned(),
            kind: kind.label(),
            detail: symbol.detail().into_owned(),
            doc: messages.format(
                MessageId::NetlistDefinedIn,
                &[
                    ("kind", kind.label()),
                    ("file", &self.file_name(definition.file, messages)),
                    ("line", &definition.line.to_string()),
                ],
            ),
        })
    }
}

fn file_name_of(files: &[IndexedFile], file: usize) -> &str {
    files
        .get(file)
        .map_or("", |file| file.display_name.as_str())
}

/// Whether `text` holds `needle`, ignoring case: ASCII text is compared in
/// place, as a search reads every name of the deck.
fn holds_folded(text: &str, needle: &str) -> bool {
    if !text.is_ascii() || !needle.is_ascii() {
        return text.to_lowercase().contains(&needle.to_lowercase());
    }
    text.len() >= needle.len()
        && text
            .as_bytes()
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

/// `left` against `right`, ignoring ASCII case.
fn by_name(left: &str, right: &str) -> std::cmp::Ordering {
    left.bytes()
        .map(|byte| byte.to_ascii_lowercase())
        .cmp(right.bytes().map(|byte| byte.to_ascii_lowercase()))
}

/// The node names each scope of `deck` sees, as [`ProjectTables::name_at`]
/// reads them: those written in the scope, the global ones and ground.
fn nodes_by_name(deck: &DeckIndex) -> Vec<Vec<u32>> {
    names_by_scope(
        deck,
        deck.nodes().map(|node| {
            let name = node.name();
            let everywhere =
                name == "0" || node.card_kind() == rspice_core::netlist::DeckCardKind::Global;
            (
                node.id() as u32,
                name,
                (!everywhere).then_some(node.scope()),
            )
        }),
    )
}

/// The devices written in each scope of `deck`, as
/// [`ProjectTables::name_at`] reads them.
fn devices_by_name(deck: &DeckIndex) -> Vec<Vec<u32>> {
    names_by_scope(
        deck,
        deck.symbols()
            .filter(|symbol| symbol.kind() == DeckSymbolKind::Instance)
            .map(|device| (device.id() as u32, device.name(), Some(device.scope()))),
    )
}

/// The positions in `deck` of `names`, by the scope each is seen in, every
/// one for `None`: sorted by name ignoring case, the first written of each
/// name standing for it.
fn names_by_scope<'a>(
    deck: &DeckIndex,
    names: impl Iterator<Item = (u32, Cow<'a, str>, Option<usize>)>,
) -> Vec<Vec<u32>> {
    let mut by_scope = vec![Vec::<u32>::new(); deck.scope_count().max(1)];
    let mut everywhere = Vec::new();
    // Every name, as `by_name` orders it, in one buffer while the names are
    // sorted, read out of the deck's text once rather than at every
    // comparison: where each ends, and which it is in the deck.
    let mut written = Vec::<u8>::new();
    let mut ends = Vec::<usize>::new();
    let mut ids = Vec::<u32>::new();
    for (id, name, scope) in names {
        let position = ids.len() as u32;
        written.extend(name.bytes().map(|byte| byte.to_ascii_lowercase()));
        ends.push(written.len());
        ids.push(id);
        match scope {
            None => everywhere.push(position),
            Some(scope) => {
                if let Some(names) = by_scope.get_mut(scope) {
                    names.push(position);
                }
            }
        }
    }
    let name_of = |position: u32| {
        let at = position as usize;
        let start = at.checked_sub(1).map_or(0, |before| ends[before]);
        &written[start..ends[at]]
    };
    for names in &mut by_scope {
        // Sorted by each name ignoring case, and then by where it is
        // written, so the first written of a name is the one kept.
        names.extend_from_slice(&everywhere);
        names.sort_unstable_by(|one, two| name_of(*one).cmp(name_of(*two)).then(one.cmp(two)));
        names.dedup_by(|later, kept| name_of(*later) == name_of(*kept));
        names.shrink_to_fit();
        for name in names {
            *name = ids[*name as usize];
        }
    }
    by_scope
}

/// Where `location` is, as the editor opens it.
fn location_in(files: &[IndexedFile], location: &DeckLocation) -> ProjectSourceLocation {
    let file = files.get(location.file);
    ProjectSourceLocation {
        root: file.map_or(NetlistRoot::Generated, |file| file.root),
        dependency_identity: file.and_then(|file| file.dependency_identity.clone()),
        line: location.line,
        column: location.column,
    }
}

/// What the project index of a root was built from: the generated
/// document's identity and revision, or the open deck's identity, the
/// editor's revision of its text, how many of its includes are open and
/// the files its include lines read as a check last read them.
type ProjectIndexKey = (crate::state::NetlistDocumentId, u64, usize, usize);

/// The project index of the root the editor shows, kept in the netlist
/// editor's state against what it was built from and built away from the
/// editor's thread.
pub(crate) type ProjectIndexSlot = BackgroundIndex<ProjectIndexKey, NetlistProjectIndex>;

/// The root the editor's language tools read, and the key of its text.
fn shown_root_in(
    model: &Model,
    netlist: &NetlistDocumentState,
) -> Option<(NetlistRoot, ProjectIndexKey)> {
    let root = netlist.front.root_kind();
    let key = match root {
        NetlistRoot::Deck => {
            if netlist.language_off().is_some() {
                return None;
            }
            let deck = netlist.front_deck()?;
            (
                deck.tab_id(),
                netlist.revision,
                netlist.decks.read_by(deck.id).count(),
                Arc::as_ptr(&deck.read_includes).cast::<()>() as usize,
            )
        }
        _ => {
            let document = canonical_root_document_in(model, netlist, root)?;
            (document.id(), document.revision().get(), 0, 0)
        }
    };
    Some((root, key))
}

/// The project index of the root the editor shows, for a frame, built away
/// from it: from the last one built, reading again only what an edit
/// touched, when it is of the same root. While the writer types, the last
/// index built stands in until the one of the root as it stands is built; a
/// root changed any other way has none until its own is built. It reads the
/// model.
pub(crate) fn project_index_in(
    ctx: &egui::Context,
    model: &Model,
    netlist: &mut NetlistDocumentState,
) -> Option<Arc<NetlistProjectIndex>> {
    let typed = netlist.is_being_typed();
    if !typed && netlist.waits_for_indexes() {
        return project_index_now(model, netlist);
    }
    let (root, key) = shown_root_in(model, netlist)?;
    if netlist.project_index.wants(|built| *built == key)
        && let Some(texts) = index_texts_in(model, netlist, root)
    {
        let last = netlist
            .project_index
            .built()
            .filter(|(built, _)| built.0 == key.0)
            .map(|(_, index)| (index.tables.turn(), index));
        let wake = ctx.clone();
        let wake_tables = ctx.clone();
        netlist.project_index.start(
            key,
            move || match last {
                Some((turn, last)) => last.edited(
                    root,
                    &texts,
                    turn,
                    Some(TablesWake::new(move || wake_tables.request_repaint())),
                ),
                None => NetlistProjectIndex::build(root, &texts),
            },
            move || wake.request_repaint(),
        );
    }
    let (built, index) = netlist.project_index.built()?;
    (*built == key || typed).then_some(index)
}

/// The project index of the root the editor shows as it stands, waiting for
/// its build to finish: what an action answers from. An action pressed
/// before the frame started that build reads the text from the index of the
/// same root built last, again only where the edit since touched it, so a
/// key and the action after it cost what the key touched.
pub(crate) fn project_index_now(
    model: &Model,
    netlist: &mut NetlistDocumentState,
) -> Option<Arc<NetlistProjectIndex>> {
    let (root, key) = shown_root_in(model, netlist)?;
    if let Some(index) = netlist.project_index.wait_for(|built| *built == key) {
        return Some(index);
    }
    let texts = index_texts_in(model, netlist, root)?;
    let last = netlist
        .project_index
        .built()
        .filter(|(built, _)| built.0 == key.0)
        .map(|(_, index)| (index.tables.turn(), index));
    let index = match last {
        Some((turn, last)) => last.edited(root, &texts, turn, None),
        None => NetlistProjectIndex::build(root, &texts),
    };
    Some(netlist.project_index.store(key, index))
}

/// How far a re-parse of the engineering rendering may sit from the evaluated
/// value before the raw number is shown instead.
///
/// Engineering notation carries three decimals, so a value it has to round —
/// `1/3` becoming `333.333m` — misses by about 1e-6 relative and is rejected.
/// A value it renders exactly misses only by the last bit of the scaling
/// multiply, which is what this tolerance admits.
const ENGINEERING_ROUND_TRIP_TOLERANCE: f64 = 1e-12;

/// One editor hover over a value: the token as written, what it evaluates to
/// at that point in the deck, and where that came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NetlistValueHover {
    /// The token as the reader sees it in the buffer.
    pub(crate) token: String,
    /// The evaluated value, `None` when the deck does not answer here.
    pub(crate) value: Option<String>,
    /// Where the value came from, or why there is none.
    pub(crate) detail: Option<String>,
    /// Whether the answer, with no value, is the parser's: the token is on a
    /// line it does not read, or names a parameter only such lines define.
    pub(crate) not_read: bool,
}

/// A value the source it is written in cannot give alone.
struct ValueAcrossFiles {
    /// `None` when a definition it reads cannot be evaluated here.
    value: Option<f64>,
    /// The parameter bound in another file it reads first, by its position
    /// among the index's symbols.
    elsewhere: usize,
}

/// The parameters an expression reads, followed across the deck's files.
struct AcrossFiles<'a> {
    index: &'a NetlistProjectIndex,
    /// The file and the scope the expression is written in.
    file: usize,
    scope: usize,
    /// What the engine binds each name to in that scope.
    visible: std::collections::HashMap<String, DeckSymbol<'a>>,
    context: rspice_core::netlist::ParamContext,
    /// The names followed, and whether each is bound in another file or
    /// reads one that is.
    moved: std::collections::HashMap<String, bool>,
    elsewhere: Option<usize>,
    /// Whether each such name has its value in `context`.
    settled: bool,
}

impl AcrossFiles<'_> {
    /// Follow the names `expression` reads; whether one is bound in another
    /// file, or reads one that is.
    fn settle_names(&mut self, expression: &str) -> bool {
        let part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | '$' | '#');
        let names = expression
            .split(|c: char| !part(c))
            .filter(|name| name.starts_with(|c: char| c.is_alphabetic() || c == '_'));
        // Every name is settled, also after one that moved.
        let mut moved = false;
        for name in names {
            moved |= self.settle(&name.to_ascii_uppercase());
        }
        moved
    }

    fn settle(&mut self, name: &str) -> bool {
        if let Some(moved) = self.moved.get(name) {
            return *moved;
        }
        let Some(symbol) = self.visible.get(name) else {
            return false;
        };
        let (id, file, line) = (symbol.id(), symbol.file(), symbol.line());
        let (outer, written) = (symbol.scope() != self.scope, symbol.detail().into_owned());
        self.moved.insert(name.to_owned(), false);
        let elsewhere = file != self.file;
        if elsewhere {
            self.elsewhere.get_or_insert(id);
        }
        let expression = written
            .trim()
            .trim_start_matches(['{', '\''])
            .trim_end_matches(['}', '\'']);
        let moved = self.settle_names(expression) || elsewhere;
        if !moved {
            return false;
        }
        self.moved.insert(name.to_owned(), true);
        // A definition outside the subcircuit reads the names outside it,
        // which one inside may hide.
        let hidden = outer && self.reads_hidden(expression, id);
        let value = (!hidden && !self.index.in_conditional(file, line))
            .then(|| rspice_core::netlist::expr::eval_expression(expression, &self.context).ok())
            .flatten();
        match value {
            Some(value) => self.context.set(name, value),
            None => self.settled = false,
        }
        true
    }

    /// Whether `expression`, the value of the definition `of` outside the
    /// reader's scope, reads a name the reader's scope defines again.
    fn reads_hidden(&self, expression: &str, of: usize) -> bool {
        let part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | '$' | '#');
        let outside = self.index.deck.symbol(of).map(|symbol| symbol.scope());
        expression.split(|c: char| !part(c)).any(|name| {
            self.visible
                .get(&name.to_ascii_uppercase())
                .is_some_and(|symbol| {
                    symbol.scope() == self.scope && outside != Some(symbol.scope())
                })
        })
    }
}

/// The editor's value index for one buffer revision, plus the last answer it
/// gave.
///
/// A hover is a paint-rate query and must never cost a parse. The span index
/// is derived once per buffer revision, and again when the debounced parse of
/// that revision arrives with the lines it did not read, away from the frame;
/// a pointer that has not moved reads the retained answer, and a pointer that
/// moved within one scope reuses the retained parameter environment.
#[derive(Debug, Clone)]
pub(super) struct CachedValueIndex {
    revision: u64,
    /// Whether `map` applies what a parse of `revision` left unread.
    read_by_parse: bool,
    map: Arc<ValueMap>,
    /// Parameter environment last built, with the scope it is for.
    context: Option<(Option<String>, rspice_core::netlist::ParamContext)>,
    /// Character index the last hover was resolved at and the project index
    /// it asked, with its answer.
    hovered: Option<(HoveredAt, Option<NetlistValueHover>)>,
}

/// Where a hover was resolved, and the project index it asked.
#[derive(Debug, Clone)]
struct HoveredAt {
    char_index: usize,
    project: Option<std::sync::Weak<NetlistProjectIndex>>,
}

impl HoveredAt {
    fn is(&self, char_index: usize, project: Option<&Arc<NetlistProjectIndex>>) -> bool {
        self.char_index == char_index
            && match (&self.project, project) {
                (Some(asked), Some(project)) => {
                    std::sync::Weak::ptr_eq(asked, &Arc::downgrade(project))
                }
                (None, None) => true,
                _ => false,
            }
    }
}

/// What a value hover reads of one revision of the buffer, built away from
/// the frame: the engine's map of its values, and where each value span
/// starts, so the span under the pointer is found by a search.
#[derive(Debug, Default)]
pub(crate) struct ValueMap {
    map: NetlistSourceMap,
    /// Positions in the map's value spans, by the byte each starts at.
    by_start: Vec<usize>,
    /// The longest value span, in bytes.
    widest: usize,
    /// The text mapped, shared: the next revision's map is this one read
    /// again where the edit since touched it.
    text: RevisedText,
    /// Whether it is the lexical map, every line taken as read: built
    /// without a parse, or after one that left nothing unread.
    lexical: bool,
}

/// What a value map was built for: the buffer's revision, and whether it
/// applies what a parse of it left unread.
type ValueMapKey = (u64, bool);

/// The value maps of the buffer, built away from the editor's thread.
pub(crate) type ValueMapSlot = BackgroundIndex<ValueMapKey, ValueMap>;

impl ValueMap {
    /// The map of `buffer`, read as its parse read it when `reading` carries
    /// what that parse made of its lines.
    fn build(buffer: &RevisedText, reading: Option<&RootReading>) -> Self {
        let map = match reading {
            Some(reading) => {
                let mut map =
                    rspice_core::netlist::source_map_for_editor_as_read(buffer, &reading.unused);
                map.instance_branches = reading.branches.clone();
                map
            }
            None => rspice_core::netlist::source_map_for_editor(buffer),
        };
        let lexical = reading.is_none_or(RootReading::is_plain);
        Self::of(map, buffer.clone(), lexical)
    }

    /// The lexical map of `buffer`, from this one, a lexical map: the cards
    /// the edit since touched read again and the rest moved. An edit to what
    /// scopes the lines around it, or to a deck only a parse reads, is
    /// built anew.
    fn edited(&self, buffer: &RevisedText) -> Self {
        let change = buffer
            .edit_since(self.text.revision())
            .or_else(|| DeckTextChange::between(&self.text, buffer));
        let Some(change) = change else {
            return Self::of(self.map.clone(), buffer.clone(), true);
        };
        match rspice_core::netlist::source_map_for_editor_edited(
            &self.map, &self.text, buffer, change,
        ) {
            Some(map) => Self::of(map, buffer.clone(), true),
            None => Self::build(buffer, None),
        }
    }

    fn of(map: NetlistSourceMap, text: RevisedText, lexical: bool) -> Self {
        let spans = &map.value_spans;
        let mut by_start = (0..spans.len()).collect::<Vec<_>>();
        by_start.sort_by_key(|at| spans[*at].span.start);
        let widest = spans.iter().map(|span| span.span.len()).max().unwrap_or(0);
        Self {
            map,
            by_start,
            widest,
            text,
            lexical,
        }
    }
}

impl std::ops::Deref for ValueMap {
    type Target = NetlistSourceMap;

    fn deref(&self) -> &NetlistSourceMap {
        &self.map
    }
}

/// A large deck's map is as many allocations as it writes values: whoever
/// lets go of it last, it is freed away from that thread.
impl Drop for ValueMap {
    fn drop(&mut self) {
        rspice_design::freed_away::free_away(&mut self.map);
    }
}

impl CachedValueIndex {
    /// The index of `map`, built for `revision`, read as its parse read it
    /// when `read_by_parse`.
    const fn of(revision: u64, read_by_parse: bool, map: Arc<ValueMap>) -> Self {
        Self {
            revision,
            read_by_parse,
            map,
            context: None,
            hovered: None,
        }
    }

    /// A blank map in place of the one kept, for a test of what a hover
    /// reads it for.
    #[cfg(test)]
    pub(super) fn blank_map(&mut self) {
        self.map = Arc::new(ValueMap::default());
    }

    /// The answer the last hover query got, so a surface test can state which
    /// hover a render painted rather than reading it back off pixels.
    #[cfg(test)]
    pub(super) fn last_hover(&self) -> Option<&NetlistValueHover> {
        self.hovered.as_ref().and_then(|(_, hover)| hover.as_ref())
    }

    fn context_for(&mut self, scope: Option<&str>) -> &rspice_core::netlist::ParamContext {
        let retained = self
            .context
            .as_ref()
            .is_some_and(|(retained_scope, _)| retained_scope.as_deref() == scope);
        if !retained {
            self.context = None;
        }
        let map = Arc::clone(&self.map);
        &self
            .context
            .get_or_insert_with(|| (scope.map(str::to_owned), map.param_context_in(scope)))
            .1
    }

    /// What a hover at character `char_index` of `buffer`, the source
    /// `dependency_identity` names, says when a name there is bound in
    /// another file of the deck, or reads one that is, as `project` binds
    /// it: the value the engine reads, or no value, and where that is
    /// defined. `None` when the source alone has the answer.
    fn resolve_across(
        &mut self,
        project: &NetlistProjectIndex,
        dependency_identity: Option<&str>,
        buffer: &RevisedText,
        char_index: usize,
        messages: MessageCatalog,
    ) -> Option<NetlistValueHover> {
        let byte = buffer
            .byte_of_char(char_index)
            .filter(|byte| *byte < buffer.len())?;
        let map = Arc::clone(&self.map);
        let span = narrowest_value_span(&map, byte).filter(|span| span.unread.is_none())?;
        let (token, expression) = match span.kind {
            NetlistValueKind::Expression => (
                (span.span.end <= buffer.len())
                    .then(|| buffer.slice(span.span.clone()).into_owned())?,
                &span.expression,
            ),
            NetlistValueKind::ParamDefinition | NetlistValueKind::ParamReference => {
                (span.name.clone(), &span.name)
            }
        };
        let context = self.context_for(span.scope.as_deref()).clone();
        let found =
            project.value_across_files(dependency_identity, span.line, expression, context)?;
        let elsewhere = project.deck.symbol(found.elsewhere)?;
        // An instance may give the names around it values of its own.
        let value = found.value.filter(|_| map.instance_branches.is_empty());
        let name = elsewhere.name();
        // Under a name's own value only the place is news.
        let place = if value.is_some() && token.eq_ignore_ascii_case(&name) {
            MessageId::NetlistDetailsPlace
        } else {
            MessageId::NetlistHoverDefinedInFile
        };
        Some(NetlistValueHover {
            token,
            value: value.map(format_hover_value),
            detail: Some(messages.format(
                place,
                &[
                    ("name", &name),
                    ("file", &project.file_name(elsewhere.file(), messages)),
                    ("line", &elsewhere.line().to_string()),
                ],
            )),
            // The answer, though it has no number.
            not_read: value.is_none(),
        })
    }

    fn resolve(
        &mut self,
        buffer: &RevisedText,
        char_index: usize,
        messages: MessageCatalog,
    ) -> Option<NetlistValueHover> {
        // Which lines of a `.if` block or an inline `.lib` section are read is
        // the parser's decision. Until a parse of this revision has made it,
        // no value in the deck can be vouched for.
        if !self.read_by_parse && self.map.decided_by_parse {
            return None;
        }
        let byte = buffer
            .byte_of_char(char_index)
            .filter(|byte| *byte < buffer.len())?;
        let map = Arc::clone(&self.map);
        let span = narrowest_value_span(&map, byte)?;
        let token = match span.kind {
            NetlistValueKind::Expression => (span.span.end <= buffer.len())
                .then(|| buffer.slice(span.span.clone()).into_owned())?,
            NetlistValueKind::ParamDefinition | NetlistValueKind::ParamReference => {
                span.name.clone()
            }
        };
        if let Some(reason) = &span.unread {
            return Some(NetlistValueHover {
                token,
                value: None,
                detail: Some(messages.format(
                    MessageId::NetlistHoverNotRead,
                    &[("reason", &unread_reason(reason, messages))],
                )),
                not_read: true,
            });
        }
        let scope = span.scope.as_deref();
        let bindings = match span.kind {
            NetlistValueKind::Expression => Vec::new(),
            NetlistValueKind::ParamDefinition | NetlistValueKind::ParamReference => {
                map.param_definitions_for(&span.name, scope, span.line)
            }
        };
        let binding = bindings.first().copied();
        // A definition a later one in its scope supersedes binds nothing: the
        // name reads as the value the binding definition gives every reader.
        let superseded = span.kind == NetlistValueKind::ParamDefinition
            && binding.is_some()
            && bindings
                .iter()
                .all(|definition| definition.span != span.span);
        let expression = if superseded {
            &span.name
        } else {
            &span.expression
        };
        let instances = (!map.instance_branches.is_empty())
            .then(|| map.line_reading(expression, scope, span.line));
        let own_context;
        let context = match instances {
            None => self.context_for(scope),
            Some(LineReading::Alike(context)) => {
                own_context = *context;
                &own_context
            }
            Some(LineReading::ByInstance) => {
                return Some(NetlistValueHover {
                    token,
                    value: None,
                    detail: Some(messages.text(MessageId::NetlistHoverDependsOnInstance)),
                    not_read: false,
                });
            }
            Some(LineReading::ByDefinition {
                lines,
                mut contexts,
            }) => {
                let values = contexts
                    .iter()
                    .map(|context| rspice_core::netlist::expr::eval_expression(expression, context))
                    .collect::<Vec<_>>();
                // A value no instance has says why, as one instance's does.
                if contexts.is_empty() || values.iter().any(Result::is_ok) {
                    return Some(NetlistValueHover {
                        token,
                        value: values
                            .into_iter()
                            .map(|value| value.map(format_hover_value))
                            .collect::<Result<Vec<_>, _>>()
                            .ok()
                            .and_then(|values| either_value(values, messages)),
                        detail: Some(depends_on_lines(&lines, messages)),
                        not_read: false,
                    });
                }
                own_context = contexts.swap_remove(0);
                &own_context
            }
        };
        let evaluated = rspice_core::netlist::expr::eval_expression(expression, context);
        let mut not_read = false;
        let (value, detail) = match evaluated {
            Ok(value) => (
                Some(format_hover_value(value)),
                (span.kind == NetlistValueKind::ParamReference || superseded)
                    .then_some(binding)
                    .flatten()
                    .map(|definition| {
                        messages.format(
                            MessageId::NetlistHoverDefinedLine,
                            &[("line", &definition.line.to_string())],
                        )
                    }),
            ),
            Err(rspice_core::netlist::expr::ExprError::UndefinedParam(name)) => {
                let unread_definition = map
                    .unread_definition_for(&name, span.scope.as_deref())
                    .and_then(|definition| Some((definition, definition.unread.as_ref()?)));
                not_read = unread_definition.is_some();
                let detail = match unread_definition {
                    Some((definition, reason)) => messages.format(
                        MessageId::NetlistHoverDefinedOnlyUnread,
                        &[
                            ("name", &definition.name),
                            ("line", &definition.line.to_string()),
                            ("reason", &unread_reason(reason, messages)),
                        ],
                    ),
                    None => messages.format(
                        MessageId::NetlistHoverUndefinedParameter,
                        &[("name", &name)],
                    ),
                };
                (None, Some(detail))
            }
            Err(error) => (
                None,
                Some(messages.format(
                    MessageId::NetlistHoverNotEvaluable,
                    &[("reason", &error.to_string())],
                )),
            ),
        };
        Some(NetlistValueHover {
            token,
            value,
            detail,
            not_read,
        })
    }
}

/// `values`, those a name has in one instance or another, as `1k, 2k or 3k`,
/// each once.
fn either_value(values: Vec<String>, messages: MessageCatalog) -> Option<String> {
    let mut distinct = Vec::<String>::new();
    for value in values {
        if !distinct.contains(&value) {
            distinct.push(value);
        }
    }
    let last = distinct.pop()?;
    if distinct.is_empty() {
        return Some(last);
    }
    Some(messages.format(
        MessageId::NetlistHoverEitherValue,
        &[("values", &distinct.join(", ")), ("last", &last)],
    ))
}

/// That the instance decides which definition binds, and the lines of those
/// that do.
fn depends_on_lines(lines: &[usize], messages: MessageCatalog) -> String {
    let mut lines = lines.iter().map(usize::to_string).collect::<Vec<_>>();
    let last = lines.pop().unwrap_or_default();
    messages.format(
        MessageId::NetlistHoverDependsOnLines,
        &[("lines", &lines.join(", ")), ("last", &last)],
    )
}

/// Why the parser did not read a line, as the hover says it.
fn unread_reason(reason: &UnreadSourceReason, messages: MessageCatalog) -> String {
    match reason {
        UnreadSourceReason::ConditionalBranch { condition, holds } => messages.format(
            MessageId::NetlistHoverUntakenBranch,
            &[
                ("condition", condition),
                ("holds", if *holds { "true" } else { "false" }),
            ],
        ),
        UnreadSourceReason::NoInstanceBranch { subcircuit } => messages.format(
            MessageId::NetlistHoverNoInstanceBranch,
            &[("subcircuit", subcircuit)],
        ),
        UnreadSourceReason::LibrarySection { name } => {
            messages.format(MessageId::NetlistHoverUnselectedSection, &[("name", name)])
        }
    }
}

/// The value a reader is pointing at: the tightest span covering `byte`, so a
/// name inside an expression wins over the expression around it, and of two
/// as tight the first. Only the spans starting at most the longest span's
/// length before it are read.
fn narrowest_value_span(map: &ValueMap, byte: usize) -> Option<&NetlistValueSpan> {
    let spans = &map.value_spans;
    let first = map
        .by_start
        .partition_point(|at| spans[*at].span.start < byte.saturating_sub(map.widest));
    let end = map
        .by_start
        .partition_point(|at| spans[*at].span.start <= byte);
    map.by_start[first..end]
        .iter()
        .copied()
        .filter(|at| spans[*at].span.contains(&byte))
        .min_by_key(|at| (spans[*at].span.len(), *at))
        .map(|at| &spans[at])
}

/// Engineering notation only when re-parsing it lands back on the evaluated
/// value; a value the notation would round renders raw.
fn format_hover_value(value: f64) -> String {
    if !value.is_finite() {
        return value.to_string();
    }
    let engineering = crate::quantity::format_engineering_value(value);
    match crate::quantity::parse_engineering_value(&engineering) {
        Ok(parsed) if (parsed - value).abs() <= value.abs() * ENGINEERING_ROUND_TRIP_TOLERANCE => {
            engineering
        }
        _ => value.to_string(),
    }
}

/// What the parameter or expression under the pointer evaluates to where it is
/// written, with the bindings the engine gives its scope, without running
/// anything.
///
/// `buffer` is the visible source, which is also what a generated document or
/// a read-only run snapshot projects; a unified comparison is not a deck and
/// answers nothing.
///
/// The map of the buffer's values is built away from the frame, once per
/// revision: a pointer hovering before it is built answers nothing, and the
/// frame its build wakes answers. `wait` waits for it, as a command does. A
/// deck of several files answers once its index is built too, which binds a
/// name to the file that defines it.
pub(crate) fn value_hover_at_in(
    ctx: &egui::Context,
    model: &Model,
    netlist: &mut NetlistDocumentState,
    messages: MessageCatalog,
    buffer: &RevisedText,
    char_index: usize,
    wait: bool,
) -> Option<NetlistValueHover> {
    if netlist.front.is_comparison() || netlist.shown_language_off() {
        return None;
    }
    let revision = netlist.revision;
    let reading = netlist.root_reading_at(revision);
    let key = (revision, reading.is_some());
    let current = netlist
        .value_index
        .as_ref()
        .is_some_and(|index| (index.revision, index.read_by_parse) == key);
    if !current {
        let wait = wait || netlist.waits_for_indexes();
        let slot = &mut netlist.value_maps;
        // The lexical map of a revision before this one is read again only
        // where the edit since touched it. A parse that left nothing unread,
        // and nothing to the instances, read every line as the lexical map
        // does.
        let reading = reading.filter(|reading| !reading.is_plain());
        let last = slot.built().map(|(_, map)| map).filter(|map| map.lexical);
        let build = move |text: &RevisedText| match (&last, reading.as_deref()) {
            (Some(last), None) => last.edited(text),
            (_, reading) => ValueMap::build(text, reading),
        };
        let map = if wait {
            slot.wait_for(|built| *built == key)
                .unwrap_or_else(|| slot.store(key, build(buffer)))
        } else {
            if slot.wants(|built| *built == key) {
                let (text, wake) = (buffer.clone(), ctx.clone());
                slot.start(key, move || build(&text), move || wake.request_repaint());
            }
            let (built, map) = slot.built()?;
            if *built != key {
                return None;
            }
            map
        };
        netlist.value_index = Some(CachedValueIndex::of(key.0, key.1, map));
    }
    let project = if wait {
        project_index_now(model, netlist)
    } else {
        project_index_in(ctx, model, netlist)
    };
    if project.is_none() && shown_root_in(model, netlist).is_some() {
        return None;
    }
    let dependency = netlist.front.include().map(str::to_owned);
    let index = netlist.value_index.as_mut()?;
    if let Some((resolved_at, hover)) = &index.hovered
        && resolved_at.is(char_index, project.as_ref())
    {
        return hover.clone();
    }
    let hover = match project.as_ref().filter(|project| project.files.len() > 1) {
        // The index of the text before the last keys binds nothing here.
        Some(project)
            if project
                .file_holding(dependency.as_deref(), buffer)
                .is_none() =>
        {
            None
        }
        Some(project) => index
            .resolve_across(project, dependency.as_deref(), buffer, char_index, messages)
            .or_else(|| index.resolve(buffer, char_index, messages)),
        None => index.resolve(buffer, char_index, messages),
    };
    let at = HoveredAt {
        char_index,
        project: project.as_ref().map(Arc::downgrade),
    };
    index.hovered = Some((at, hover.clone()));
    hover
}

/// What a hover on the name at character `char_index` of the source the
/// editor shows says, as the deck's index binds it. It is read once for each
/// index, revision and position, so a held pointer does not re-read the deck
/// every frame.
pub(crate) fn name_hover(
    ctx: &egui::Context,
    model: &Model,
    netlist: &mut NetlistDocumentState,
    char_index: usize,
    messages: MessageCatalog,
) -> Option<ProjectSymbolHover> {
    type Held = (
        std::sync::Weak<NetlistProjectIndex>,
        u64,
        Option<String>,
        usize,
        Option<ProjectSymbolHover>,
    );
    let index = project_index_in(ctx, model, netlist)?;
    let id = egui::Id::new("netlist_name_hover");
    let held = ctx.data(|data| data.get_temp::<Held>(id));
    if let Some((built, revision, dependency, at, hover)) = held
        && std::sync::Weak::ptr_eq(&built, &Arc::downgrade(&index))
        && revision == netlist.revision
        && dependency.as_deref() == netlist.front.include()
        && at == char_index
    {
        return hover;
    }
    let hover = index.hover_at(
        netlist.front.include(),
        &model.simulation.source.netlist_content,
        char_index,
        messages,
    );
    let held: Held = (
        Arc::downgrade(&index),
        netlist.revision,
        netlist.front.include().map(str::to_owned),
        char_index,
        hover.clone(),
    );
    ctx.data_mut(|data| data.insert_temp(id, held));
    hover
}

/// Open `location` in the editor. It reads the model, the netlist editor's
/// state and the include tabs the reader opened.
pub(crate) fn open_project_location_in(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    location: &ProjectSourceLocation,
    messages: MessageCatalog,
) -> Result<(), String> {
    if let Some(identity) = location.dependency_identity.as_deref() {
        super::open_netlist_dependency_from_root_in(
            model,
            netlist,
            open_documents,
            location.root,
            identity,
            messages,
        )?;
    } else {
        match location.root {
            NetlistRoot::Generated => {
                if !netlist.front.shows_generated() || netlist.front.include().is_some() {
                    super::open_generated_primary_in(model, netlist);
                }
            }
            NetlistRoot::Deck => {
                let front = netlist.front_deck().map(|deck| deck.id);
                if !front.is_some_and(|id| {
                    crate::workbench::documents::deck_files::show_deck(model, netlist, id)
                }) {
                    return Err(messages.text(MessageId::NetlistDeckClosed));
                }
            }
            NetlistRoot::Comparison => {
                return Err(messages.text(MessageId::NetlistComparisonHasNoDefinitions));
            }
            NetlistRoot::RunInput => {
                return Err(messages.text(MessageId::NetlistRunInputHasNoDefinitions));
            }
        }
    }
    netlist.cursor_line = location.line.saturating_sub(1);
    netlist.requested_line = Some(location.line);
    Ok(())
}

/// Why the commands that read the deck's index are greyed: its language
/// features are off, or there is no text shown to index, said as a press
/// says it, in `none`'s words for the second. `None` while there is an
/// index to read, or one can be built; nothing is built to answer.
pub(crate) fn index_refusal(
    model: &Model,
    netlist: &NetlistDocumentState,
    messages: MessageCatalog,
    none: MessageId,
) -> Option<String> {
    if netlist.shown_language_off() {
        return Some(messages.text(MessageId::NetlistDeckLanguageOffShort));
    }
    shown_root_in(model, netlist)
        .is_none()
        .then(|| messages.text(none))
}

/// Why an action that reads the project index has none: the deck's language
/// features are off, or there is no index of the text shown.
pub(crate) fn no_index(netlist: &NetlistDocumentState, messages: MessageCatalog) -> String {
    messages.text(if netlist.shown_language_off() {
        MessageId::NetlistDeckLanguageOffShort
    } else {
        MessageId::NetlistSignatureNoIndex
    })
}

/// Go to the definition of the symbol at the caret, opening the source it
/// is in, over the model, the netlist editor's state, the include tabs the
/// reader opened and the session.
pub fn go_to_definition_at_cursor_in(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    workbench: &mut rspice_app_workbench::workbench::state::WorkbenchSession,
) -> Result<String, String> {
    let messages = workbench.messages();
    let symbol = symbol_at_cursor(
        &model.simulation.source.netlist_content,
        netlist.cursor_char_index,
    )
    .ok_or_else(|| messages.text(MessageId::NetlistPlaceCaretOnName))?;
    let index = project_index_now(model, netlist).ok_or_else(|| no_index(netlist, messages))?;
    // The read under the caret binds the definition its scope sees: a
    // subcircuit's own parameter inside it, the deck's outside. Where the
    // instances of a subcircuit take different `.if` branches it binds the
    // one they all read, or no one definition.
    let bound = index.definition_at(
        netlist.front.include(),
        &model.simulation.source.netlist_content,
        netlist.cursor_char_index,
    );
    let named = || {
        let named = index.definitions_named(&symbol).into_iter();
        named
            .map(|definition| definition.definition)
            .collect::<Vec<_>>()
    };
    let by_instances = instance_definition_lines(
        netlist,
        &model.simulation.source.netlist_content,
        netlist.cursor_char_index,
    );
    let definitions = match (by_instances.as_deref(), bound) {
        (Some(&[line]), Some(Some(definition))) => {
            let bound = named()
                .into_iter()
                .find(|named| named.line == line && named.root == definition.root);
            vec![bound.unwrap_or(definition)]
        }
        (Some([_, _, ..]), _) | (_, None) => named(),
        (_, Some(Some(definition))) => vec![definition],
        (_, Some(None)) => Vec::new(),
    };
    match definitions.as_slice() {
        [] => Err(messages.format(MessageId::NetlistNoDefinition, &[("name", &symbol)])),
        [definition] => {
            open_project_location_in(model, netlist, open_documents, definition, messages)?;
            Ok(messages.format(MessageId::NetlistOpenedDefinition, &[("name", &symbol)]))
        }
        _ => {
            workbench.navigator_visible = true;
            workbench.set_navigator_filter(symbol.clone());
            Ok(messages.format(
                MessageId::NetlistFoundDefinitions,
                &[("count", &definitions.len().to_string()), ("name", &symbol)],
            ))
        }
    }
}

/// The lines that define the parameter read at `char_index` of `buffer`, the
/// text on screen, for one instance or another of the subcircuit it is read
/// in. `None` where the deck leaves its instances no `.if` branch to choose,
/// and where no parameter is read.
fn instance_definition_lines(
    netlist: &NetlistDocumentState,
    buffer: &RevisedText,
    char_index: usize,
) -> Option<Vec<usize>> {
    let reading = netlist
        .root_reading_at(netlist.revision)
        .filter(|reading| !reading.branches.is_empty())?;
    let built = netlist.value_maps.built();
    let map = built
        .filter(|(built, _)| **built == (netlist.revision, true))
        .map_or_else(
            || Arc::new(ValueMap::build(buffer, Some(&reading))),
            |(_, map)| map,
        );
    let span = narrowest_value_span(&map, buffer.byte_of_char(char_index)?)
        .filter(|span| span.kind == NetlistValueKind::ParamReference && span.unread.is_none())?;
    let bindings = map.param_definitions_for(&span.name, span.scope.as_deref(), span.line);
    Some(bindings.iter().map(|definition| definition.line).collect())
}

/// Signature help, raised by its command for the deck editor on screen,
/// which opens the hint at its caret as it draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShowSignatureAtCaret;

impl crate::workbench::framework::requests::Request for ShowSignatureAtCaret {
    const DRAIN: crate::workbench::framework::requests::Drain =
        crate::workbench::framework::requests::Drain::SourceEditor;
}

/// Show the signature of the directive or call at the caret: a directive's
/// own, or the definition the deck's index binds the call to.
pub fn show_signature_help_at_cursor(
    model: &Model,
    netlist: &mut NetlistDocumentState,
    messages: MessageCatalog,
) -> Result<String, String> {
    let source = model.simulation.source.netlist_content.clone();
    let cursor = netlist.cursor_char_index;
    let (title, detail) = match super::completion::directive_signature_at(&source, cursor, messages)
    {
        Some(directive) => directive,
        None => {
            let index =
                project_index_now(model, netlist).ok_or_else(|| no_index(netlist, messages))?;
            match index.signature_at(netlist.front.include(), &source, cursor, messages) {
                Some(Ok(signature)) => (signature.title, signature.detail),
                Some(Err(name)) => {
                    return Err(messages
                        .format(MessageId::NetlistNothingInScopeDefines, &[("name", &name)]));
                }
                None => return Err(messages.text(MessageId::NetlistSignaturePlaceCaret)),
            }
        }
    };
    netlist.signature_help = NetlistSignatureHelpState {
        open: true,
        revision: netlist.revision,
        cursor_char_index: cursor,
        title: title.clone(),
        detail,
    };
    Ok(messages.format(MessageId::NetlistSignatureShowing, &[("name", &title)]))
}

/// Find symbol: the outline's search, shown and focused, which finds a
/// name or a line in every file of the deck. Refused while the deck's
/// language features are off or there is no text to search.
pub(crate) fn open_workspace_symbols(
    model: &Model,
    netlist: &mut NetlistDocumentState,
    workbench: &mut rspice_app_workbench::workbench::state::WorkbenchSession,
) -> Result<String, String> {
    let messages = workbench.messages();
    if let Some(refusal) =
        index_refusal(model, netlist, messages, MessageId::NetlistSignatureNoIndex)
    {
        return Err(refusal);
    }
    workbench.navigator_visible = true;
    workbench
        .outbox
        .push(crate::workbench::framework::requests::FocusNavigatorSearch);
    Ok(messages.text(MessageId::NetlistSearchPrompt))
}

pub(crate) fn preferred_quick_fix_available(netlist: &NetlistDocumentState) -> bool {
    preferred_quick_fix(netlist).is_some()
}

pub fn apply_preferred_quick_fix(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    messages: MessageCatalog,
) -> Result<String, String> {
    let fix =
        preferred_quick_fix(netlist).ok_or_else(|| messages.text(MessageId::NetlistNoQuickFix))?;
    apply_quick_fix(model, netlist, &fix, messages)
}

/// Apply the fix one named finding offered.
///
/// The Problems grid holds findings rather than a caret, so it names the
/// finding it is standing on and the editor resolves the fix. Taking the
/// caret's fix instead would apply whatever fix happened to be on the line the
/// netlist editor was last left on, which is not the finding the reader
/// selected.
pub fn apply_quick_fix_for_finding(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    finding: uuid::Uuid,
    messages: MessageCatalog,
) -> Result<String, String> {
    let fix = netlist
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.canonical.diagnostic_id == finding && diagnostic.is_current())
        .and_then(BoundQuickFix::of)
        .ok_or_else(|| messages.text(MessageId::NetlistFindingHasNoFix))?;
    apply_quick_fix(model, netlist, &fix, messages)
}

/// Why the fix the finding `finding` offered cannot be applied now, read
/// without applying anything, or `None` when it can: Add file… needs the
/// open deck kept in the project and a name to keep the file under, and an
/// edit needs the text in front to take edits.
#[must_use]
pub fn quick_fix_refusal(
    model: &Model,
    netlist: &NetlistDocumentState,
    finding: uuid::Uuid,
    messages: MessageCatalog,
) -> Option<String> {
    if let Some(request) = add_file_request_for_finding(netlist, finding) {
        return crate::workbench::documents::deck_files::add_file_refusal(
            netlist, &request, messages,
        );
    }
    (!super::active_netlist_source_is_editable_in(model, netlist))
        .then(|| messages.text(MessageId::NetlistQuickFixReadOnly))
}

/// The file the finding `finding` offers to add to its deck, when its fix
/// is Add file…: the fix asks the reader for a file before it edits.
#[must_use]
pub fn add_file_request_for_finding(
    netlist: &NetlistDocumentState,
    finding: uuid::Uuid,
) -> Option<crate::state::netlist_diagnostics::DeckFileRequest> {
    netlist
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.canonical.diagnostic_id == finding && diagnostic.is_current())
        .and_then(|diagnostic| diagnostic.fix.as_ref()?.add_file.clone())
}

/// The file the caret's line offers to add to its deck, when the fix at
/// the caret is Add file….
#[must_use]
pub fn preferred_add_file_request(
    netlist: &NetlistDocumentState,
) -> Option<crate::state::netlist_diagnostics::DeckFileRequest> {
    preferred_quick_fix(netlist).and_then(|bound| bound.fix.add_file)
}

/// A fix, and the exact source it was computed against.
///
/// A fix is a byte range and the text that replaces it, so it means something
/// only for the bytes it was read off. A finding's own currency cannot vouch
/// for that: the editor marks its findings stale only while it is drawn, so
/// a fix pressed from the Problems page with the editor off screen — twice, or
/// after any other edit — would rewrite whatever bytes had moved into its
/// range since.
struct BoundQuickFix {
    fix: crate::state::netlist_diagnostics::DiagnosticFix,
    /// The editor revision the finding was validated at.
    revision: u64,
    /// The digest of the exact buffer it was validated against.
    validation_id: Arc<str>,
}

impl BoundQuickFix {
    fn of(diagnostic: &crate::state::netlist_diagnostics::Diagnostic) -> Option<Self> {
        diagnostic.fix.clone().map(|fix| Self {
            fix,
            revision: diagnostic.canonical.revision,
            validation_id: Arc::clone(&diagnostic.canonical.validation_id),
        })
    }
}

fn apply_quick_fix(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    bound: &BoundQuickFix,
    messages: MessageCatalog,
) -> Result<String, String> {
    if !super::active_netlist_source_is_editable_in(model, netlist) {
        return Err(messages.text(MessageId::NetlistQuickFixReadOnly));
    }
    let source = model.simulation.source.netlist_content.clone();
    // The revision is the binding every editor path moves; the digest is what
    // still holds against a writer that replaces the bytes without moving it.
    if netlist.revision != bound.revision
        || crate::state::content_digest(&source).to_string() != *bound.validation_id
    {
        return Err(messages.text(MessageId::NetlistQuickFixTextChanged));
    }
    let fix = &bound.fix;
    if fix.add_file.is_some() {
        return Err(messages.format(
            MessageId::NetlistQuickFixAsksForFile,
            &[("fix", &fix.label)],
        ));
    }
    if fix.span.start > fix.span.end
        || fix.span.end > source.len()
        || !source.is_char_boundary(fix.span.start)
        || !source.is_char_boundary(fix.span.end)
    {
        return Err(messages.text(MessageId::NetlistQuickFixNoLongerFits));
    }
    let mut replacement = source.as_str().to_owned();
    replacement.replace_range(fix.span.clone(), &fix.replacement);
    let edit = if let Some(identity) = netlist.front.include() {
        super::OwnedNetlistReplacement::dependency(identity, &source, replacement, 1)
    } else {
        super::OwnedNetlistReplacement::root(&source, replacement, 1)
    };
    super::replace_deck_files_as(
        model,
        netlist,
        vec![edit],
        messages.text(MessageId::NetlistQuickFixStep),
        messages,
    )?;
    Ok(messages.format(MessageId::NetlistQuickFixApplied, &[("fix", &fix.label)]))
}

fn preferred_quick_fix(netlist: &NetlistDocumentState) -> Option<BoundQuickFix> {
    netlist
        .diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic.is_current() && diagnostic.canonical.revision == netlist.revision
        })
        .filter(|diagnostic| {
            diagnostic.line.or(diagnostic.source_line) == Some(netlist.cursor_line)
        })
        .find_map(BoundQuickFix::of)
}

/// The name the caret at character `cursor_char_index` of `source` stands
/// in or at either end of. A name is written on one line, so only the
/// caret's line is read.
fn symbol_at_cursor(source: &RevisedText, cursor_char_index: usize) -> Option<String> {
    let at = source.byte_of_char(cursor_char_index)?;
    let start = source.line_start_at(at);
    let line = source.slice(start..source.line_end_at(at));
    let characters = line.chars().collect::<Vec<_>>();
    let cursor_char_index = line[..at - start].chars().count();
    let symbol_character = |character: char| {
        character.is_ascii_alphanumeric() || matches!(character, '_' | '$' | '!' | '#')
    };
    let mut start = cursor_char_index;
    while start > 0 && symbol_character(characters[start - 1]) {
        start -= 1;
    }
    let mut end = cursor_char_index;
    while end < characters.len() && symbol_character(characters[end]) {
        end += 1;
    }
    (start < end).then(|| characters[start..end].iter().collect())
}

#[cfg(test)]
pub(crate) mod tests;
