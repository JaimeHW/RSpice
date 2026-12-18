//! The document bar's Netlist tabs: the generated and owned netlists with
//! their open includes, the comparison and the run's deck; which of them is
//! active; and their activation.

use std::collections::HashSet;

use crate::workbench::MessageCatalog;
use crate::workbench::documents::netlist_document::{
    CompareSide, NetlistDocumentState, NetlistRoot, NetlistTab,
};
use crate::workbench::state::WorkspaceDocumentId;
use rspice_app_runs::workbench::slots::runs::RunsState;
use rspice_app_state::workbench::app_state::model::Model;

use crate::workbench::state::workbench_session::WorkspaceDocument;

/// What the Netlist tabs read: the model, the netlist editor's documents,
/// the includes the reader opened and the message catalogue.
#[derive(Clone, Copy)]
pub struct NetlistTabsReads<'a> {
    pub(crate) model: &'a Model,
    pub(crate) netlist: &'a NetlistDocumentState,
    pub(crate) open_documents: &'a HashSet<WorkspaceDocumentId>,
    pub(crate) messages: MessageCatalog,
}

/// The Netlist page's tabs, in order: the generated netlist and the Added
/// lines (pinned while there is a design to netlist, and the generated
/// netlist alone while it is in front with nothing generated beside a deck's
/// tab, which is the way back to the deck), each include of the generated
/// netlist the reader opened, the deck and its open includes (or the deck
/// whose file is missing, alone), the open comparison and the open run
/// input.
pub fn netlist_workspace_documents(reads: NetlistTabsReads<'_>) -> Vec<WorkspaceDocument> {
    let NetlistTabsReads {
        model,
        netlist,
        open_documents,
        messages,
    } = reads;
    let mut documents = Vec::new();
    if nothing_generated_in_front(model, netlist) {
        documents.push(WorkspaceDocument {
            id: WorkspaceDocumentId::NetlistGenerated(nothing_generated_tab_id()),
            library: None,
            name: messages.text(crate::workbench::MessageId::CodeGeneratedNetlist),
            kind: None,
            dirty: false,
        });
    }
    if let Some(generated) = model.netlist_artifacts.generated_document.as_ref() {
        documents.push(WorkspaceDocument {
            id: WorkspaceDocumentId::NetlistGenerated(generated.id()),
            library: None,
            name: messages.text(crate::workbench::MessageId::CodeGeneratedNetlist),
            kind: None,
            dirty: false,
        });
        documents.push(WorkspaceDocument {
            id: WorkspaceDocumentId::NetlistAddedLines,
            library: None,
            name: messages.text(crate::workbench::MessageId::NetlistAddedLinesDocument),
            kind: None,
            dirty: false,
        });
        documents.extend(generated.dependencies().iter().filter_map(|dependency| {
            dependency.source()?;
            let id = WorkspaceDocumentId::NetlistDependency {
                root: generated.id(),
                logical_identity: dependency.locator().logical_identity().to_owned(),
            };
            if !open_documents.contains(&id) {
                return None;
            }
            Some(WorkspaceDocument {
                id,
                library: None,
                name: messages.format(
                    crate::workbench::MessageId::NetlistGeneratedInclude,
                    &[("name", dependency.locator().display_name())],
                ),
                kind: None,
                dirty: false,
            })
        }));
    }

    if let Some(deck) = netlist
        .open_deck
        .as_ref()
        .filter(|_| !netlist.deck_tab_closed)
    {
        let root = deck.tab_id();
        documents.push(WorkspaceDocument {
            id: WorkspaceDocumentId::NetlistOwned(root),
            library: None,
            name: deck_file_label(&deck.root, messages),
            kind: None,
            dirty: deck.root.dirty,
        });
        documents.extend(deck.includes.iter().filter_map(|file| {
            let id = WorkspaceDocumentId::NetlistDependency {
                root,
                logical_identity: file.key(),
            };
            open_documents.contains(&id).then(|| WorkspaceDocument {
                id,
                library: None,
                name: deck_file_label(file, messages),
                kind: None,
                dirty: file.dirty,
            })
        }));
    } else if let Some(missing) =
        crate::workbench::documents::deck_files::missing_deck(model, netlist)
            .filter(|_| !netlist.deck_tab_closed)
    {
        // A deck whose file is missing keeps its tab, which stands in its
        // missing state until the file is found or the deck removed.
        documents.push(WorkspaceDocument {
            id: WorkspaceDocumentId::NetlistOwned(
                crate::workbench::documents::deck_files::deck_tab_id(missing.id),
            ),
            library: None,
            name: missing.name,
            kind: None,
            dirty: false,
        });
    } else if let Some((id, name)) =
        crate::workbench::documents::deck_files::deck_being_read(model, netlist)
            .filter(|_| !netlist.deck_tab_closed)
    {
        // A deck being read has its tab at once, which says it is reading
        // until its text is there.
        documents.push(WorkspaceDocument {
            id: WorkspaceDocumentId::NetlistOwned(
                crate::workbench::documents::deck_files::deck_tab_id(id),
            ),
            library: None,
            name,
            kind: None,
            dirty: false,
        });
    }

    if let Some((left, right)) = netlist.comparison_sides {
        documents.push(WorkspaceDocument {
            id: WorkspaceDocumentId::NetlistComparison,
            library: None,
            name: comparison_label(model, netlist, messages, left, right),
            kind: None,
            dirty: false,
        });
    }
    if let Some((run, point)) = netlist.open_run_input {
        documents.push(WorkspaceDocument {
            id: WorkspaceDocumentId::NetlistRunInput { run, point },
            library: None,
            name: run_input_label(model, messages, run, point),
            kind: None,
            dirty: false,
        });
    }
    if documents.is_empty() {
        documents.push(deck_document(model));
    }
    documents
}

