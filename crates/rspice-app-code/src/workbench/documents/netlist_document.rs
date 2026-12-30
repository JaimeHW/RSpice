//! Netlist document engine.
//!
//! This module owns editor diagnostics, syntax highlighting, completion and
//! run-to-run diff state. It has no application-chrome
//! chrome; the canonical Netlist workspace composes it as a document surface.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]
#![cfg_attr(not(test), deny(clippy::panic, clippy::unreachable))]

use std::collections::HashSet;
use std::sync::Arc;

use crate::state::netlist_diagnostics::NetlistDiagnosticCollection;
use crate::workbench::app_state::diagnostic_store::NetlistCollection;
use rspice_app_runs::workbench::slots::runs::RunsState;
use rspice_app_state::workbench::app_state::model::Model;

use crate::workbench::{MessageCatalog, MessageId};

const MAX_OPEN_NETLIST_SECONDARY_DOCUMENTS: usize = 128;

mod baseline;
mod comparison;
mod completion;
pub mod cross_probe;
pub(crate) mod diagnostics;
pub(crate) mod dialect;
mod editor;
mod executed_deck;
mod highlight;
mod index_worker;
pub mod language;
mod navigation;
mod param_scan;
pub(crate) mod references;
mod run_refusal;
pub(crate) mod session;
mod source_index;
mod value_at_caret;
pub use navigation::{character_column, open_diagnostic_location, open_source_location};
pub use references::open_deck_place;
pub use session::{NetlistPanelLayout, NetlistSession};
pub use value_at_caret::{SayAtCaret, ShowValueAtCaret, say_at_caret};

pub use super::netlist_tabs::{CompareSide, NetlistRoot, NetlistTab};

pub(crate) use comparison::{DiffLine, diff_line_counts, diff_lines};
pub use comparison::{close_revision_comparison, reveal_executed_deck};
pub use comparison::{
    close_run_deck_snapshot, compare_run_deck_snapshot_in, open_executed_deck_in,
    open_netlist_comparison, run_input_artifact_name, show_manual_run_input_in,
};
pub use comparison::{compare, compare_generated_revision, source_file_name};
pub use diagnostics::DiagnosticSeverity;
pub use editor::show as show_editor;
pub(crate) use editor::{bring_findings_current, is_missing_file_finding, poll_findings};
pub use editor::{
    commit_edit as commit_editor_edit, editor_id_in, open_editor_ids_in, release_closed_editors,
};
pub(crate) use executed_deck::run_snapshot_source_in;
pub use executed_deck::{ExecutedDeckSelection, ExecutedDeckVerification};
pub(crate) use source_index::current_source_index_in;
pub use source_index::{
    root_deck_source_index, root_deck_source_index_now, visible_source_index_in,
    visible_source_index_now,
};

#[derive(Debug, Clone, PartialEq, Eq)]
enum OwnedNetlistReplacementTarget {
    Root,
    Dependency(String),
}

/// One replacement in the open deck or an include file open beside it,
/// prepared before any file changes. The original text prevents a stale
/// search result from changing newer text: the file must still hold it.
/// Both texts are shared, with the file and the history, not copied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedNetlistReplacement {
    target: OwnedNetlistReplacementTarget,
    original: crate::state::RevisedText,
    replacement: crate::state::RevisedText,
    replacement_count: usize,
}

impl OwnedNetlistReplacement {
    #[must_use]
    pub fn root(original: &str, replacement: String, replacement_count: usize) -> Self {
        Self {
            target: OwnedNetlistReplacementTarget::Root,
            original: original.into(),
            replacement: replacement.into(),
            replacement_count,
        }
    }

    #[must_use]
    pub fn dependency(
        logical_identity: impl Into<String>,
        original: &str,
        replacement: String,
        replacement_count: usize,
    ) -> Self {
        Self {
            target: OwnedNetlistReplacementTarget::Dependency(logical_identity.into()),
            original: original.into(),
            replacement: replacement.into(),
            replacement_count,
        }
    }

    /// `replacement` in place of `original` in the file `include` names (the
    /// deck for `None`), both texts shared rather than copied: a file read
    /// again from disk, its tab's text the original.
    #[must_use]
    pub(crate) fn of_texts(
        include: Option<&str>,
        original: crate::state::RevisedText,
        replacement: crate::state::RevisedText,
        replacement_count: usize,
    ) -> Self {
        Self {
            target: include.map_or(OwnedNetlistReplacementTarget::Root, |key| {
                OwnedNetlistReplacementTarget::Dependency(key.to_owned())
            }),
            original,
            replacement,
            replacement_count,
        }
    }
}

impl OwnedNetlistReplacement {
    /// The include the replacement edits, or none for the deck itself.
    fn include(&self) -> Option<&str> {
        match &self.target {
            OwnedNetlistReplacementTarget::Root => None,
            OwnedNetlistReplacementTarget::Dependency(key) => Some(key),
        }
    }

    fn reversed(&self) -> Self {
        Self {
            target: self.target.clone(),
            original: self.replacement.clone(),
            replacement: self.original.clone(),
            replacement_count: self.replacement_count,
        }
    }
}

/// A step of the netlist page's history: a command's change to one or more
/// files open on the page, which Undo takes back in all of them at once,
/// whichever deck's tab is in front.
#[derive(Debug, Clone)]
struct NetlistEditJournalEntry {
    /// The deck the step was made in: whose own file a change to no include
    /// is, and whose files the include files it changed are when the
    /// project keeps that deck as text.
    deck: crate::state::DeckId,
    /// Whether the project keeps the deck as text: its include files are
    /// its own, not files on disk any deck may read.
    kept: bool,
    description: EditDescription,
    forward: Vec<OwnedNetlistReplacement>,
    reverse: Vec<OwnedNetlistReplacement>,
}

impl NetlistEditJournalEntry {
    /// Whether the step changed the file the deck `deck` names `include`,
    /// its own file for `None`: an include file on disk is one file
    /// whichever deck reads it.
    fn touches(&self, deck: crate::state::DeckId, include: Option<&str>) -> bool {
        let same_deck = self.deck == deck;
        self.forward
            .iter()
            .any(|replacement| match (replacement.include(), include) {
                (None, None) => same_deck,
                (Some(changed), Some(include)) => changed == include && (same_deck || !self.kept),
                _ => false,
            })
    }

    /// Whether the step changed a file `other` changed too.
    fn shares_a_file_with(&self, other: &Self) -> bool {
        self.forward
            .iter()
            .any(|replacement| other.touches(self.deck, replacement.include()))
    }

    /// The files the step changed, by the names their tabs show, as a
    /// sentence lists them.
    fn files(&self, decks: &super::open_decks::OpenDecks, messages: MessageCatalog) -> String {
        let names = self
            .forward
            .iter()
            .map(|replacement| {
                decks.file(self.deck, replacement.include()).map_or_else(
                    || replacement.include().unwrap_or_default().to_owned(),
                    super::deck_files::OpenFile::name,
                )
            })
            .collect::<Vec<_>>();
        match names.split_last() {
            Some((last, [])) => last.clone(),
            Some((last, rest)) => messages.format(
                MessageId::NetlistStepFiles,
                &[("files", &rest.join(", ")), ("last", last)],
            ),
            None => String::new(),
        }
    }
}

/// What a step of the netlist page's history did, as Undo and Redo name it.
#[derive(Debug, Clone)]
enum EditDescription {
    /// A step its maker gave no name.
    Unnamed,
    /// A step its maker named, such as a rename.
    Named(String),
}

impl EditDescription {
    fn text(&self, messages: MessageCatalog) -> String {
        match self {
            Self::Unnamed => messages.text(MessageId::NetlistEditStep),
            Self::Named(text) => text.clone(),
        }
    }
}

/// Why a set of replacements changed nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeckEditRefusal {
    /// No deck is open.
    NoDeck,
    /// A file a replacement names is no longer open.
    FileClosed,
    /// A file changed after the replacements were prepared from it: the
    /// file, by the name its tab shows.
    FileChanged(String),
}

impl DeckEditRefusal {
    #[must_use]
    pub fn text(&self, messages: MessageCatalog) -> String {
        messages.text(match self {
            Self::NoDeck => MessageId::NetlistReplaceNoDeck,
            Self::FileClosed => MessageId::NetlistReplaceFileClosed,
            Self::FileChanged(_) => MessageId::NetlistReplaceFileChanged,
        })
    }

    /// Why a step of the page's history was not taken: a file it changed
    /// has changed since, named, so the reader knows which edit to take back
    /// first.
    fn of_step(&self, messages: MessageCatalog) -> String {
        match self {
            Self::FileChanged(file) => {
                messages.format(MessageId::SourceEditStepRefused, &[("file", file)])
            }
            Self::NoDeck | Self::FileClosed => self.text(messages),
        }
    }
}

/// As many steps as the editor keeps of the histories a replaced text took
/// with it, and as the Verilog-A page keeps of its own: the histories that
/// make one chain of Undo run out together.
const MAX_NETLIST_EDIT_JOURNAL_ENTRIES: usize = 64;

/// Keep `entry` as the newest step of the page's history. What was undone
/// in a file it changed can no longer be redone.
fn record_netlist_edit(state: &mut NetlistDocumentState, entry: NetlistEditJournalEntry) {
    state
        .edit_redo
        .retain(|step| !step.shares_a_file_with(&entry));
    state.edit_undo.push(entry);
    if state.edit_undo.len() > MAX_NETLIST_EDIT_JOURNAL_ENTRIES {
        state.edit_undo.remove(0);
    }
}

