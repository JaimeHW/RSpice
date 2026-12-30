//! What a session keeps of the Netlist workspace: the tabs open, every
//! deck's among them, the one in front, whether the generated netlist's tab
//! was closed, each document's view in its editor and the left panel. The
//! next launch opens the same tabs, each as it was left; a deck whose file
//! has gone opens as the band that says where the project expected it.

use std::collections::HashSet;
use std::path::Path;

use rspice_app_runs::workbench::slots::runs::RunsState;
use rspice_app_state::workbench::app_state::model::Model;
use serde::{Deserialize, Serialize};

use super::{CompareSide, NetlistDocumentState, NetlistRoot, NetlistTab};
use crate::diagnostics::{LogSeverity, LogSource};
use crate::state::{DeckId, NetlistDocumentId};
use crate::workbench::MessageCatalog;
use crate::workbench::documents::netlist_tabs::RunTarget;
use crate::workbench::state::WorkspaceDocumentId;
use crate::workbench::text_editor::virtual_text_editor::EditorView;

/// The left panel's two sections and the split between them, as the reader
/// left them: kept with the project's session.
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct NetlistPanelLayout {
    /// The Netlists list is closed to its header.
    #[serde(default)]
    pub list_closed: bool,
    /// The outline is closed to its header.
    #[serde(default)]
    pub outline_closed: bool,
    /// The share of the panel's height the list takes over the outline,
    /// once the reader moved the split; until then the list is as tall as
    /// its rows, up to two fifths of the panel.
    #[serde(default)]
    pub list_share: Option<f32>,
}

/// The Netlist workspace as a session keeps it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetlistSession {
    /// The project's decks open in the workspace, in the order of their
    /// tabs, those that could not be read among them.
    decks: Vec<DeckId>,
    /// The files open beside each deck, by the deck and the path it reads
    /// them by.
    deck_includes: Vec<(DeckId, String)>,
    /// The reader closed the generated netlist's tab.
    generated_closed: bool,
    /// The files open beside the generated netlist, by the name it reads
    /// them by.
    generated_includes: Vec<String>,
    /// The run input open, by run and point.
    run_input: Option<(u64, Option<usize>)>,
    /// The two sides of the comparison open.
    comparison: Option<(CompareSide, CompareSide)>,
    /// The tab in front, once the page has put one there.
    front: Option<NetlistTab>,
    /// The tabs closing the comparison and closing the run input bring back.
    comparison_return: NetlistTab,
    run_input_return: NetlistTab,
    /// The deck Run runs, when Run does not run the plan.
    run_deck: Option<DeckId>,
    /// Each open document's view in its editor.
    views: Vec<(NetlistTab, EditorView)>,
    /// The left panel's sections and the split between them.
    panel: NetlistPanelLayout,
    /// How many of `decks`, in tab order, the reopening has taken up: each
    /// deck is reopened once, so a tab the reader closes while the decks
    /// after it are read stays closed.
    #[serde(skip)]
    reopened: usize,
}

