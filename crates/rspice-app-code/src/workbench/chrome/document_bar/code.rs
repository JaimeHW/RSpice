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

/// The Netlist page's tabs, in order: the Generated netlist (pinned, with
/// one id whether or not anything is built, whenever the test's design has
/// parts, no deck has a tab or it is in front), each include of the
/// generated netlist the reader opened, the deck and its open includes (or
/// the deck whose file is missing, or the deck being read, alone), the open
/// comparison and the open run input.
pub fn netlist_workspace_documents(reads: NetlistTabsReads<'_>) -> Vec<WorkspaceDocument> {
    let NetlistTabsReads {
        model,
        netlist,
        open_documents,
        messages,
    } = reads;
    let mut documents = Vec::new();
    let deck_has_tab = !netlist.deck_tab_closed
        && (!netlist.decks.is_empty()
            || netlist.reading_deck.is_some()
            || crate::workbench::documents::deck_files::missing_deck(model, netlist).is_some());
    let nothing_to_netlist = matches!(
        model.netlist_artifacts.generation_refusal,
        Some(crate::state::GenerationRefusal::NothingToNetlist { .. })
    );
    if !nothing_to_netlist || !deck_has_tab || netlist.front == NetlistTab::Generated {
        documents.push(WorkspaceDocument {
            id: WorkspaceDocumentId::NetlistGenerated(
                crate::workbench::surfaces::netlist::generation::generated_netlist_id(),
            ),
            library: None,
            name: messages.text(crate::workbench::MessageId::CodeGeneratedNetlist),
            kind: None,
            dirty: false,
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
            })
        }));
    }

    if !netlist.decks.is_empty() {
        for deck in netlist.decks.iter().filter(|_| !netlist.deck_tab_closed) {
            let root = deck.tab_id();
            documents.push(WorkspaceDocument {
                id: WorkspaceDocumentId::NetlistOwned(root),
                library: None,
                name: deck_file_label(&deck.root, messages),
                kind: None,
                dirty: deck.root.dirty,
            });
            documents.extend(netlist.decks.includes_of(deck.id).filter_map(|file| {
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
        }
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
        netlist.decks.get(id).map(|deck| deck.tab_id()).or_else(|| {
            (netlist.decks.is_empty()
                && (netlist.unreadable_deck == Some(id)
                    || netlist
                        .reading_deck
                        .as_ref()
                        .is_some_and(|reading| reading.id == id)))
            .then(|| crate::workbench::documents::deck_files::deck_tab_id(id))
        })
    };
    Some(match &netlist.front {
        NetlistTab::Generated => WorkspaceDocumentId::NetlistGenerated(
            crate::workbench::surfaces::netlist::generation::generated_netlist_id(),
        ),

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
    if !netlist.decks.is_empty() {
        let named = netlist
            .decks
            .iter()
            .find(|deck| deck.tab_id() == *document_id)
            .map(|deck| deck.id);
        return named.is_some_and(|id| deck_files::show_deck(model, netlist, id));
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
            .map(|deck| deck.id)
            .filter(|_| !netlist.deck_tab_closed);
        return deck.is_some_and(|deck| {
            crate::workbench::documents::deck_files::show_include(
                model,
                netlist,
                open_documents,
                runs,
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
        runs,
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
    let Some(deck) = netlist.decks.first() else {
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