/// Follow the files of the open deck `deck` to the copies a save made of
/// them, `renamed` giving each include's key before and after: the Undo and
/// Redo steps made in the deck change the copies. A step that changed one of
/// `rewritten`, the files whose text the save changed, can be taken no more,
/// nor can one under it in a file such a step changed; they go, so that Undo
/// goes on to the steps that still apply.
pub(crate) fn move_edits(
    state: &mut NetlistDocumentState,
    deck: crate::state::DeckId,
    renamed: &[(String, String)],
    rewritten: &[Option<String>],
) {
    for steps in [&mut state.edit_undo, &mut state.edit_redo] {
        let mut lost = rewritten.to_vec();
        let mut kept = Vec::with_capacity(steps.len());
        for mut step in std::mem::take(steps).into_iter().rev() {
            if step.deck == deck {
                for change in step.forward.iter_mut().chain(&mut step.reverse) {
                    if let OwnedNetlistReplacementTarget::Dependency(key) = &mut change.target
                        && let Some((_, new)) = renamed.iter().find(|(old, _)| old == key)
                    {
                        key.clone_from(new);
                    }
                }
            }
            if lost.iter().any(|file| step.touches(deck, file.as_deref())) {
                lost.extend(
                    step.forward
                        .iter()
                        .map(|change| change.include().map(str::to_owned)),
                );
            } else {
                kept.push(step);
            }
        }
        kept.reverse();
        *steps = kept;
    }
}

/// Forget the Undo and Redo steps that change any of the files the deck
/// `deck` names among `files` (an include by its key, the deck itself as
/// `None`), whose edits were let go: the text they were made on is gone.
pub(crate) fn forget_edits_to(
    state: &mut NetlistDocumentState,
    deck: crate::state::DeckId,
    files: &[Option<String>],
) {
    let touches = |entry: &NetlistEditJournalEntry| {
        files
            .iter()
            .any(|file| entry.touches(deck, file.as_deref()))
    };
    state.edit_undo.retain(|entry| !touches(entry));
    state.edit_redo.retain(|entry| !touches(entry));
}

/// The deck file `front` shows: the deck's id, and the include it shows,
/// none for the deck itself. `None` for any other tab, whose text the page's
/// history never changes.
fn front_file(front: &NetlistTab) -> Option<(crate::state::DeckId, Option<&str>)> {
    match front {
        NetlistTab::Deck(deck) => Some((*deck, None)),
        NetlistTab::Include {
            deck: Some(deck),
            path,
        } => Some((*deck, Some(path.as_str()))),
        _ => None,
    }
}

/// Where the newest of `steps` that changed the file `front` shows is.
fn newest_step(front: &NetlistTab, steps: &[NetlistEditJournalEntry]) -> Option<usize> {
    let (deck, include) = front_file(front)?;
    steps.iter().rposition(|step| step.touches(deck, include))
}

/// The file in front was edited: what was undone in it can no longer be
/// redone.
fn drop_redo_in_front(netlist: &mut NetlistDocumentState) {
    if let Some((deck, include)) = front_file(&netlist.front) {
        netlist
            .edit_redo
            .retain(|step| !step.touches(deck, include));
    }
}

/// Apply a set of replacements to the open deck and its open includes, all
/// or none: every file's text is checked against the text the replacement
/// was prepared from before any of them changes.
pub fn replace_deck_files(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    replacements: Vec<OwnedNetlistReplacement>,
    messages: MessageCatalog,
) -> Result<usize, String> {
    apply_deck_replacements(model, netlist, replacements).map_err(|refusal| refusal.text(messages))
}

/// [`replace_deck_files`], refused for a reason rather than in words.
pub(crate) fn apply_deck_replacements(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    replacements: Vec<OwnedNetlistReplacement>,
) -> Result<usize, DeckEditRefusal> {
    let deck = netlist.front_deck_id().ok_or(DeckEditRefusal::NoDeck)?;
    replace_deck_files_impl(
        model,
        netlist,
        deck,
        replacements,
        Some(EditDescription::Unnamed),
    )
}

/// [`apply_deck_replacements`] to the files of the open deck `deck`, as a
/// step of the page's history named `description`.
pub(crate) fn apply_deck_replacements_as(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    deck: crate::state::DeckId,
    replacements: Vec<OwnedNetlistReplacement>,
    description: String,
) -> Result<usize, DeckEditRefusal> {
    replace_deck_files_impl(
        model,
        netlist,
        deck,
        replacements,
        Some(EditDescription::Named(description)),
    )
}

/// [`replace_deck_files`] as a step of the page's history named
/// `description`, which Undo takes back in every file it changed at once.
pub(crate) fn replace_deck_files_as(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    replacements: Vec<OwnedNetlistReplacement>,
    description: String,
    messages: MessageCatalog,
) -> Result<usize, String> {
    let deck = netlist
        .front_deck_id()
        .ok_or_else(|| DeckEditRefusal::NoDeck.text(messages))?;
    replace_deck_files_impl(
        model,
        netlist,
        deck,
        replacements,
        Some(EditDescription::Named(description)),
    )
    .map_err(|refusal| refusal.text(messages))
}

/// Apply `replacements` to the files of the open deck `deck`, all or none,
/// kept as a step of the page's history so `described` when there is a
/// description: Undo and Redo apply theirs without one.
fn replace_deck_files_impl(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    deck: crate::state::DeckId,
    replacements: Vec<OwnedNetlistReplacement>,
    described: Option<EditDescription>,
) -> Result<usize, DeckEditRefusal> {
    let applied = replacements
        .into_iter()
        .filter(|replacement| {
            replacement.replacement_count > 0 && replacement.original != replacement.replacement
        })
        .collect::<Vec<_>>();
    if applied.is_empty() {
        return Ok(0);
    }
    let deck_id = deck;
    for replacement in &applied {
        let file = netlist
            .decks
            .file(deck_id, replacement.include())
            .ok_or(DeckEditRefusal::FileClosed)?;
        // The text the replacement was prepared from, told at once by its
        // revision when the file still holds that very text.
        if !file.text.same_text(&replacement.original) {
            return Err(DeckEditRefusal::FileChanged(file.name()));
        }
    }
    let changed_count = applied
        .iter()
        .map(|replacement| replacement.replacement_count)
        .sum::<usize>();
    for replacement in &applied {
        if let Some(file) = netlist.decks.file_mut(deck_id, replacement.include()) {
            file.edit_to(&replacement.replacement);
        }
        super::deck_files::keep_stored_edit(
            model,
            &mut netlist.decks,
            deck_id,
            replacement.include(),
        );
    }
    if let Some(file) = active_deck_file_in(netlist) {
        model.simulation.source.netlist_content = file.text.clone();
    }
    netlist.next_revision(&model.simulation.source.netlist_content);
    model.invalidate_source_evidence();
    if let Some(description) = described {
        let reverse = applied
            .iter()
            .rev()
            .map(OwnedNetlistReplacement::reversed)
            .collect();
        let kept = netlist
            .decks
            .get(deck_id)
            .is_some_and(super::deck_files::OpenDeck::is_stored);
        record_netlist_edit(
            netlist,
            NetlistEditJournalEntry {
                deck: deck_id,
                kept,
                description,
                forward: applied,
                reverse,
            },
        );
    }
    Ok(changed_count)
}

/// Put `text` in place of the text of the file in front, as a step of the
/// page's history named `description`. What the editor shows is kept as the
/// file's text first, so the typing before it stays a step of the editor's
/// own, the next one Undo takes. Whether that changed the file.
pub(crate) fn replace_front_file(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    text: String,
    description: String,
) -> bool {
    if !netlist.front.shows_deck() {
        return false;
    }
    keep_editor_text(model, netlist, true);
    let include = netlist.front.include().map(str::to_owned);
    let Some((deck, original)) = netlist.front_deck().and_then(|deck| {
        netlist
            .decks
            .file(deck.id, include.as_deref())
            .map(|file| (deck.id, file.text.clone()))
    }) else {
        return false;
    };
    let edit = OwnedNetlistReplacement::of_texts(include.as_deref(), original, text.into(), 1);
    replace_deck_files_impl(
        model,
        netlist,
        deck,
        vec![edit],
        Some(EditDescription::Named(description)),
    )
    .is_ok_and(|changed| changed > 0)
}

/// Give a tab to each include of an open deck that holds edits not yet
/// saved and has none, so no unsaved edit is out of sight: a step of the
/// page's history can change a file whose tab was closed.
pub(crate) fn show_edited_includes(
    netlist: &NetlistDocumentState,
    open_documents: &mut HashSet<crate::workbench::state::WorkspaceDocumentId>,
) {
    for deck in &netlist.decks {
        let root = deck.tab_id();
        for file in netlist.decks.includes_of(deck.id).filter(|file| file.dirty) {
            open_documents.insert(
                crate::workbench::state::WorkspaceDocumentId::NetlistDependency {
                    root,
                    logical_identity: file.key(),
                },
            );
        }
    }
}

/// Whether Undo has a step of the page's history to take in the file in
/// front. Never on a tab the page's history does not change.
#[must_use]
pub fn can_undo_netlist_edit(netlist: &NetlistDocumentState) -> bool {
    newest_step(&netlist.front, &netlist.edit_undo).is_some()
}

/// Whether Redo has a step of the page's history to take in the file in
/// front.
#[must_use]
pub fn can_redo_netlist_edit(netlist: &NetlistDocumentState) -> bool {
    newest_step(&netlist.front, &netlist.edit_redo).is_some()
}

/// Take back the newest step of the page's history that changed the file in
/// front, in every file it changed: what was undone and where, in a
/// sentence, or `None` when the file has no step to take back. A step a file
/// has changed since is kept, and the refusal names the file.
pub fn undo_netlist_edit(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    messages: MessageCatalog,
) -> Result<Option<String>, String> {
    take_netlist_step(model, netlist, true, messages)
}