/// A deck file's tab label: its name, marked when the file was deleted on
/// disk, as VS Code marks it: "amp.cir (deleted)".
fn deck_file_label(
    file: &crate::workbench::documents::deck_files::OpenFile,
    messages: MessageCatalog,
) -> String {
    let name = file.name();
    if file.deleted {
        messages.format(
            crate::workbench::MessageId::NetlistTabDeleted,
            &[("name", &name)],
        )
    } else {
        name
    }
}

/// A comparison's tab label, its two sides: "amp_tb.cir on disk vs
/// amp_tb.cir", "Run 12 input vs amp_tb.cir", "Previous build vs Generated
/// netlist".
fn comparison_label(
    model: &Model,
    netlist: &NetlistDocumentState,
    messages: MessageCatalog,
    left: CompareSide,
    right: CompareSide,
) -> String {
    use crate::workbench::MessageId;
    messages.format(
        MessageId::NetlistComparisonDocument,
        &[
            ("left", &compare_side_name(model, netlist, messages, left)),
            ("right", &compare_side_name(model, netlist, messages, right)),
        ],
    )
}

/// One side of a comparison by name, as its tab and the inspector name it:
/// "amp_tb.cir on disk", "Run 12 input", "Previous build".
pub fn compare_side_name(
    model: &Model,
    netlist: &NetlistDocumentState,
    messages: MessageCatalog,
    side: CompareSide,
) -> String {
    use crate::workbench::MessageId;
    let deck_name = |id: crate::state::DeckId| {
        netlist
            .open_deck
            .as_ref()
            .filter(|deck| deck.id == id)
            .map(|deck| deck.root.name())
            .or_else(|| {
                model
                    .workspace
                    .content
                    .decks
                    .iter()
                    .find(|deck| deck.id == id)
                    .map(crate::state::ProjectDeck::name)
            })
            .unwrap_or_default()
    };
    // A comparison of one of the deck's includes with its file names the
    // include, not the deck that reads it.
    let file_name = |id: crate::state::DeckId| {
        netlist
            .comparison_include
            .as_deref()
            .and_then(|key| {
                netlist
                    .open_deck
                    .as_ref()
                    .filter(|deck| deck.id == id)?
                    .include(key)
            })
            .map_or_else(|| deck_name(id), |file| file.name())
    };
    match side {
        CompareSide::Generated => messages.text(MessageId::CodeGeneratedNetlist),
        CompareSide::PreviousGenerated(_) => messages.text(MessageId::NetlistComparePreviousBuild),
        CompareSide::Deck(id) => file_name(id),
        CompareSide::DiskFile(id) => {
            messages.format(MessageId::NetlistCompareOnDisk, &[("name", &file_name(id))])
        }
        CompareSide::RunInput(run) => messages.format(
            MessageId::NetlistRunSnapshotDocument,
            &[("id", &run.to_string())],
        ),
    }
}

/// A run input's tab label: "Run 12 input" for the deck a manual run read
/// or a run of one point, "Run 12 · point 3/9" for one point of several.
fn run_input_label(
    model: &Model,
    messages: MessageCatalog,
    run: u64,
    point: Option<usize>,
) -> String {
    let id = run.to_string();
    let count = model
        .simulation
        .retained
        .executed_decks
        .get(run)
        .map_or(0, |deck| deck.points.len());
    match point {
        Some(point) if count > 1 => messages.format(
            crate::workbench::MessageId::NetlistRunInputPointDocument,
            &[
                ("id", &id),
                ("point", &(point + 1).to_string()),
                ("count", &count.to_string()),
            ],
        ),
        _ => messages.format(
            crate::workbench::MessageId::NetlistRunSnapshotDocument,
            &[("id", &id)],
        ),
    }
}