impl NetlistSession {
    /// The workspace as `netlist` shows it, with the include tabs in
    /// `open_documents`; `generated` names the generated netlist the
    /// workspace holds, whose includes are kept. A session not yet shown
    /// since it was restored is kept as it was restored.
    #[must_use]
    pub fn of(
        netlist: &NetlistDocumentState,
        open_documents: &HashSet<WorkspaceDocumentId>,
        generated: Option<NetlistDocumentId>,
    ) -> Self {
        if let Some(pending) = &netlist.pending_session {
            return Self {
                reopened: 0,
                ..pending.clone()
            };
        }
        let mut decks = netlist.decks.iter().map(|deck| deck.id).collect::<Vec<_>>();
        for id in netlist
            .unreadable_decks
            .iter()
            .copied()
            .chain(netlist.reading_decks.iter().map(|reading| reading.id))
        {
            if !decks.contains(&id) {
                decks.push(id);
            }
        }
        let includes_of = |owner: Option<NetlistDocumentId>| {
            let mut paths = open_documents
                .iter()
                .filter_map(|document| match document {
                    WorkspaceDocumentId::NetlistDependency {
                        root,
                        logical_identity,
                    } if owner == Some(*root) => Some(logical_identity.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            paths.sort();
            paths
        };
        let deck_includes = netlist
            .decks
            .iter()
            .flat_map(|deck| {
                let tab = crate::workbench::documents::deck_files::deck_tab_id(deck.id);
                includes_of(Some(tab))
                    .into_iter()
                    .map(move |path| (deck.id, path))
            })
            .collect();
        let mut session = Self {
            decks,
            deck_includes,
            generated_closed: netlist.generated_closed,
            generated_includes: includes_of(generated),
            run_input: netlist.open_run_input,
            comparison: netlist.comparison_sides.clone(),
            front: netlist
                .active_document_initialized
                .then(|| netlist.front.clone()),
            comparison_return: netlist.comparison_return.clone(),
            run_input_return: netlist.run_input_return.clone(),
            run_deck: match netlist.run_target() {
                RunTarget::Deck(deck) => Some(deck),
                RunTarget::Plan => None,
            },
            views: Vec::new(),
            panel: netlist.panel,
            reopened: 0,
        };
        // The views of the documents drawn since launch, then those of the
        // documents still to be drawn as the last launch left them.
        for (tab, view) in netlist.editor_views.iter().chain(&netlist.restore_views) {
            if session.keeps(tab) && !session.views.iter().any(|(kept, _)| kept == tab) {
                session.views.push((tab.clone(), view.clone()));
            }
        }
        session
    }

    /// Whether `tab` is open, as this session has the workspace.
    fn keeps(&self, tab: &NetlistTab) -> bool {
        match tab {
            NetlistTab::Generated => true,
            NetlistTab::Deck(deck) => self.decks.contains(deck),
            NetlistTab::Include {
                deck: Some(deck),
                path,
            } => self
                .deck_includes
                .iter()
                .any(|(holder, kept)| holder == deck && kept == path),
            NetlistTab::Include { deck: None, path } => self.generated_includes.contains(path),
            NetlistTab::RunInput { run, point } => self.run_input == Some((*run, *point)),
            // A comparison is a list of lines: there is no editor to keep.
            NetlistTab::Compare { .. } => false,
        }
    }

    /// The view the session keeps of `tab`, for a test to read.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn view(&self, tab: &NetlistTab) -> Option<&EditorView> {
        self.views
            .iter()
            .find_map(|(kept, view)| (kept == tab).then_some(view))
    }

    /// The tab in front, for a test to read.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn front(&self) -> Option<&NetlistTab> {
        self.front.as_ref()
    }
}

/// Hold `session` for the Netlist page to reopen the next time it prepares.
pub fn restore(netlist: &mut NetlistDocumentState, session: NetlistSession) {
    // The panel is as it was left from the first frame; the tabs wait for
    // the page.
    netlist.panel = session.panel;
    let tabs = NetlistSession {
        panel: NetlistPanelLayout::default(),
        ..session.clone()
    };
    netlist.pending_session = (tabs != NetlistSession::default()).then_some(session);
}

/// Whether a restored session waits for the page to reopen its decks: the
/// page then opens those rather than the project's first.
#[must_use]
pub fn restores_a_deck(netlist: &NetlistDocumentState) -> bool {
    netlist
        .pending_session
        .as_ref()
        .is_some_and(|session| !session.decks.is_empty())
}

/// Reopen the session the page was restored with, once: its deck and the
/// files open beside it and beside the generated netlist, its run input and
/// its comparison, with its tab in front and each document's view handed to
/// its editor. What can no longer be opened is said on the log, and the
/// rest still opens. A deck read away from the frame is read first: the
/// rest reopens over it on the frame its read lands in.
pub fn reopen(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    messages: MessageCatalog,
) {
    let Some(mut session) = netlist.pending_session.take() else {
        return;
    };
    // A deck the reader opened since the launch, before the page was shown,
    // is the reader's choice: it stays in front, and the last launch's tabs
    // give way to it. So is a deck the reader opened from the list while
    // the last launch's were read.
    let chosen = |id: DeckId| !session.decks.contains(&id);
    if netlist.decks.iter().any(|open| chosen(open.id))
        || netlist
            .reading_decks
            .iter()
            .any(|reading| chosen(reading.id))
    {
        return;
    }
    let mut refusals = Vec::new();
    // Each deck is read once, in its tab's order, before the includes reopen
    // over it; a deck read away from the frame holds the rest until it
    // lands, or until the reader closes its tab.
    if let Some(&last) = session
        .reopened
        .checked_sub(1)
        .and_then(|at| session.decks.get(at))
        && !landed(model, netlist, open_documents, runs, last, messages)
    {
        netlist.pending_session = Some(session);
        return;
    }
    // A deck the reader took out of the project while the decks before it
    // were being read was removed on purpose, so nothing is said of it.
    let first = session.reopened == 0;
    while let Some(&deck) = session.decks.get(session.reopened) {
        session.reopened += 1;
        let listed = model
            .workspace
            .content
            .decks
            .iter()
            .any(|listed| listed.id == deck);
        if !first && !listed {
            continue;
        }
        if !reopen_deck(model, netlist, open_documents, runs, deck, messages) {
            netlist.pending_session = Some(session);
            return;
        }
    }
    for (deck, path) in &session.deck_includes {
        if !netlist.decks.contains(*deck) {
            continue;
        }
        if let Err(refusal) = crate::workbench::documents::deck_files::show_include(
            model,
            netlist,
            open_documents,
            *deck,
            Path::new(path),
            messages,
        ) {
            refusals.push(refusal);
        }
    }
    // One read away from the frame says on the log what these say there.
    for read in &mut netlist.reading_includes {
        read.quietly();
    }
    for path in &session.generated_includes {
        if let Err(refusal) = super::open_netlist_dependency_from_root_in(
            model,
            netlist,
            open_documents,
            NetlistRoot::Generated,
            path,
            messages,
        ) {
            refusals.push(refusal);
        }
    }
    match session.run_input {
        Some((run, Some(point))) => {
            super::comparison::open_executed_deck_in(model, netlist, run, point);
        }
        Some((run, None)) => {
            super::comparison::show_manual_run_input_in(model, netlist, runs, run);
        }
        None => {}
    }
    if let Some((left, right)) = session.comparison
        && let Err(refusal) = super::compare(model, netlist, runs, left, right, messages)
    {
        refusals.push(refusal);
    }
    if let Some(front) = &session.front {
        bring_to_front(model, netlist, open_documents, runs, front, messages);
    }
    // The deck is the open one, or the one whose file is missing, which
    // stands on its tab as it would and which Run names.
    let deck = |id: DeckId| netlist.decks.contains(id) || netlist.unreadable_decks.contains(&id);
    netlist.run_target = match session.run_deck {
        Some(run) if deck(run) => RunTarget::Deck(run),
        _ => RunTarget::Plan,
    };
    netlist.generated_closed = session.generated_closed;
    netlist.comparison_return = session.comparison_return;
    netlist.run_input_return = session.run_input_return;
    netlist.restore_views = session.views;
    for refusal in refusals {
        model.record(LogSeverity::Warning, LogSource::Netlist, refusal);
    }
}

/// Reopen the restored session's deck `deck`: whether it is read, open or
/// not readable, or still being read away from the frame. Why it could not
/// be opened is said on the log.
fn reopen_deck(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    deck: DeckId,
    messages: MessageCatalog,
) -> bool {
    use crate::workbench::documents::deck_files;

    if netlist.decks.contains(deck) || netlist.unreadable_decks.contains(&deck) {
        return true;
    }
    if !being_read(netlist, deck)
        && let Err(refusal) =
            deck_files::restore_deck(model, netlist, open_documents, runs, deck, messages)
    {
        model.record(LogSeverity::Error, LogSource::Netlist, refusal);
    }
    landed(model, netlist, open_documents, runs, deck, messages)
}

/// Take in a deck read that has landed, saying on the log what it came to:
/// whether the restored session's deck `deck` is no longer being read.
fn landed(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    deck: DeckId,
    messages: MessageCatalog,
) -> bool {
    use crate::workbench::documents::deck_files;

    match deck_files::land_deck_read(model, netlist, open_documents, runs, false, messages) {
        Some(Ok(said)) => {
            model.record(LogSeverity::Info, LogSource::Netlist, said);
        }
        Some(Err(refusal)) => {
            model.record(LogSeverity::Error, LogSource::Netlist, refusal);
        }
        None => {}
    }
    !being_read(netlist, deck)
}

/// Whether the deck `deck` is being read away from the frame.
fn being_read(netlist: &NetlistDocumentState, deck: DeckId) -> bool {
    netlist
        .reading_decks
        .iter()
        .any(|reading| reading.id == deck)
}

/// Put `tab` in front as its own route does, when it opened.
fn bring_to_front(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    tab: &NetlistTab,
    messages: MessageCatalog,
) {
    match tab {
        NetlistTab::Generated => {
            if !super::open_generated_primary_in(model, netlist) {
                netlist.set_front(NetlistTab::Generated);
            }
        }
        NetlistTab::Deck(id) => {
            crate::workbench::documents::deck_files::show_deck(model, netlist, *id);
        }
        NetlistTab::Include {
            deck: Some(id),
            path,
        } => {
            let _ = crate::workbench::documents::deck_files::show_include(
                model,
                netlist,
                open_documents,
                *id,
                Path::new(path),
                messages,
            );
        }
        NetlistTab::Include { deck: None, path } => {
            let _ = super::open_netlist_dependency_from_root_in(
                model,
                netlist,
                open_documents,
                NetlistRoot::Generated,
                path,
                messages,
            );
        }
        NetlistTab::RunInput { run, point } => match point {
            Some(point) => {
                super::comparison::open_executed_deck_in(model, netlist, *run, *point);
            }
            None => {
                super::comparison::show_manual_run_input_in(model, netlist, runs, *run);
            }
        },
        NetlistTab::Compare { .. } => {
            super::comparison::open_netlist_comparison(model, netlist);
        }
    }
    netlist.active_document_initialized = true;
}

/// Hand the editor `editor_id` the view the last launch left `tab` in, the
/// first time it draws `tab`.
pub(super) fn hand_back_view(
    ctx: &egui::Context,
    netlist: &mut NetlistDocumentState,
    tab: &NetlistTab,
    editor_id: egui::Id,
) {
    if let Some(index) = netlist
        .restore_views
        .iter()
        .position(|(kept, _)| kept == tab)
    {
        let (_, view) = netlist.restore_views.swap_remove(index);
        crate::workbench::text_editor::virtual_text_editor::queue_view(ctx, editor_id, view);
    }
}

/// Keep `view` as the view the editor shows of `tab`.
pub(super) fn keep_view(netlist: &mut NetlistDocumentState, tab: &NetlistTab, view: EditorView) {
    match netlist
        .editor_views
        .iter_mut()
        .find(|(kept, _)| kept == tab)
    {
        Some((_, kept)) => *kept = view,
        None => netlist.editor_views.push((tab.clone(), view)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::code::tests::harness;
    use crate::workbench::documents::deck_files::OpenDeck;

    /// A deck opened after the launch and before the Netlist page was shown
    /// stays open in front: the session the launch restored gives way.
    #[test]
    fn a_deck_opened_since_the_launch_outranks_the_restored_one() {
        let mut harness = harness();
        let opened = OpenDeck::in_memory("C:/p/new.cir", "new\n.end\n");
        let opened_id = opened.id;
        harness.state.netlist.decks.put(opened);
        let restored = DeckId::new();
        restore(
            &mut harness.state.netlist,
            NetlistSession {
                decks: vec![restored],
                front: Some(NetlistTab::Deck(restored)),
                ..NetlistSession::default()
            },
        );

        reopen(
            &mut harness.model,
            &mut harness.state.netlist,
            &mut harness.state.netlist_open_documents,
            &mut harness.runs,
            MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
        );

        assert_eq!(
            harness.state.netlist.decks.first().map(|deck| deck.id),
            Some(opened_id)
        );
        assert_ne!(harness.state.netlist.front, NetlistTab::Deck(restored));
        assert!(harness.state.netlist.pending_session.is_none());
    }
}