/// Apply again the newest step undone in the file in front, in every file
/// it changed, as [`undo_netlist_edit`] takes one back.
pub fn redo_netlist_edit(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    messages: MessageCatalog,
) -> Result<Option<String>, String> {
    take_netlist_step(model, netlist, false, messages)
}

fn take_netlist_step(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    undo: bool,
    messages: MessageCatalog,
) -> Result<Option<String>, String> {
    let steps = if undo {
        &netlist.edit_undo
    } else {
        &netlist.edit_redo
    };
    let Some(index) = newest_step(&netlist.front, steps) else {
        return Ok(None);
    };
    let (entry, replacements) = if undo {
        let entry = netlist.edit_undo.remove(index);
        let replacements = entry.reverse.clone();
        (entry, replacements)
    } else {
        let entry = netlist.edit_redo.remove(index);
        let replacements = entry.forward.clone();
        (entry, replacements)
    };
    if let Err(refusal) = replace_deck_files_impl(model, netlist, entry.deck, replacements, None) {
        // The step stays where it was, to be taken once the newer edit in
        // the file named is taken back.
        if undo {
            netlist.edit_undo.insert(index, entry);
        } else {
            netlist.edit_redo.insert(index, entry);
        }
        return Err(refusal.of_step(messages));
    }
    let said = messages.format(
        if undo {
            MessageId::NetlistStepUndone
        } else {
            MessageId::NetlistStepRedone
        },
        &[
            ("step", &entry.description.text(messages)),
            ("files", &entry.files(&netlist.decks, messages)),
        ],
    );
    if undo {
        netlist.edit_redo.push(entry);
    } else {
        netlist.edit_undo.push(entry);
    }
    Ok(Some(said))
}

/// Replace the text of the file in front, the open deck or an include open
/// beside it, with `text`. Whether that changed it. What a test types.
#[cfg(any(test, feature = "test-support"))]
pub fn edit_deck_file(model: &mut Model, netlist: &mut NetlistDocumentState, text: String) -> bool {
    let shown = std::mem::replace(&mut model.simulation.source.netlist_content, text.into());
    if keep_editor_text(model, netlist, false) {
        return true;
    }
    model.simulation.source.netlist_content = shown;
    false
}

/// Keep the text the editor left as the model's netlist source as the text
/// of the file in front, the open deck or an include open beside it: the
/// one copy an edit makes. Whether that changed it, which a text the editor
/// `typed` says by its revision and any other text by its content. The
/// page's history stays: a step is checked against the files' texts when it
/// is taken.
fn keep_editor_text(model: &mut Model, netlist: &mut NetlistDocumentState, typed: bool) -> bool {
    if !netlist.front.shows_deck() {
        return false;
    }
    let include = netlist.front.include().map(str::to_owned);
    let Some(deck) = netlist.front_deck_id() else {
        return false;
    };
    let text = &model.simulation.source.netlist_content;
    if !netlist
        .decks
        .file_mut(deck, include.as_deref())
        .is_some_and(|file| {
            if typed {
                file.take_typed(text)
            } else {
                file.edit_to(text)
            }
        })
    {
        return false;
    }
    super::deck_files::keep_stored_edit(model, &mut netlist.decks, deck, include.as_deref());
    netlist.next_revision(&model.simulation.source.netlist_content);
    model.invalidate_source_evidence();
    true
}

/// The canonical document a root names: the generated primary. A deck is a
/// file, not a document, and revision comparisons and run snapshots have
/// none. It reads the model and the netlist editor's state.
fn canonical_root_document_in<'a>(
    model: &'a Model,
    _netlist: &'a NetlistDocumentState,
    root: NetlistRoot,
) -> Option<&'a crate::state::NetlistDocument> {
    match root {
        NetlistRoot::Generated => model.netlist_artifacts.generated_document.as_ref(),
        NetlistRoot::Deck | NetlistRoot::Comparison | NetlistRoot::RunInput => None,
    }
}

/// The file in front when the open deck or an include beside it is: the
/// file the editor edits and Save writes.
#[must_use]
pub fn active_deck_file_in(netlist: &NetlistDocumentState) -> Option<&super::deck_files::OpenFile> {
    netlist
        .decks
        .file(netlist.front_deck()?.id, netlist.front.include())
}

/// Exact retained dependency currently projected as a first-class source
/// document. The dependency source remains canonical inside its root
/// `NetlistDocument`; this function never synthesizes a second source store.
/// It reads the model and the netlist editor's state.
pub(crate) fn active_dependency_in<'a>(
    model: &'a Model,
    netlist: &'a NetlistDocumentState,
) -> Option<&'a crate::state::DependencyMetadata> {
    let identity = netlist.front.include()?;
    canonical_root_document_in(model, netlist, netlist.front.root_kind())?
        .dependencies()
        .iter()
        .find(|dependency| dependency.locator().logical_identity() == identity)
}

/// Whether the page shows the last Generated netlist that built, which the
/// design as it stands can no longer be turned into: its text is not the
/// design's, and its tab and Problems say why.
#[must_use]
fn kept_build_in_front(model: &Model, netlist: &NetlistDocumentState) -> bool {
    netlist.front.include().is_none()
        && netlist.front.shows_generated()
        && matches!(
            model.netlist_artifacts.generation_refusal,
            Some(crate::state::GenerationRefusal::Refused { .. })
        )
}

/// Whether the editor edits what it shows: the open deck and the includes
/// open beside it, which save to their files. The generated netlist, its
/// includes, a comparison and a run's input are read-only. It reads the
/// netlist editor's state.
#[must_use]
pub fn active_netlist_source_is_editable_in(
    _model: &Model,
    netlist: &NetlistDocumentState,
) -> bool {
    active_deck_file_in(netlist).is_some()
}

/// Which netlist document a manual deck run would take its source from.
///
/// Before the session has activated a document, an open deck outranks the
/// generated primary; afterwards the active document is the answer and
/// nothing infers one from the visible buffer.
///
/// It reads the model and the netlist editor's state.
pub(crate) fn effective_active_document_in(netlist: &NetlistDocumentState) -> NetlistRoot {
    if netlist.active_document_initialized {
        netlist.front.root_kind()
    } else if !netlist.decks.is_empty() {
        NetlistRoot::Deck
    } else {
        NetlistRoot::Generated
    }
}

/// The exact deck text a manual run would consume right now.
///
/// The run gate and the post-run strip both have to name the same bytes: one
/// decides whether the deck may run, the other whether the deck still matches
/// the run that already happened.
///
/// It reads the model and the netlist editor's state.
pub(crate) fn working_deck_source_in<'a>(
    model: &'a Model,
    netlist: &'a NetlistDocumentState,
) -> &'a crate::state::RevisedText {
    let deck = if netlist.active_document_initialized {
        netlist.front_deck()
    } else {
        netlist.decks.iter().next()
    };
    match deck {
        Some(deck) if effective_active_document_in(netlist) == NetlistRoot::Deck => &deck.root.text,
        _ => &model.simulation.source.netlist_content,
    }
}

/// Open a resolved direct or transitive dependency without changing its root
/// document selection or ownership. Unresolved and stale identities fail
/// closed and leave the current buffer unchanged. It works over the model, the
/// netlist editor's state and the include tabs the reader opened.
pub(crate) fn open_netlist_dependency_in(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<crate::workbench::state::WorkspaceDocumentId>,
    logical_identity: &str,
    messages: MessageCatalog,
) -> Result<(), String> {
    let root = netlist.front.root_kind();
    open_netlist_dependency_from_root_in(
        model,
        netlist,
        open_documents,
        root,
        logical_identity,
        messages,
    )
}

/// Why [`open_diagnostic_location`] would refuse to open the finding
/// `diagnostic_id`, read without opening anything, or `None` when it would
/// open: a finding the netlist no longer lists, or one reported against
/// text that has changed since.
#[must_use]
pub fn diagnostic_location_refusal(
    netlist: &NetlistDocumentState,
    diagnostic_id: uuid::Uuid,
    messages: MessageCatalog,
) -> Option<String> {
    match netlist.listed_finding(diagnostic_id) {
        None => Some(messages.text(MessageId::NetlistFindingGone)),
        Some((_, _, false)) => Some(messages.text(MessageId::NetlistFindingOutOfDate)),
        Some(_) => None,
    }
}

/// Why [`open_deck_place`] would refuse to open the place in `include` of
/// the open deck `deck`, or of the generated netlist with none; in the deck
/// itself with no include. Read without opening anything; `None` when it
/// would open. An include of a deck file that is not open yet is read from
/// disk only as the place opens, so one that then does not read is said
/// there.
#[must_use]
pub fn deck_place_refusal(
    model: &Model,
    netlist: &NetlistDocumentState,
    deck: Option<crate::state::DeckId>,
    include: Option<&str>,
    messages: MessageCatalog,
) -> Option<String> {
    let Some(deck) = deck else {
        let document = canonical_root_document_in(model, netlist, NetlistRoot::Generated);
        return match (document, include) {
            (None, _) => Some(messages.text(MessageId::NetlistIncludeRootGone)),
            (Some(_), None) => None,
            (Some(document), Some(identity)) => document
                .dependencies()
                .iter()
                .find(|dependency| dependency.locator().logical_identity() == identity)
                .and_then(crate::state::DependencyMetadata::source)
                .is_none()
                .then(|| messages.text(MessageId::NetlistIncludeGone)),
        };
    };
    let Some(deck) = netlist.decks.get(deck) else {
        return Some(messages.text(MessageId::NetlistDeckClosed));
    };
    let identity = include?;
    let path = std::path::Path::new(identity);
    let key = if deck.is_stored() {
        rspice_design::deck::stored_file_path(path)
    } else {
        path.to_string_lossy().into_owned()
    };
    let kept = netlist.decks.include(deck.id, &key).is_some()
        || deck
            .stored_files
            .as_ref()
            .is_none_or(|files| files.iter().any(|file| file.path == key));
    (!kept).then(|| {
        let file = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        messages.format(MessageId::NetlistIncludeNotKept, &[("file", &file)])
    })
}