/// Whether the generated netlist, with nothing generated, is in front with
/// a deck's tab beside it, so it has a tab of its own and the deck's tab is
/// the way back.
fn nothing_generated_in_front(model: &Model, netlist: &NetlistDocumentState) -> bool {
    model.netlist_artifacts.generated_document.is_none()
        && netlist.front == NetlistTab::Generated
        && !netlist.deck_tab_closed
        && (netlist.open_deck.is_some()
            || netlist.reading_deck.is_some()
            || crate::workbench::documents::deck_files::missing_deck(model, netlist).is_some())
}

/// The identity of the generated netlist's tab while nothing is generated:
/// fixed, and never one a generated netlist is given, which is random.
fn nothing_generated_tab_id() -> crate::state::NetlistDocumentId {
    crate::state::NetlistDocumentId::try_from_uuid(uuid::Uuid::from_u128(
        0x0000_0000_0000_8000_8000_0000_0000_0001,
    ))
    .unwrap_or_default()
}

/// The deck's own tab, when the Netlist workspace has no other document to
/// list.
fn deck_document(model: &Model) -> WorkspaceDocument {
    WorkspaceDocument {
        id: WorkspaceDocumentId::NetlistSource,
        library: None,
        name: crate::workbench::documents::source_editing::active_document_label(&model.workspace),
        kind: None,
        dirty: model.workspace.content.decks_dirty,
    }
}

pub fn active_netlist_document_id(
    model: &Model,
    netlist: &NetlistDocumentState,
) -> Option<WorkspaceDocumentId> {
    let generated = || {
        model
            .netlist_artifacts
            .generated_document
            .as_ref()
            .map(|document| document.id())
    };
    let deck = |id: crate::state::DeckId| {
        netlist
            .open_deck
            .as_ref()
            .filter(|deck| deck.id == id)
            .map(|deck| deck.tab_id())
            .or_else(|| {
                (netlist.open_deck.is_none()
                    && (netlist.unreadable_deck == Some(id)
                        || netlist
                            .reading_deck
                            .as_ref()
                            .is_some_and(|reading| reading.id == id)))
                .then(|| crate::workbench::documents::deck_files::deck_tab_id(id))
            })
    };
    Some(match &netlist.front {
        NetlistTab::Generated if nothing_generated_in_front(model, netlist) => {
            WorkspaceDocumentId::NetlistGenerated(nothing_generated_tab_id())
        }
        NetlistTab::Generated => WorkspaceDocumentId::NetlistGenerated(generated()?),
        NetlistTab::AddedLines => WorkspaceDocumentId::NetlistAddedLines,
        NetlistTab::Deck(id) => WorkspaceDocumentId::NetlistOwned(deck(*id)?),
        NetlistTab::Include { deck: root, path } => WorkspaceDocumentId::NetlistDependency {
            root: match root {
                Some(id) => deck(*id)?,
                None => generated()?,
            },
            logical_identity: path.clone(),
        },
        NetlistTab::RunInput { run, point } => WorkspaceDocumentId::NetlistRunInput {
            run: *run,
            point: *point,
        },
        NetlistTab::Compare { .. } => WorkspaceDocumentId::NetlistComparison,
    })
}

/// Show the generated netlist, when it is the one this tab names, or the
/// page that says why there is none on the tab it stands on.
pub fn activate_generated_netlist(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    document_id: &crate::state::NetlistDocumentId,
) -> bool {
    if *document_id == nothing_generated_tab_id()
        && model.netlist_artifacts.generated_document.is_none()
    {
        crate::workbench::documents::netlist_document::front_generated(model, netlist);
        return true;
    }
    let available = model
        .netlist_artifacts
        .generated_document
        .as_ref()
        .is_some_and(|document| document.id() == *document_id);
    available
        && ((netlist.front.shows_generated() && netlist.front.include().is_none())
            || crate::workbench::documents::netlist_document::open_generated_primary_in(
                model, netlist,
            ))
}

/// Show the open deck, or the deck whose file is missing in its missing
/// state, when it is the one this tab names.
pub fn activate_owned_netlist(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    document_id: &crate::state::NetlistDocumentId,
) -> bool {
    use crate::workbench::documents::deck_files;
    if let Some(deck) = netlist.open_deck.as_ref() {
        return deck.tab_id() == *document_id && deck_files::show_deck(model, netlist);
    }
    if netlist
        .reading_deck
        .as_ref()
        .is_some_and(|reading| deck_files::deck_tab_id(reading.id) == *document_id)
    {
        return deck_files::show_deck_being_read(netlist);
    }
    netlist
        .unreadable_deck
        .filter(|id| deck_files::deck_tab_id(*id) == *document_id)
        .is_some_and(|id| deck_files::show_missing_deck(model, netlist, id))
}

