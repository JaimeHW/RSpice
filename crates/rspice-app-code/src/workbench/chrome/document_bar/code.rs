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

use crate::workbench::state::workbench_session::{DocumentStanding, WorkspaceDocument};

/// What the Netlist tabs read: the model, the netlist editor's documents,
/// the includes the reader opened, whether the Generated netlist is being
/// built and the message catalogue.
#[derive(Clone, Copy)]
pub struct NetlistTabsReads<'a> {
    pub(crate) model: &'a Model,
    pub(crate) netlist: &'a NetlistDocumentState,
    pub(crate) open_documents: &'a HashSet<WorkspaceDocumentId>,
    pub(crate) building: bool,
    pub(crate) messages: MessageCatalog,
}

/// Whether what the project holds lists the Generated netlist: its test's
/// design has parts, or the project lists no decks, and its page says the
/// design has nothing in it yet. Which tabs are open never changes it.
#[must_use]
pub fn generated_in_project(model: &Model) -> bool {
    let nothing_to_netlist = matches!(
        model.netlist_artifacts.generation_refusal,
        Some(crate::state::GenerationRefusal::NothingToNetlist { .. })
    );
    !nothing_to_netlist || model.workspace.content.decks.is_empty()
}

/// Whether the Generated netlist has a row in the Netlists list: whenever
/// the project lists it, and while its tab is open, so a tab is never
/// without its row.
#[must_use]
pub fn generated_listed(model: &Model, netlist: &NetlistDocumentState) -> bool {
    generated_in_project(model) || !netlist.generated_closed
}

/// Close the Generated netlist's tab where the project does not list it, a
/// deck project whose design is empty, once another tab is in front: it
/// stays open only while it is in front, as Show in netlist puts it. The
/// page does this as it prepares.
pub fn close_unlisted_generated(model: &Model, netlist: &mut NetlistDocumentState) {
    if !netlist.generated_closed
        && netlist.front != NetlistTab::Generated
        && !generated_in_project(model)
    {
        netlist.generated_closed = true;
    }
}