/// Open a dependency of the given root document, over the model, the netlist
/// editor's state and the include tabs the reader opened.
pub fn open_netlist_dependency_from_root_in(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<crate::workbench::state::WorkspaceDocumentId>,
    root: NetlistRoot,
    logical_identity: &str,
    messages: MessageCatalog,
) -> Result<(), String> {
    if root == NetlistRoot::Deck {
        let path = std::path::PathBuf::from(logical_identity);
        let deck = netlist
            .front_deck_id()
            .or_else(|| netlist.decks.first().map(|deck| deck.id))
            .ok_or_else(|| messages.text(MessageId::NetlistNoDeckOpen))?;
        return super::deck_files::show_include(
            model,
            netlist,
            open_documents,
            deck,
            &path,
            messages,
        );
    }
    if root == NetlistRoot::Comparison {
        return Err(messages.text(MessageId::NetlistComparisonHasNoIncludes));
    }
    let document = canonical_root_document_in(model, netlist, root)
        .ok_or_else(|| messages.text(MessageId::NetlistIncludeRootGone))?;
    let root_document_id = document.id();
    let source = document
        .dependencies()
        .iter()
        .find(|dependency| dependency.locator().logical_identity() == logical_identity)
        .and_then(crate::state::DependencyMetadata::source)
        .ok_or_else(|| messages.text(MessageId::NetlistIncludeGone))?
        .into();
    let deck = match root {
        NetlistRoot::Deck => netlist.front_deck_id(),
        _ => None,
    };
    put_dependency_in_front(
        model,
        netlist,
        open_documents,
        deck,
        root_document_id,
        logical_identity,
        source,
        messages,
    )
}

/// Put the include `logical_identity` in front on the tab it shows with
/// beside the document named `root_document_id`, showing `source`, read in
/// the context of the open deck `deck`, or of the generated netlist with
/// none.
#[allow(clippy::too_many_arguments)]
pub(crate) fn put_dependency_in_front(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<crate::workbench::state::WorkspaceDocumentId>,
    deck: Option<crate::state::DeckId>,
    root_document_id: crate::state::NetlistDocumentId,
    logical_identity: &str,
    source: crate::state::RevisedText,
    messages: MessageCatalog,
) -> Result<(), String> {
    let tab = crate::workbench::state::WorkspaceDocumentId::NetlistDependency {
        root: root_document_id,
        logical_identity: logical_identity.to_owned(),
    };
    if !open_documents.contains(&tab)
        && open_documents.len() >= MAX_OPEN_NETLIST_SECONDARY_DOCUMENTS
    {
        return Err(messages.format(
            MessageId::NetlistIncludeTabsFull,
            &[("count", &MAX_OPEN_NETLIST_SECONDARY_DOCUMENTS.to_string())],
        ));
    }
    netlist.set_front(NetlistTab::Include {
        deck,
        path: logical_identity.to_owned(),
    });
    open_documents.insert(tab);
    netlist.active_document_initialized = true;
    model.simulation.source.netlist_content = source;
    netlist.requested_line = None;
    netlist.requested_column = None;
    netlist.cursor_line = 0;
    netlist.changed_lines_wanted = false;
    netlist.close_completion();
    netlist.next_revision(&model.simulation.source.netlist_content);
    model.invalidate_source_evidence();
    Ok(())
}

/// Return from an include document to its exact generated or owned root. It
/// writes the model, the netlist editor's state and the runs.
pub(crate) fn close_active_dependency_in(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    runs: &mut RunsState,
) -> bool {
    if netlist.front.include().is_none() {
        return false;
    }
    netlist.set_front(netlist.front.root());
    model.simulation.source.netlist_content = match netlist.front.root_kind() {
        NetlistRoot::Deck => netlist
            .front_deck()
            .map(|deck| deck.root.text.clone())
            .unwrap_or_default(),
        _ => model.netlist_artifacts.generated_source.clone().into(),
    };
    netlist.requested_line = None;
    netlist.requested_column = None;
    netlist.cursor_line = 0;
    netlist.close_completion();
    netlist.next_revision(&model.simulation.source.netlist_content);
    model.invalidate_source_evidence();
    mark_changed_lines(model, netlist, runs);
    true
}

/// Take the reader to the generated deck from another workspace: the Netlist
/// workspace, with the generated primary in front. With nothing generated the
/// generated document still comes to the front, where the page states why
/// there is none, rather than leaving another deck under the command's name.
/// It works over the model, the netlist editor's state and the workbench.
pub fn show_generated_deck(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    workbench: &mut crate::workbench::state::WorkbenchSession,
) {
    front_generated(model, netlist);
    if workbench.workspace != crate::workbench::state::Workspace::Netlist {
        workbench.activate(crate::workbench::state::Workspace::Netlist);
    }
}

/// Put the generated netlist in front of the Netlist page: its text, or with
/// nothing generated the page that states why there is none.
pub fn front_generated(model: &mut Model, netlist: &mut NetlistDocumentState) {
    netlist.generated_closed = false;
    if !open_generated_primary_in(model, netlist)
        && model.netlist_artifacts.generated_document.is_none()
    {
        netlist.set_front(NetlistTab::Generated);
        netlist.active_document_initialized = true;
    }
}

/// Select the immutable generated primary without deleting or changing an
/// owned source or generated-diff document. This is an explicit document
/// transition; navigating among the Netlist workspace's pages must not call it. It
/// works over the model and the netlist editor's state.
pub fn open_generated_primary_in(model: &mut Model, netlist: &mut NetlistDocumentState) -> bool {
    if model.netlist_artifacts.generated_document.is_none()
        || model.netlist_artifacts.generated_source.trim().is_empty()
    {
        return false;
    }
    // Opened again, the generated netlist's tab is back.
    netlist.generated_closed = false;
    // A session that never chose a document is not showing the generated one
    // yet, whatever the default says: the page would put a retained deck in
    // front on its first frame.
    if netlist.active_document_initialized
        && netlist.front.shows_generated()
        && netlist.front.include().is_none()
    {
        return false;
    }
    netlist.set_front(NetlistTab::Generated);
    netlist.active_document_initialized = true;
    model
        .simulation
        .source
        .netlist_content
        .set(model.netlist_artifacts.generated_source.clone());
    netlist.close_completion();
    netlist.next_revision(&model.simulation.source.netlist_content);
    model.invalidate_source_evidence();
    true
}

/// Find asked for on the Netlist page, from its toolbar or the workbench's
/// Find: the deck's editor opens its find bar the next time it draws.
#[derive(Debug, Clone, Default)]
pub struct NetlistFindState {
    pub open: bool,
}

#[derive(Debug, Clone, Default)]
pub struct NetlistComparisonDialogState {
    pub open: bool,
    pub selected_history_index: usize,
    /// Why the last Compare refused, said in the dialog until the next.
    pub error: Option<String>,
}

/// The Generated netlist's Export dialog: the deck alone unless the reader
/// asks for its files with it.
#[derive(Debug, Clone, Default)]
pub struct NetlistExportDialogState {
    pub open: bool,
    pub bundle_dependencies: bool,
    pub include_source_map: bool,
    pub error: Option<String>,
}

/// A deck's run refused because it needs more memory than the machine has
/// installed, which the band above the deck says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryRefusal {
    /// The revision of the deck's text the run was refused for: the band
    /// goes once the deck is edited.
    pub revision: u64,
    /// What the run needs against what the machine has.
    pub shortfall: rspice_simulation::execution::run_memory::MemoryShortfall,
}

/// What a deck's own file was found to hold, parked with the deck while
/// another tab is in front: its check's findings and the indexes behind its
/// language features, as they stood at `revision`. The deck builds nothing
/// while it is behind, and takes them back when it returns with its files
/// as they were.
#[derive(Debug, Clone)]
pub(crate) struct ParkedCheck {
    revision: u64,
    reads: ParkedReads,
    /// The bytes of the deck's files as it parked, which its indexes are
    /// weighed at.
    deck_bytes: u64,
    diag_revision: Option<u64>,
    diagnostics: Arc<NetlistDiagnosticCollection>,
    checked_marks: Option<editor::HeldProblemMarks>,
    missing_file_lines: Arc<[(usize, String)]>,
    diag_basis: editor::CheckBasis<'static>,
    dialect_hint: Option<dialect::DialectHint>,
    symbols: Vec<completion::SymbolEntry>,
    root_reading: Option<(u64, Arc<rspice_core::netlist::RootReading>)>,
    /// What the memory guard lets go first, under pressure.
    indexes: Option<ParkedIndexes>,
}

impl ParkedCheck {
    /// The bytes of the deck's files as it parked.
    pub(crate) const fn deck_bytes(&self) -> u64 {
        self.deck_bytes
    }

    /// Whether it still holds the deck's indexes.
    pub(crate) const fn holds_indexes(&self) -> bool {
        self.indexes.is_some()
    }

    /// Let the deck's indexes go, keeping its findings: they are built
    /// again as it returns.
    pub(crate) fn drop_indexes(&mut self) {
        self.indexes = None;
    }
}

/// What the marks of what changed in a deck since its last run are worked out
/// from: the revisions of its text as it stands and as that run read it, and
/// of the files it reads now.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ChangesKey {
    now: u64,
    ran: u64,
    files: u64,
}

/// The indexes behind a parked deck's language features.
#[derive(Debug, Clone, Default)]
struct ParkedIndexes {
    changed_lines: index_worker::BackgroundIndex<ChangesKey, baseline::ChangedSinceRun>,
    project_index: language::ProjectIndexSlot,
    value_index: Option<language::CachedValueIndex>,
    value_maps: language::ValueMapSlot,
    source_index: source_index::SourceIndexSlot,
}