/// Show an include of the generated netlist or of the open deck, as a tab
/// the reader opened, leaving the manual run's edited lines behind.
pub fn activate_netlist_dependency(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    runs: &mut RunsState,
    root: &crate::state::NetlistDocumentId,
    logical_identity: &str,
    messages: crate::workbench::MessageCatalog,
) -> bool {
    let root_kind = if model
        .netlist_artifacts
        .generated_document
        .as_ref()
        .is_some_and(|document| document.id() == *root)
    {
        Some(NetlistRoot::Generated)
    } else if !netlist.deck_tab_closed
        && netlist
            .open_deck
            .as_ref()
            .is_some_and(|deck| deck.tab_id() == *root)
    {
        Some(NetlistRoot::Deck)
    } else {
        None
    };
    root_kind.is_some_and(|root_kind| {
        crate::workbench::documents::netlist_document::open_netlist_dependency_from_root_in(
            model,
            netlist,
            open_documents,
            runs,
            root_kind,
            logical_identity,
            messages,
        )
        .is_ok()
    })
}

/// Show the generated netlist's comparison.
pub fn activate_netlist_comparison(model: &mut Model, netlist: &mut NetlistDocumentState) -> bool {
    crate::workbench::documents::netlist_document::open_netlist_comparison(model, netlist)
}

/// Show the Added lines of the plan's root design.
pub fn activate_added_lines(model: &mut Model, netlist: &mut NetlistDocumentState) -> bool {
    crate::workbench::documents::netlist_document::show_added_lines(model, netlist)
}

/// Show the input run `run` executed, for `point` of it or, with no point,
/// the deck a manual run read.
pub fn activate_netlist_run_input(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    runs: &RunsState,
    run: u64,
    point: Option<usize>,
) -> bool {
    match point {
        Some(point) => crate::workbench::documents::netlist_document::open_executed_deck_in(
            model, netlist, runs, run, point,
        ),
        None => crate::workbench::documents::netlist_document::open_run_deck_snapshot_in(
            model, netlist, runs,
        ),
    }
}

/// Close the deck's tab and its includes' tabs, and put the generated
/// netlist in front when the deck or one of its includes was: the plan is
/// what Run runs again. The deck stays open, with any edit not yet saved,
/// until it is shown again.
pub fn close_netlist_deck(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
) {
    let Some(deck) = netlist.open_deck.as_ref() else {
        // The missing deck's tab closes as an open deck's does; the deck
        // stays in the project, missing. A deck being read is read on, and
        // opens with its tab closed.
        if netlist.unreadable_deck.is_some() || netlist.reading_deck.is_some() {
            netlist.deck_tab_closed = true;
            netlist.run_the_plan();
            if matches!(netlist.front, NetlistTab::Deck(_))
                && !crate::workbench::documents::netlist_document::open_generated_primary_in(
                    model, netlist,
                )
            {
                netlist.front = NetlistTab::Generated;
            }
        }
        return;
    };
    let root = deck.tab_id();
    open_documents.retain(|tab| {
        !matches!(tab, WorkspaceDocumentId::NetlistDependency { root: of, .. } if *of == root)
    });
    netlist.deck_tab_closed = true;
    netlist.run_the_plan();
    if matches!(
        netlist.front,
        NetlistTab::Deck(_) | NetlistTab::Include { deck: Some(_), .. }
    ) {
        crate::workbench::documents::netlist_document::open_generated_primary_in(model, netlist);
    }
}

/// Close the run input's tab, and leave it when it is in front.
pub fn close_netlist_run_input(model: &mut Model, netlist: &mut NetlistDocumentState) {
    if !crate::workbench::documents::netlist_document::close_run_deck_snapshot(model, netlist) {
        netlist.open_run_input = None;
        netlist.executed_deck_view = None;
    }
}

/// Close the comparison's tab, and leave it when it is in front.
pub fn close_netlist_comparison(model: &mut Model, netlist: &mut NetlistDocumentState) {
    if netlist.front.is_comparison() {
        crate::workbench::documents::netlist_document::close_revision_comparison(model, netlist);
    } else {
        netlist.generated_diff_source.clear();
        netlist.comparison_sides = None;
        netlist.comparison_include = None;
    }
}

/// Close an include tab: the reader no longer has it open. The tab's
/// document stays in its root's source closure.
pub fn close_netlist_dependency(
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    document: &WorkspaceDocumentId,
) {
    open_documents.remove(document);
}