/// The Netlist page's tabs, in order: the Generated netlist (with one id
/// whether or not anything is built, while its tab is open), each include of the
/// generated netlist the reader opened, the deck and its open includes (or
/// the deck whose file is missing, or the deck being read, alone), the open
/// comparison and the open run input.
pub fn netlist_workspace_documents(reads: NetlistTabsReads<'_>) -> Vec<WorkspaceDocument> {
    let NetlistTabsReads {
        model,
        netlist,
        open_documents,
        building,
        messages,
    } = reads;
    let mut documents = Vec::new();
    if !netlist.generated_closed {
        documents.push(WorkspaceDocument {
            id: WorkspaceDocumentId::NetlistGenerated(
                crate::workbench::surfaces::netlist::generation::generated_netlist_id(),
            ),
            library: None,
            name: messages.text(crate::workbench::MessageId::CodeGeneratedNetlist),
            kind: None,
            dirty: false,
            standing: crate::workbench::surfaces::netlist::generated_standing(
                model, building, messages,
            ),
        });
    }
    if let Some(generated) = model.netlist_artifacts.generated_document.as_ref() {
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
                standing: DocumentStanding::Current,
            })
        }));
    }

    // Two decks of one name are told apart by their folders, on their tabs
    // as in the list.
    let hints = crate::workbench::documents::deck_files::deck_folder_hints(model);
    let named = |id, name: String| match hints.iter().find(|(deck, _)| *deck == id) {
        Some((_, folder)) => messages.format(
            crate::workbench::MessageId::NetlistTabNameInFolder,
            &[("name", &name), ("folder", folder)],
        ),
        None => name,
    };
    for deck in &netlist.decks {
        let root = deck.tab_id();
        documents.push(WorkspaceDocument {
            id: WorkspaceDocumentId::NetlistOwned(root),
            library: None,
            name: deck_file_label(&deck.root, named(deck.id, deck.root.name()), messages),
            kind: None,
            dirty: deck.root.dirty,
            standing: DocumentStanding::Current,
        });
        documents.extend(netlist.decks.includes_of(deck.id).filter_map(|file| {
            let id = WorkspaceDocumentId::NetlistDependency {
                root,
                logical_identity: file.key(),
            };
            open_documents.contains(&id).then(|| WorkspaceDocument {
                id,
                library: None,
                name: deck_file_label(file, file.name(), messages),
                kind: None,
                dirty: file.dirty,
                standing: DocumentStanding::Current,
            })
        }));
        // An include being read has its tab at once, as a deck has.
        documents.extend(
            netlist
                .reading_includes
                .iter()
                .filter(|reading| {
                    reading.deck == deck.id && open_documents.contains(&reading.tab())
                })
                .map(|reading| WorkspaceDocument {
                    id: reading.tab(),
                    library: None,
                    name: reading.name(),
                    kind: None,
                    dirty: false,
                    standing: DocumentStanding::Current,
                }),
        );
    }
    // A deck being read has its tab at once, which says it is reading until
    // its text is there.
    for (id, name) in crate::workbench::documents::deck_files::decks_being_read(model, netlist) {
        documents.push(WorkspaceDocument {
            id: WorkspaceDocumentId::NetlistOwned(
                crate::workbench::documents::deck_files::deck_tab_id(id),
            ),
            library: None,
            name: named(id, name),
            kind: None,
            dirty: false,
            standing: DocumentStanding::Current,
        });
    }
    // A deck whose file is missing keeps its tab, which stands in its
    // missing state until the file is found or the deck removed.
    for missing in crate::workbench::documents::deck_files::missing_decks(model, netlist) {
        documents.push(WorkspaceDocument {
            id: WorkspaceDocumentId::NetlistOwned(
                crate::workbench::documents::deck_files::deck_tab_id(missing.id),
            ),
            library: None,
            name: named(missing.id, missing.name),
            kind: None,
            dirty: false,
            standing: DocumentStanding::Current,
        });
    }

    if let Some((left, right)) = &netlist.comparison_sides {
        documents.push(WorkspaceDocument {
            id: WorkspaceDocumentId::NetlistComparison,
            library: None,
            name: comparison_label(model, netlist, messages, left, right),
            kind: None,
            dirty: false,
            standing: DocumentStanding::Current,
        });
    }
    if let Some((run, point)) = netlist.open_run_input {
        documents.push(WorkspaceDocument {
            id: WorkspaceDocumentId::NetlistRunInput { run, point },
            library: None,
            name: run_input_label(model, messages, run, point),
            kind: None,
            dirty: false,
            standing: DocumentStanding::Current,
        });
    }
    documents
}