/// The last findings of a netlist document whose tab left the front, kept
/// for Problems: the generated netlist's, or an open deck's.
#[derive(Debug, Clone)]
struct FindingsBehind {
    document: NetlistTab,
    findings: Arc<NetlistDiagnosticCollection>,
    /// The revision the page stood at as the document left the front.
    revision: u64,
    /// The revision its findings were checked at, if they were.
    validated: Option<u64>,
    /// What it read then ([`NetlistDocumentState::reads_stamp`]).
    reads: u64,
    /// The changes found on disk then.
    reads_changed: u64,
    /// Whether every edit since left what it reads as it was.
    current: bool,
}

impl FindingsBehind {
    /// Whether what the document reads reads as it did when it left the
    /// front, with `reads_changed` changes found on disk now.
    const fn stands(&self, reads_changed: u64) -> bool {
        self.current && self.reads_changed == reads_changed
    }
}

/// What a deck read as it parked, by revision: a deck whose files read
/// otherwise when it returns is checked again.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParkedReads {
    root: u64,
    open: Vec<u64>,
    unopened: usize,
    reads_changed: u64,
}

/// Transient state for one netlist document.
#[derive(Debug, Clone, Default)]
pub struct NetlistDocumentState {
    /// The decks open in the workspace, each with the includes opened
    /// beside it, in the order their tabs show them.
    pub decks: super::open_decks::OpenDecks,
    /// The project decks whose files could not be read, each with a tab in
    /// its missing state, in the order the tabs show them: none is tried
    /// again on every frame.
    pub unreadable_decks: Vec<crate::state::DeckId>,
    /// The project decks whose file was not where the project says when the
    /// disk was last looked at, or when the deck's read failed: the tab's
    /// missing state and the list's mark read it, never the disk.
    pub(crate) missing_decks: Vec<crate::state::DeckId>,
    /// The project decks being read away from the frame, which later frames
    /// take: each one's tab says it is reading meanwhile.
    pub reading_decks: Vec<super::deck_files::DeckRead>,
    /// The include files on disk being read away from the frame, which later
    /// frames take: each one's tab says it is reading meanwhile.
    pub reading_includes: Vec<super::deck_files::include_reads::IncludeRead>,
    /// Whether the page opened the project's first deck as it first showed
    /// the project's decks: it does so once, so a deck whose tab closed
    /// stays closed.
    pub(crate) project_deck_opened: bool,
    /// How many times a file the open deck reads, and no tab holds, was
    /// found changed on disk: each time, the check reads the deck again.
    pub(crate) reads_changed: u64,
    /// A deck file opened from disk that did not read as text, and why: its
    /// open was undone as its read landed, and the shell gives up a project
    /// it made around it.
    pub refused_open: Option<(crate::state::DeckId, String)>,
    /// The run of the deck in front refused because it needs more memory
    /// than the machine has installed: the band above the deck says so
    /// until the deck is edited or run again.
    pub memory_refusal: Option<MemoryRefusal>,
    /// What Run runs on this workspace: read through
    /// [`NetlistDocumentState::run_target`], which answers the plan for a
    /// deck that is no longer open.
    pub(crate) run_target: super::netlist_tabs::RunTarget,
    /// Prior immutable artifacts retained for deterministic revision compare.
    pub generated_history: Vec<crate::state::GeneratedArtifact>,
    /// The open comparison's unified diff, while a comparison tab is open.
    pub generated_diff_source: String,
    /// The tab in front before the comparison, which closing it brings back.
    pub comparison_return: NetlistTab,
    /// The two sides of the open comparison, while a comparison tab is open.
    pub comparison_sides: Option<(CompareSide, CompareSide)>,
    /// The include of the open deck that the open comparison with the disk
    /// compares, when it is an include rather than the deck's own file: the
    /// comparison's tab names it.
    pub comparison_include: Option<String>,
    /// The tab in front of the page.
    pub front: NetlistTab,
    /// Whether the reader closed the generated netlist's tab: it stays
    /// closed until the reader opens it again ([`Self::shows_nothing`]).
    pub(crate) generated_closed: bool,
    /// The left panel's sections and the split between them, as the reader
    /// left them.
    pub panel: session::NetlistPanelLayout,
    /// Whether initial active-document selection has been reconciled with a
    /// just-opened project's deck.
    pub active_document_initialized: bool,
    /// Find/replace surface and selection state.
    pub find: NetlistFindState,
    /// Explicit multi-file replacement history. Ordinary editor keystrokes
    /// keep using the text editor's per-document history; these entries cover
    /// replacements that change one or more open files.
    edit_undo: Vec<NetlistEditJournalEntry>,
    edit_redo: Vec<NetlistEditJournalEntry>,
    pub signature_help: language::NetlistSignatureHelpState,
    pub comparison_dialog: NetlistComparisonDialogState,
    pub export_dialog: NetlistExportDialogState,
    /// One-based source line requested by outline, diagnostics, or find. The
    /// editor consumes this exactly once and places the caret there.
    pub requested_line: Option<usize>,
    /// The one-based column, in characters, the caret takes on the line
    /// requested with it.
    pub(crate) requested_column: Option<usize>,
    /// Whether the text in front, just made or opened, takes the keyboard
    /// once it is drawn.
    pub(crate) keyboard_wanted: bool,
    /// One-based line selected through the current schematic's authoritative
    /// generated source map. Unlike the caret this can remain highlighted
    /// while another editor interaction has focus.
    pub cross_probe_line: Option<usize>,
    /// Buffer revision, bumped on every edit and as the front changes, never
    /// to one given before: a deck's tab back in front takes back the one
    /// its parked check was made at ([`Self::next_revision`]).
    pub revision: u64,
    /// The highest revision given yet, which the next is above.
    revision_high: u64,
    /// The tab whose check and indexes the page holds, and the revision of
    /// the text it showed then: what parks as that tab leaves the front.
    shown: (NetlistTab, u64),
    /// The last findings of each document behind the tab in front, for
    /// Problems.
    behind: Vec<FindingsBehind>,
    /// Why the last press of Run, or of Check and netlist, was refused, for
    /// Problems, until the next.
    run_refusal: Option<run_refusal::RunRefusal>,
    /// Revision the diagnostics were parsed for.
    diag_revision: Option<u64>,
    /// The deck's lines that differ from the last manual run's, and the
    /// included files that do, worked out away from the frame.
    changed_lines: index_worker::BackgroundIndex<ChangesKey, baseline::ChangedSinceRun>,
    /// Whether the marks of the lines changed since the last manual run wait
    /// to be worked out again, as an edit, a run or a return to the deck
    /// asks.
    changed_lines_wanted: bool,
    /// What the root deck the last check read says of the program that
    /// wrote it, found by the check beside its findings.
    dialect_hint: Option<dialect::DialectHint>,
    /// The last check's findings as the editor marks them, with the revision
    /// and the findings they mark.
    checked_marks: Option<editor::HeldProblemMarks>,
    /// The lines the last check's findings of files it could not read point
    /// at, by their zero-based line, as it read them.
    missing_file_lines: std::sync::Arc<[(usize, String)]>,
    /// What the diagnostics read besides the text: the library folders
    /// they resolved includes through, and for the generated netlist where
    /// a run of it looks names up; a change in either stales them as an
    /// edit does.
    diag_basis: editor::CheckBasis<'static>,
    /// `ui.input(..).time` of the last edit, for parse debounce.
    last_edit_time: f64,
    /// Revision the last edit typed in the editor left the buffer at. While
    /// the buffer stands there its indexes may trail it by a build; text put
    /// in the buffer any other way has none until its own is built.
    typed_revision: Option<u64>,
    /// Whether the indexes and the check run away from the frame in the
    /// application's tests too, as they always do outside them.
    background_detached: bool,
    /// Current parse diagnostics.
    pub diagnostics: std::sync::Arc<NetlistDiagnosticCollection>,
    /// The check of the shown source running away from the editor's
    /// thread, and what it found until a frame takes it.
    live_check: editor::LiveCheck,
    /// The deck, the revisions of its text and of the files it reads, and
    /// the results' version the marks of what changed since its last run were
    /// last asked for at.
    marks_asked: Option<(crate::state::DeckId, u64, u64, u64)>,
    /// The tab in front before the run's input, which closing it brings
    /// back and which its comparison compares against.
    pub(crate) run_input_return: NetlistTab,
    /// The session restored at launch, until the page reopens it.
    pending_session: Option<session::NetlistSession>,
    /// Each document's view in its editor, as last drawn.
    editor_views: Vec<(
        NetlistTab,
        crate::workbench::text_editor::virtual_text_editor::EditorView,
    )>,
    /// The views the last launch left documents in, each handed to its
    /// editor the first time it draws the document.
    restore_views: Vec<(
        NetlistTab,
        crate::workbench::text_editor::virtual_text_editor::EditorView,
    )>,
    /// Which executed deck the run-snapshot document is showing.
    ///
    /// Absent means it is showing this session's manual-deck baseline: the
    /// deck somebody typed and ran, which is the only one there is a working
    /// copy to compare against. Present means it is showing the source one
    /// point of a completed run was actually handed — a different artifact,
    /// for a different question, with nothing to diff it against.
    pub executed_deck_view: Option<ExecutedDeckSelection>,
    /// The manual run whose input tab is open and the text that run read,
    /// taken when the tab opened: a later run leaves the tab on its own
    /// run's text.
    pub manual_run_input: Option<(u64, crate::state::RevisedText)>,
    /// The run input whose tab is open, by run and point, while it is.
    pub open_run_input: Option<(u64, Option<usize>)>,
    /// Zero-based line containing the caret.
    pub cursor_line: usize,
    /// Unicode-scalar caret position in the visible source. Language actions
    /// use this exact editor result rather than guessing from the line.
    pub cursor_char_index: usize,
    /// Last non-empty editor selection expressed as an exact byte range in
    /// the visible source. Selection-scoped find never guesses from a line.
    pub selected_byte_range: Option<std::ops::Range<usize>>,
    /// Whether the completion popover was open last frame.
    pub completion_open: bool,
    /// Where the completion popover was typed up or asked for, until the
    /// caret leaves it.
    completion_wanted: Option<completion::WantedAt>,
    /// The deck's names the popover last offered, until the next frame.
    completion_definitions: Option<completion::DefinitionRows>,
    /// Selected completion row.
    pub completion_index: usize,
    /// Harvested `.model` and `.subckt` symbols.
    symbols: Vec<completion::SymbolEntry>,
    /// The project index of the root the editor shows, keyed by the root
    /// document's exact revision and built away from the editor's thread.
    project_index: language::ProjectIndexSlot,
    /// Buffer-revision-keyed value spans behind the editor's value hover.
    value_index: Option<language::CachedValueIndex>,
    /// The maps of the buffer's values the value index reads, built away
    /// from the editor's thread.
    value_maps: language::ValueMapSlot,
    /// What the parse of one buffer revision made of the buffer's lines:
    /// those it left unread, in an untaken `.if` branch or an unselected
    /// inline `.lib` section, and those the instances of a subcircuit read
    /// differently. Absent when that parse failed, or read a deck other than
    /// the buffer as its own root.
    root_reading: Option<(u64, Arc<rspice_core::netlist::RootReading>)>,
    /// Outline and line offsets of the visible buffer. Read through
    /// [`visible_source_index_in`], which is what keeps it current.
    source_index: source_index::SourceIndexSlot,
    /// The same for the project's top-level deck while the editor shows other
    /// text. Read through [`root_deck_source_index`].
    root_deck_index: source_index::SourceIndexSlot,
    /// Whether the top-level deck is the text the editor shows, compared once
    /// for each pair of their revisions.
    root_deck_shown: crate::state::SameTextMemo,
    /// Whether the deck that would run is the one the last manual run read,
    /// compared once for each pair of their revisions.
    pub(crate) run_baseline_shown: crate::state::SameTextMemo,
    /// The name under the caret, as the frame last read it. Read through
    /// [`cross_probe::caret_name`].
    caret_name: cross_probe::CaretNameCache,
    /// Where the generated netlist writes the net last shown from the
    /// schematic. Drawn through [`cross_probe::net_marks`].
    net_marks: cross_probe::NetMarks,
}

impl NetlistDocumentState {
    /// Whether the page has no tab in front: every tab closed, the
    /// generated netlist's included, the page says where a netlist opens
    /// from.
    #[must_use]
    pub fn shows_nothing(&self) -> bool {
        self.front == NetlistTab::Generated && self.generated_closed
    }

    /// Give the deck in front, just made or opened, the keyboard as its text
    /// is first drawn, with the caret at the start of the one-based `line`,
    /// or where it stands.
    pub fn type_in_front_deck(&mut self, line: Option<usize>) {
        self.keyboard_wanted = true;
        if let Some(line) = line {
            self.requested_line = Some(line);
            self.requested_column = Some(1);
        }
    }

    /// Close the completion popover until it is typed up again.
    pub(crate) fn close_completion(&mut self) {
        self.completion_open = false;
        self.completion_wanted = None;
    }

    /// Put `tab` in front: the one way the tab in front changes. On the
    /// Netlist page Run runs the netlist in front: a deck's tab, or the tab
    /// of an include read in a deck's context, makes Run run that deck, and
    /// the generated netlist's, or an include it reads, makes Run run the
    /// test. A comparison, a run's input or a file of the project that decks
    /// include leaves Run as it was.
    pub fn set_front(&mut self, tab: NetlistTab) {
        use super::netlist_tabs::RunTarget;
        match &tab {
            NetlistTab::Deck(id) if self.is_include_file(*id) => {}
            NetlistTab::Deck(id) | NetlistTab::Include { deck: Some(id), .. } => {
                self.run_target = RunTarget::Deck(*id);
            }
            NetlistTab::Generated | NetlistTab::Include { deck: None, .. } => {
                self.run_target = RunTarget::Plan;
            }
            NetlistTab::RunInput { .. } | NetlistTab::Compare { .. } => {}
        }
        self.front = tab;
    }

    /// The deck whose tab is in front, or whose include's tab is.
    #[must_use]
    pub fn front_deck_id(&self) -> Option<crate::state::DeckId> {
        match &self.front {
            NetlistTab::Deck(id) | NetlistTab::Include { deck: Some(id), .. } => Some(*id),
            _ => None,
        }
    }

    /// The open deck whose tab is in front, or whose include's tab is: the
    /// deck the editor, the check and the language features read.
    #[must_use]
    pub fn front_deck(&self) -> Option<&super::deck_files::OpenDeck> {
        self.decks.get(self.front_deck_id()?)
    }

    /// The deck the pages away from the Netlist workspace read, Simulate's
    /// setup among them: [`Self::run_deck`], the deck Run runs, whatever tab
    /// is in front (a comparison or a run's input leaves Run as it was);
    /// else [`Self::front_deck`], else the first open deck.
    #[must_use]
    pub fn root_deck(&self) -> Option<&super::deck_files::OpenDeck> {
        self.run_deck()
            .or_else(|| self.front_deck())
            .or_else(|| self.decks.first())
    }

    /// [`Self::front_deck`], to change.
    pub fn front_deck_mut(&mut self) -> Option<&mut super::deck_files::OpenDeck> {
        let id = self.front_deck_id()?;
        self.decks.get_mut(id)
    }

    /// The open deck Run runs, while Run runs a deck that is open.
    #[must_use]
    pub fn run_deck(&self) -> Option<&super::deck_files::OpenDeck> {
        match self.run_target() {
            super::netlist_tabs::RunTarget::Deck(id) => self.decks.get(id),
            super::netlist_tabs::RunTarget::Plan => None,
        }
    }

    /// Whether the deck `id` holds models or subcircuits for decks to
    /// include rather than a circuit to run: its file is called as one, and
    /// it has no `.end`.
    #[must_use]
    pub(crate) fn is_include_file(&self, id: crate::state::DeckId) -> bool {
        use rspice_design::deck::is_include_file_name;
        let Some(deck) = self.decks.get(id) else {
            return self
                .reading_decks
                .iter()
                .any(|reading| reading.id == id && is_include_file_name(&reading.name));
        };
        is_include_file_name(&deck.root.name())
            && !deck
                .root
                .text
                .as_str()
                .lines()
                .any(|line| line.trim().eq_ignore_ascii_case(".end"))
    }

    /// What Run runs: the deck it was last pointed at while that deck is
    /// open, or being read, which Run waits for, or the deck whose file
    /// could not be read, which Run names and cannot run; else the plan.
    #[must_use]
    pub fn run_target(&self) -> super::netlist_tabs::RunTarget {
        use super::netlist_tabs::RunTarget;
        match self.run_target {
            RunTarget::Deck(id)
                if self.decks.contains(id)
                    || self.reading_decks.iter().any(|reading| reading.id == id)
                    || self.unreadable_decks.contains(&id) =>
            {
                RunTarget::Deck(id)
            }
            RunTarget::Deck(_) | RunTarget::Plan => RunTarget::Plan,
        }
    }

    /// The language features of the deck in front, or of the deck of the
    /// include in front, while they are off: the outline, hover, go to
    /// definition, completion and the check of the deck and its includes
    /// build no index until the reader asks for them.
    #[must_use]
    pub(crate) fn language_off(&self) -> Option<super::deck_memory::LanguageOff> {
        self.front_deck()?.language_off
    }

    /// Whether the language features of the text the editor shows are off:
    /// it is the open deck or one of its includes, and theirs are.
    pub(crate) fn shown_language_off(&self) -> bool {
        self.front.root_kind() == NetlistRoot::Deck && self.language_off().is_some()
    }

    /// Index the deck in front anyway, its language features on again, as
    /// its band offers.
    pub fn index_anyway(&mut self) {
        if let Some(id) = self.front_deck_id()
            && let Some(deck) = self.decks.get_mut(id)
        {
            deck.language_off = None;
            deck.indexed_anyway = true;
        }
    }

    /// Move the buffer, whose text is now `shown`, to a revision never given
    /// before: what an edit and a change of the tab in front do. A deck's tab
    /// that left the front parks what its check and indexes held with the
    /// deck, which builds nothing while it is behind; a deck's tab back in
    /// front whose files read as they did when it parked takes them back,
    /// with the revision they were made at, so it is neither checked nor
    /// indexed again.
    pub(crate) fn next_revision(&mut self, shown: &crate::state::RevisedText) {
        let moved = self.front != self.shown.0;
        if moved {
            self.keep_findings_behind();
            self.park_shown();
        }
        self.revision_high = self.revision_high.max(self.revision).wrapping_add(1);
        self.revision = self.revision_high;
        if moved {
            // The findings of the tab that left are kept behind it for
            // Problems, not shown over the text now in front.
            if !self.unpark_front(shown) {
                self.diagnostics = Arc::default();
            }
            let front = &self.front;
            self.behind.retain(|behind| behind.document != *front);
        }
        self.restamp_behind();
        self.shown = (self.front.clone(), shown.revision());
    }