/// A deck file's tab label: its name, marked when the file was deleted on
/// disk, as VS Code marks it: "amp.cir (deleted)".
fn deck_file_label(
    file: &crate::workbench::documents::deck_files::OpenFile,
    name: String,
    messages: MessageCatalog,
) -> String {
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
    left: &CompareSide,
    right: &CompareSide,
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

/// The comparison open now, by the name its tab has.
pub(crate) fn comparison_name(
    model: &Model,
    netlist: &NetlistDocumentState,
    messages: MessageCatalog,
) -> String {
    netlist
        .comparison_sides
        .as_ref()
        .map(|(left, right)| comparison_label(model, netlist, messages, left, right))
        .unwrap_or_default()
}

/// One side of a comparison by name, as its tab and the inspector name it:
/// "amp_tb.cir on disk", "Run 12 input", "Previous build".
pub fn compare_side_name(
    model: &Model,
    netlist: &NetlistDocumentState,
    messages: MessageCatalog,
    side: &CompareSide,
) -> String {
    use crate::workbench::MessageId;
    let deck_name = |id: crate::state::DeckId| {
        netlist
            .decks
            .get(id)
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
            .and_then(|key| netlist.decks.include(id, key))
            .map_or_else(|| deck_name(id), |file| file.name())
    };
    match side {
        CompareSide::Generated => messages.text(MessageId::CodeGeneratedNetlist),
        CompareSide::PreviousGenerated(_) => messages.text(MessageId::NetlistComparePreviousBuild),
        CompareSide::Deck(id) => file_name(*id),
        CompareSide::DiskFile(id) => messages.format(
            MessageId::NetlistCompareOnDisk,
            &[("name", &file_name(*id))],
        ),
        CompareSide::Source { path, .. } => {
            crate::workbench::documents::netlist_document::source_file_name(path)
        }
        CompareSide::SourceOnDisk { path, .. } => messages.format(
            MessageId::NetlistCompareOnDisk,
            &[(
                "name",
                &crate::workbench::documents::netlist_document::source_file_name(path),
            )],
        ),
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

pub fn active_netlist_document_id(
    model: &Model,
    netlist: &NetlistDocumentState,
) -> Option<WorkspaceDocumentId> {
    if netlist.shows_nothing() {
        return None;
    }
    let generated = || {
        model
            .netlist_artifacts
            .generated_document
            .as_ref()
            .map(|document| document.id())
    };
    let deck = |id: crate::state::DeckId| {
        netlist.decks.get(id).map(|deck| deck.tab_id()).or_else(|| {
            (netlist.unreadable_decks.contains(&id)
                || netlist.reading_decks.iter().any(|reading| reading.id == id))
            .then(|| crate::workbench::documents::deck_files::deck_tab_id(id))
        })
    };
    Some(match &netlist.front {
        NetlistTab::Generated => WorkspaceDocumentId::NetlistGenerated(
            crate::workbench::surfaces::netlist::generation::generated_netlist_id(),
        ),

        NetlistTab::Deck(id) => WorkspaceDocumentId::NetlistOwned(deck(*id)?),
        NetlistTab::Include { deck: root, path } => WorkspaceDocumentId::NetlistDependency {
            // The one tab of an include file is the one it shows with,
            // whichever deck it is read in the context of.
            root: match root {
                Some(id) => deck(netlist.decks.holder(*id, path).unwrap_or(*id))?,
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

/// Show the Generated netlist, when it is the one this tab names: its deck,
/// or the page that says why there is none.
pub fn activate_generated_netlist(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    document_id: &crate::state::NetlistDocumentId,
) -> bool {
    if *document_id != crate::workbench::surfaces::netlist::generation::generated_netlist_id() {
        return false;
    }
    if model.netlist_artifacts.generated_document.is_none() {
        crate::workbench::documents::netlist_document::front_generated(model, netlist);
        return true;
    }
    (netlist.front.shows_generated() && netlist.front.include().is_none())
        || crate::workbench::documents::netlist_document::open_generated_primary_in(model, netlist)
}

/// Show the open deck, or the deck whose file is missing in its missing
/// state, when it is the one this tab names.
pub fn activate_owned_netlist(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    document_id: &crate::state::NetlistDocumentId,
) -> bool {
    use crate::workbench::documents::deck_files;
    let Some(id) = netlist_deck_of_tab(netlist, document_id) else {
        return false;
    };
    deck_files::show_deck(model, netlist, id)
        || deck_files::show_deck_being_read(netlist, id)
        || deck_files::show_missing_deck(model, netlist, id)
}

/// The deck whose tab is `document_id`: open, being read, or missing.
#[must_use]
pub fn netlist_deck_of_tab(
    netlist: &NetlistDocumentState,
    document_id: &crate::state::NetlistDocumentId,
) -> Option<crate::state::DeckId> {
    use crate::workbench::documents::deck_files::deck_tab_id;
    netlist
        .decks
        .iter()
        .map(|deck| deck.id)
        .chain(netlist.reading_decks.iter().map(|reading| reading.id))
        .chain(netlist.unreadable_decks.iter().copied())
        .find(|id| deck_tab_id(*id) == *document_id)
}

/// Show an include of the generated netlist or of the open deck, as a tab
/// the reader opened.
pub fn activate_netlist_dependency(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    root: &crate::state::NetlistDocumentId,
    logical_identity: &str,
    messages: crate::workbench::MessageCatalog,
) -> bool {
    let generated = model
        .netlist_artifacts
        .generated_document
        .as_ref()
        .is_some_and(|document| document.id() == *root);
    if !generated {
        let deck = netlist
            .decks
            .iter()
            .find(|deck| deck.tab_id() == *root)
            .map(|deck| deck.id);
        return deck.is_some_and(|holder| {
            let deck = netlist
                .decks
                .tab_reader(holder, logical_identity, netlist.front_deck_id());
            crate::workbench::documents::deck_files::show_include(
                model,
                netlist,
                open_documents,
                deck,
                std::path::Path::new(logical_identity),
                messages,
            )
            .is_ok()
        });
    }
    crate::workbench::documents::netlist_document::open_netlist_dependency_from_root_in(
        model,
        netlist,
        open_documents,
        NetlistRoot::Generated,
        logical_identity,
        messages,
    )
    .is_ok()
}

/// Show the generated netlist's comparison.
pub fn activate_netlist_comparison(model: &mut Model, netlist: &mut NetlistDocumentState) -> bool {
    crate::workbench::documents::netlist_document::open_netlist_comparison(model, netlist)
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
            model, netlist, run, point,
        ),
        None => crate::workbench::documents::netlist_document::show_manual_run_input_in(
            model, netlist, runs, run,
        ),
    }
}

/// Close the deck tab `document_id`: an open deck closes with its include
/// tabs, keeping an include another open deck reads; a deck being read is
/// read no further; a missing deck's tab goes, the deck staying in the
/// project. The tab beside it comes to the front when it was in front.
pub fn close_netlist_deck(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    document_id: &crate::state::NetlistDocumentId,
) {
    if let Some(id) = netlist_deck_of_tab(netlist, document_id) {
        crate::workbench::documents::deck_files::close_deck_tab(model, netlist, open_documents, id);
    }
}

/// Close the generated netlist's tab: it is listed no more until the
/// reader opens it again. With nothing else open the page stands empty.
pub fn close_netlist_generated(netlist: &mut NetlistDocumentState) {
    netlist.generated_closed = true;
}

/// Close the run input's tab, and leave it when it is in front for the tab
/// it was opened over: an include whose tab is still open, else the deck or
/// the generated netlist.
pub fn close_netlist_run_input(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    messages: MessageCatalog,
) {
    let over = netlist.run_input_return.clone();
    if crate::workbench::documents::netlist_document::close_run_deck_snapshot(model, netlist) {
        return_to_include(model, netlist, open_documents, &over, messages);
    } else {
        netlist.open_run_input = None;
        netlist.manual_run_input = None;
        netlist.executed_deck_view = None;
    }
}

/// Close the comparison's tab, and leave it when it is in front for the tab
/// it was opened over: an include whose tab is still open, else the deck or
/// the generated netlist.
pub fn close_netlist_comparison(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    messages: MessageCatalog,
) {
    if netlist.front.is_comparison() {
        let over = netlist.comparison_return.clone();
        crate::workbench::documents::netlist_document::close_revision_comparison(model, netlist);
        return_to_include(model, netlist, open_documents, &over, messages);
    } else {
        netlist.generated_diff_source.clear();
        netlist.comparison_sides = None;
        netlist.comparison_include = None;
    }
}

/// Bring the include `over` names back to the front, when it names one
/// whose tab is still open: a view opened over an include closes back to
/// it, as its tab would show it.
fn return_to_include(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    open_documents: &mut HashSet<WorkspaceDocumentId>,
    over: &NetlistTab,
    messages: MessageCatalog,
) {
    let NetlistTab::Include { deck, path } = over else {
        return;
    };
    let root = match deck {
        Some(id) => netlist
            .decks
            .get(netlist.decks.holder(*id, path).unwrap_or(*id))
            .map(|deck| deck.tab_id()),
        None => model
            .netlist_artifacts
            .generated_document
            .as_ref()
            .map(|document| document.id()),
    };
    let Some(root) = root else {
        return;
    };
    let tab = WorkspaceDocumentId::NetlistDependency {
        root,
        logical_identity: path.clone(),
    };
    if open_documents.contains(&tab) {
        activate_netlist_dependency(model, netlist, open_documents, &root, path, messages);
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