    /// Keep for Problems the findings of the document whose tab leaves the
    /// front: the generated netlist's, or an open deck's. An include, a
    /// comparison and a run's input keep none: an include's findings are its
    /// deck's, found by the deck's check.
    fn keep_findings_behind(&mut self) {
        let document = self.shown.0.clone();
        if !document.lists_findings() {
            return;
        }
        let kept = FindingsBehind {
            findings: Arc::clone(&self.diagnostics),
            revision: self.revision,
            validated: self.validated_revision(),
            reads: self.reads_stamp(&document),
            reads_changed: self.reads_changed,
            current: true,
            document,
        };
        self.behind
            .retain(|behind| behind.document != kept.document);
        self.behind.push(kept);
    }

    /// What the document `document` reads as it stands, folded by revision:
    /// a deck's own file, the open files its check reads and the files its
    /// include lines read that no tab holds. The changes found on disk are
    /// counted apart ([`FindingsBehind::reads_changed`]).
    fn reads_stamp(&self, document: &NetlistTab) -> u64 {
        let fold = |hash: u64, value: u64| (hash ^ value).wrapping_mul(0x0100_0000_01b3);
        let NetlistTab::Deck(id) = document else {
            return 0;
        };
        let Some(deck) = self.decks.get(*id) else {
            return 0;
        };
        let unopened = Arc::as_ptr(&deck.read_includes).cast::<()>() as usize as u64;
        self.decks.checked_with(*id).fold(
            fold(
                fold(0xcbf2_9ce4_8422_2325, deck.root.text.revision()),
                unopened,
            ),
            |hash, file| fold(hash, file.text.revision()),
        )
    }

    /// Mark stale the findings behind of a document whose files read
    /// otherwise now, and let go of those of a deck that closed. Asked as
    /// the revision moves, which every edit and change of the front does.
    fn restamp_behind(&mut self) {
        let decks = &self.decks;
        self.behind
            .retain(|behind| Self::still_open(decks, &behind.document));
        for index in 0..self.behind.len() {
            let stamp = self.reads_stamp(&self.behind[index].document);
            let behind = &mut self.behind[index];
            behind.current &= stamp == behind.reads;
        }
        self.restamp_refusal();
    }

    /// Whether the document `document` is still open among `decks`: the
    /// generated netlist always is.
    fn still_open(decks: &super::open_decks::OpenDecks, document: &NetlistTab) -> bool {
        match document {
            NetlistTab::Deck(id) => decks.contains(*id),
            _ => true,
        }
    }

    /// The findings kept behind of the documents still open: those of a
    /// deck closed since the revision last moved are let go as it next does.
    fn open_behind(&self) -> impl Iterator<Item = &FindingsBehind> + '_ {
        self.behind
            .iter()
            .filter(|behind| Self::still_open(&self.decks, &behind.document))
    }

    /// The findings of the document in front as Problems lists them: the
    /// generated netlist's or an open deck's, as the page holds them now.
    #[must_use]
    pub fn findings_in_front(&self) -> Option<NetlistCollection<'_>> {
        (self.front.lists_findings() && !self.shows_nothing()).then(|| NetlistCollection {
            findings: &self.diagnostics,
            revision: self.revision,
            validated: self.validated_revision(),
            current: true,
        })
    }

    /// The last findings of each document behind the tab in front, as
    /// Problems lists them: current while what the document reads reads as
    /// it did when it left the front.
    pub fn findings_behind(&self) -> impl Iterator<Item = NetlistCollection<'_>> + '_ {
        self.open_behind().map(|behind| NetlistCollection {
            findings: &behind.findings,
            revision: behind.revision,
            validated: behind.validated,
            current: behind.stands(self.reads_changed),
        })
    }

    /// The finding `diagnostic_id` among those the page holds: the document
    /// it was found in, the finding, and whether it stands current. The
    /// findings of the tab in front are looked through first, then those
    /// kept behind, then why the last run was refused.
    pub(crate) fn listed_finding(
        &self,
        diagnostic_id: uuid::Uuid,
    ) -> Option<(
        NetlistTab,
        &crate::state::netlist_diagnostics::Diagnostic,
        bool,
    )> {
        fn find(
            findings: &NetlistDiagnosticCollection,
            diagnostic_id: uuid::Uuid,
        ) -> Option<&crate::state::netlist_diagnostics::Diagnostic> {
            findings
                .iter()
                .find(|diagnostic| diagnostic.canonical.diagnostic_id == diagnostic_id)
        }
        if let Some(found) = find(&self.diagnostics, diagnostic_id) {
            return Some((self.front.clone(), found, found.is_current()));
        }
        self.open_behind()
            .find_map(|behind| {
                find(&behind.findings, diagnostic_id).map(|found| {
                    (
                        behind.document.clone(),
                        found,
                        behind.stands(self.reads_changed) && found.is_current(),
                    )
                })
            })
            .or_else(|| self.refusal_finding(diagnostic_id))
    }

    /// What the deck `id` reads as it stands, by revision: its own file,
    /// the files open that its check reads, the files its include lines
    /// read that no tab holds, and the changes found on disk since.
    fn reads_of(&self, id: crate::state::DeckId) -> Option<ParkedReads> {
        let deck = self.decks.get(id)?;
        Some(ParkedReads {
            root: deck.root.text.revision(),
            open: self
                .decks
                .checked_with(id)
                .map(|file| file.text.revision())
                .collect(),
            unopened: Arc::as_ptr(&deck.read_includes).cast::<()>() as usize,
            reads_changed: self.reads_changed,
        })
    }

    /// Park with its deck what the check and the indexes of the deck's tab
    /// that leaves the front hold, when they are of the deck's text as it
    /// stands.
    fn park_shown(&mut self) {
        let NetlistTab::Deck(id) = self.shown.0 else {
            return;
        };
        let Some(reads) = self.reads_of(id).filter(|reads| reads.root == self.shown.1) else {
            return;
        };
        let deck_bytes = super::deck_memory::deck_bytes(&self.decks, id);
        let parked = ParkedCheck {
            revision: self.revision,
            reads,
            deck_bytes,
            diag_revision: self.diag_revision,
            diagnostics: Arc::clone(&self.diagnostics),
            checked_marks: self.checked_marks.clone(),
            missing_file_lines: Arc::clone(&self.missing_file_lines),
            diag_basis: self.diag_basis.clone(),
            dialect_hint: self.dialect_hint,
            symbols: std::mem::take(&mut self.symbols),
            root_reading: self.root_reading.clone(),
            indexes: Some(ParkedIndexes {
                changed_lines: std::mem::take(&mut self.changed_lines),
                project_index: std::mem::take(&mut self.project_index),
                value_index: self.value_index.take(),
                value_maps: std::mem::take(&mut self.value_maps),
                source_index: std::mem::take(&mut self.source_index),
            }),
        };
        self.decks.park(id, Box::new(parked));
    }

    /// Take back what the deck's tab now in front parked, when its files,
    /// and the buffer's text `shown`, read as they did then; a parked check
    /// of files that changed since goes, and the deck is checked again.
    /// Whether it took them back.
    fn unpark_front(&mut self, shown: &crate::state::RevisedText) -> bool {
        let NetlistTab::Deck(id) = self.front else {
            return false;
        };
        let Some(parked) = self.decks.unpark(id) else {
            return false;
        };
        if self.reads_of(id).as_ref() != Some(&parked.reads)
            || parked.reads.root != shown.revision()
        {
            return false;
        }
        let ParkedCheck {
            revision,
            diag_revision,
            diagnostics,
            checked_marks,
            missing_file_lines,
            diag_basis,
            dialect_hint,
            symbols,
            root_reading,
            indexes,
            ..
        } = *parked;
        self.revision = revision;
        self.diag_revision = diag_revision;
        self.diagnostics = diagnostics;
        self.checked_marks = checked_marks;
        self.missing_file_lines = missing_file_lines;
        self.diag_basis = diag_basis;
        self.dialect_hint = dialect_hint;
        self.symbols = symbols;
        self.root_reading = root_reading;
        // Indexes the memory guard let go are built again, for the same
        // revision.
        let ParkedIndexes {
            changed_lines,
            project_index,
            value_index,
            value_maps,
            source_index,
        } = indexes.unwrap_or_default();
        self.changed_lines = changed_lines;
        self.project_index = project_index;
        self.value_index = value_index;
        self.value_maps = value_maps;
        self.source_index = source_index;
        true
    }

    /// Whether the buffer stands where an edit typed in the editor left it,
    /// so its indexes may trail it by a build while the writer types.
    fn is_being_typed(&self) -> bool {
        self.typed_revision == Some(self.revision)
    }

    /// Whether a frame waits for the indexes of text that was not typed: in
    /// the application's tests, which read what a frame's text was found to
    /// hold in that same frame, unless they detached the work.
    fn waits_for_indexes(&self) -> bool {
        cfg!(any(test, feature = "test-support")) && !self.background_detached
    }

    /// Let the indexes and the check run away from the frame, as they do
    /// outside the application's tests: what a test of a frame that does not
    /// wait for them asks for.
    #[cfg(any(test, feature = "test-support"))]
    pub fn detach_background_work(&mut self) {
        self.background_detached = true;
        self.live_check.detached = true;
    }

    /// Take the schematic cross-probe's line: withdraw the request it made
    /// before while nothing has asked for another line, mark `line`, and ask
    /// for it while the generated deck is the document shown.
    pub fn project_cross_probe_line(&mut self, released: Option<usize>, line: Option<usize>) {
        if released.is_some() && self.requested_line == released {
            self.requested_line = None;
        }
        self.cross_probe_line = line;
        if line.is_some() && self.front.shows_generated() {
            self.requested_line = line;
        }
    }

    /// The buffer revision the findings this editor holds were validated
    /// against, or `None` where they are no validation: nothing has been
    /// parsed yet, or the comparison is showing, for which the editor clears
    /// its findings without parsing anything.
    pub(crate) fn validated_revision(&self) -> Option<u64> {
        if self.front.is_comparison() {
            return None;
        }
        self.diag_revision
    }

    /// What the root deck the findings were validated against says of the
    /// program that wrote it, when it declares no dialect.
    pub(crate) fn dialect_hint(&self) -> Option<dialect::DialectHint> {
        self.validated_revision().and(self.dialect_hint)
    }

    /// Line `line` of the deck, which a finding of a file the check could
    /// not read points at: as the check that found it read it, else as
    /// `buffer` holds it now.
    pub(crate) fn missing_file_line<'a>(
        &'a self,
        line: usize,
        buffer: &'a crate::state::RevisedText,
    ) -> Option<&'a str> {
        match self.missing_file_lines.iter().find(|(at, _)| *at == line) {
            Some((_, text)) => Some(text),
            None => buffer.lines().nth(line),
        }
    }

    /// Record a settled parse of `revision`, as the editor does once it has
    /// validated the buffer.
    #[cfg(any(test, feature = "test-support"))]
    pub fn mark_validated_for_test(&mut self, revision: u64) {
        self.diag_revision = Some(revision);
    }

    /// What the parse of `revision` made of the buffer's lines, when that
    /// parse has run and read the buffer as its own root.
    pub(crate) fn root_reading_at(
        &self,
        revision: u64,
    ) -> Option<Arc<rspice_core::netlist::RootReading>> {
        self.root_reading
            .as_ref()
            .filter(|(parsed, _)| *parsed == revision)
            .map(|(_, reading)| Arc::clone(reading))
    }

    /// Whether a retained source editing transaction owns exclusive input.
    /// This is queried before painting, so keyboard shortcuts cannot mutate
    /// the document behind a modal during its opening frame.
    pub fn application_modal_open(&self) -> bool {
        self.comparison_dialog.open || self.export_dialog.open
    }
}

/// The run the tab in front belongs to.
#[derive(Debug, Clone, Copy)]
pub enum RunInFront<'a> {
    /// The deck in front runs now, as the run of this sequence.
    Running(u64),
    /// The last run the deck in front completed.
    Deck(&'a rspice_app_runs::simulation::manual_run::DeckRun),
    /// The run whose input the tab shows, by its sequence.
    Input(u64),
}

/// The run the tab in front belongs to: the front deck's own, which a file it
/// includes belongs to as well, or the run whose input the tab shows. `None`
/// for a deck that has not run, and for every tab no deck run made: what
/// another deck ran says nothing of this one.
pub fn run_in_front<'a>(
    netlist: &NetlistDocumentState,
    runs: &'a RunsState,
) -> Option<RunInFront<'a>> {
    match netlist.front.root_kind() {
        NetlistRoot::Deck => {
            let deck = netlist.front_deck_id()?;
            match runs.manual_run.running(deck) {
                Some(run) => Some(RunInFront::Running(run)),
                None => runs.manual_run.last_of(deck).map(RunInFront::Deck),
            }
        }
        NetlistRoot::RunInput => match netlist.executed_deck_view {
            Some(selection) => Some(selection.run_id),
            None => netlist.manual_run_input.as_ref().map(|(run, _)| *run),
        }
        .map(RunInFront::Input),
        NetlistRoot::Generated | NetlistRoot::Comparison => None,
    }
}

/// The deck whose own text the editor shows, whose lines are marked where
/// they changed since its last run: not a file it includes.
fn marked_deck(netlist: &NetlistDocumentState) -> Option<crate::state::DeckId> {
    match netlist.front {
        NetlistTab::Deck(id) => Some(id),
        _ => None,
    }
}

/// Mark the lines of the deck in front changed since its last run before
/// rendering the document, over the model, the netlist editor's state and the
/// runs: again once a run has finished, as another deck comes to the front or
/// its text changes, and as the marks worked out away from the frame are done.
pub fn prepare(model: &mut Model, netlist: &mut NetlistDocumentState, runs: &mut RunsState) {
    // A project opened again has its decks' last runs in its results.
    let decks = model.workspace.content.decks.iter().map(|deck| deck.id);
    if runs
        .manual_run
        .recall(decks, &model.simulation.retained.executed_decks)
    {
        netlist.marks_asked = None;
    }
    let asked = marked_deck(netlist).map(|deck| {
        (
            deck,
            model.simulation.source.netlist_content.revision(),
            include_revisions(netlist, deck),
            model.simulation.view.data_version,
        )
    });
    if netlist.marks_asked != asked {
        netlist.marks_asked = asked;
        mark_changed_lines(model, netlist, runs);
    }
    take_changed_lines(model, netlist, runs);
}

/// The files the open deck `deck` reads through its include lines, as they
/// stand: in the editor where they are open, else as the deck's last check
/// read them from disk.
pub(super) fn includes_now(
    netlist: &NetlistDocumentState,
    deck: crate::state::DeckId,
) -> impl Iterator<Item = (&std::path::Path, &crate::state::RevisedText)> {
    let open = netlist
        .decks
        .read_by(deck)
        .map(|file| (file.path.as_path(), &file.text));
    let read = netlist
        .decks
        .unopened_includes(deck)
        .map(|read| (read.path.as_path(), &read.text));
    open.chain(read)
}

/// One number for the revisions of the files `deck` reads, another once one
/// of them changes.
fn include_revisions(netlist: &NetlistDocumentState, deck: crate::state::DeckId) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut revisions = std::hash::DefaultHasher::new();
    for (_, text) in includes_now(netlist, deck) {
        text.revision().hash(&mut revisions);
    }
    revisions.finish()
}

/// Mark the lines of the deck in front that differ from the text its last run
/// read, and the files it includes that do, over the model, the netlist
/// editor's state and the runs. The diff reads the texts whole, so it is
/// worked out away from the frame
/// ([`start_changed_lines`]) and the marks stand until it is done; in the
/// application's tests it is worked out at once, unless they detached the
/// work.
pub(crate) fn mark_changed_lines(
    model: &Model,
    netlist: &mut NetlistDocumentState,
    runs: &mut RunsState,
) {
    let marked =
        marked_deck(netlist).and_then(|deck| Some((deck, runs.manual_run.last_of_mut(deck)?)));
    let Some((deck, last)) = marked else {
        netlist.changed_lines_wanted = false;
        return;
    };
    if netlist.waits_for_indexes() {
        last.edited_lines = baseline::changed_lines_against_baseline(
            &model.simulation.source.netlist_content,
            &last.text,
        );
        last.changed_files =
            baseline::changed_includes(&last.includes, &owned_includes(netlist, deck));
    } else {
        netlist.changed_lines_wanted = true;
    }
}

/// The files of [`includes_now`], to read away from the frame: their texts
/// are shared, not copied.
fn owned_includes(
    netlist: &NetlistDocumentState,
    deck: crate::state::DeckId,
) -> Vec<(std::path::PathBuf, crate::state::RevisedText)> {
    includes_now(netlist, deck)
        .map(|(path, text)| (path.to_path_buf(), text.clone()))
        .collect()
}

/// The deck in front and what it last ran, with what the marks of what
/// changed between them are kept against; `None` when no marks are wanted.
fn changed_lines_key<'a>(
    model: &Model,
    netlist: &NetlistDocumentState,
    runs: &'a RunsState,
) -> Option<(
    crate::state::DeckId,
    &'a rspice_app_runs::simulation::manual_run::DeckRun,
    ChangesKey,
)> {
    if !netlist.changed_lines_wanted {
        return None;
    }
    let deck = marked_deck(netlist)?;
    let last = runs.manual_run.last_of(deck)?;
    let key = ChangesKey {
        now: model.simulation.source.netlist_content.revision(),
        ran: last.text.revision(),
        files: include_revisions(netlist, deck),
    };
    Some((deck, last, key))
}

/// Start working out what of the deck in front differs from its last run's,
/// away from the frame, when an edit, a run or a return to the deck
/// asked for them and no build of them runs; `ctx`'s next frame is woken
/// when it is done. It reads the model, the runs and the netlist editor's
/// state, and keeps the build in it.
pub(super) fn start_changed_lines(
    ctx: &egui::Context,
    model: &Model,
    netlist: &mut NetlistDocumentState,
    runs: &RunsState,
) {
    let Some((deck, last, key)) = changed_lines_key(model, netlist, runs) else {
        return;
    };
    if netlist.changed_lines.wants(|built| *built == key) {
        let (baseline, ran) = (last.text.clone(), Arc::clone(&last.includes));
        let files = owned_includes(netlist, deck);
        let (current, wake) = (model.simulation.source.netlist_content.clone(), ctx.clone());
        netlist.changed_lines.start(
            key,
            move || baseline::ChangedSinceRun {
                lines: baseline::changed_lines_against_baseline(&current, &baseline),
                files: baseline::changed_includes(&ran, &files),
            },
            move || wake.request_repaint(),
        );
    }
}

/// Take the marks of the lines changed since the deck's last run once their
/// build is done for the two texts as they stand. Marks asked for where none
/// are wanted any more are dropped.
fn take_changed_lines(model: &Model, netlist: &mut NetlistDocumentState, runs: &mut RunsState) {
    if !netlist.changed_lines_wanted {
        return;
    }
    let Some((_, _, key)) = changed_lines_key(model, netlist, runs) else {
        netlist.changed_lines_wanted = false;
        return;
    };
    netlist.changed_lines.wants(|built| *built == key);
    if let Some((built, changed)) = netlist.changed_lines.built()
        && *built == key
        && let Some(last) = marked_deck(netlist).and_then(|deck| runs.manual_run.last_of_mut(deck))
    {
        last.edited_lines = changed.lines.clone();
        last.changed_files = changed.files.clone();
        netlist.changed_lines_wanted = false;
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
#[cfg(test)]
mod tests;
