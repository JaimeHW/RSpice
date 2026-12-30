//! Read-only comparisons for the netlist editor, and a run's input.
//!
//! A comparison is a view of two texts: the deck against its file on disk,
//! against the last run's input or against the generated netlist, and the
//! generated netlist against its previous build. Each shows the line diff
//! from one to the other on the comparison tab, which nobody edits, and
//! remembers the tab to go back to.

// Through the parent rather than `crate::workbench`: the module's edge onto
// `app_state` is being retired, and a submodule of it does not need its own.
use super::{CompareSide, Model, NetlistDocumentState, NetlistTab, RunInFront};
use crate::workbench::state::WorkbenchSession;
use crate::workbench::{MessageCatalog, MessageId};
use diff_lines::file_line;
pub use diff_lines::{DiffLine, diff_line_counts, diff_lines};
use rspice_app_runs::workbench::slots::runs::RunsState;

mod diff_lines;

/// Reopen the already-materialized comparison document. Creating a new
/// comparison remains an explicit revision workflow; a tab switch is only a
/// presentation transition.
pub fn open_netlist_comparison(model: &mut Model, netlist: &mut NetlistDocumentState) -> bool {
    let Some((left, right)) = netlist.comparison_sides.clone() else {
        return false;
    };
    netlist.set_front(NetlistTab::Compare { left, right });
    netlist.set_front(netlist.front.root());
    netlist.active_document_initialized = true;
    model
        .simulation
        .source
        .netlist_content
        .set(netlist.generated_diff_source.clone());
    netlist.close_completion();
    netlist.next_revision(&model.simulation.source.netlist_content);
    model.invalidate_source_evidence();
    true
}

/// Compare the generated netlist's build `index` builds back with the
/// generated netlist now.
pub fn compare_generated_revision(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    runs: &RunsState,
    index: usize,
    messages: MessageCatalog,
) -> Result<(), String> {
    compare(
        model,
        netlist,
        runs,
        CompareSide::PreviousGenerated(index),
        CompareSide::Generated,
        messages,
    )
}

/// Put the comparison of `left` with `right` in front: the line diff from
/// `left`'s text to `right`'s, on the comparison tab. Why there is nothing
/// to compare, when one side has no text.
pub fn compare(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    runs: &RunsState,
    left: CompareSide,
    right: CompareSide,
    messages: MessageCatalog,
) -> Result<(), String> {
    let (before, before_label) = side_text(model, netlist, runs, &left, messages)?;
    let (after, after_label) = side_text(model, netlist, runs, &right, messages)?;
    // The version of the file shown here is the one Keep mine writes over.
    #[cfg(not(target_arch = "wasm32"))]
    if let CompareSide::SourceOnDisk { path, .. } = &left {
        model
            .workspace
            .content
            .project_sources
            .note_disk_text(path, Some(crate::state::source_text_digest(&before)));
    }
    let diff = unified_diff(&before, &after, &before_label, &after_label);
    let files = included_files(netlist, runs, &left, &right, messages);
    let mut told = if diff.is_empty() {
        format!(
            "--- {before_label}\n+++ {after_label}\n {}\n",
            messages.text(MessageId::NetlistComparisonNoChanges)
        )
    } else {
        diff
    };
    // Once changes of another file follow the deck's, each file is named.
    if diff_lines(&files).any(|(_, line)| matches!(line, DiffLine::File(_)))
        && let (CompareSide::Deck(deck), _) | (_, CompareSide::Deck(deck)) = (&left, &right)
        && let Some(deck) = netlist.decks.get(*deck)
    {
        told.insert_str(0, &file_line(&deck.root.name()));
    }
    told.push_str(&files);
    netlist.generated_diff_source = told;
    // Closing the view goes back to the tab it was opened from; a view
    // opened over a run's input goes back to the tab that input was opened
    // over, as the input is no one's working text.
    if netlist.front.is_run_input() {
        netlist.comparison_return = netlist.run_input_return.clone();
    } else if !netlist.front.is_comparison() {
        netlist.comparison_return = netlist.front.clone();
    }
    put_comparison_in_front(netlist, left, right);
    netlist.active_document_initialized = true;
    model
        .simulation
        .source
        .netlist_content
        .set(netlist.generated_diff_source.clone());
    netlist.requested_line = None;
    netlist.cursor_line = 0;
    netlist.next_revision(&model.simulation.source.netlist_content);
    netlist.close_completion();
    model.invalidate_source_evidence();
    Ok(())
}

/// The line diff from `before` to `after`, under the names of the two.
/// Nothing when they are the same.
fn unified_diff(before: &str, after: &str, before_label: &str, after_label: &str) -> String {
    similar::TextDiff::from_lines(before, after)
        .unified_diff()
        .context_radius(3)
        .header(before_label, after_label)
        .to_string()
}

/// The files a deck includes, after its own text in a comparison of the
/// deck with its last run's input: each as the run read it against what it
/// is now, under its name, or that nothing in it changed. Nothing for any
/// other comparison.
fn included_files(
    netlist: &NetlistDocumentState,
    runs: &RunsState,
    left: &CompareSide,
    right: &CompareSide,
    messages: MessageCatalog,
) -> String {
    let (run, deck, run_first) = match (left, right) {
        (CompareSide::RunInput(run), CompareSide::Deck(deck)) => (*run, *deck, true),
        (CompareSide::Deck(deck), CompareSide::RunInput(run)) => (*run, *deck, false),
        _ => return String::new(),
    };
    let Some(last) = runs.manual_run.of_run(run) else {
        return String::new();
    };
    let mut told = String::new();
    for read in last.includes.iter() {
        let name = read.path.file_name().map_or_else(
            || read.path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let now = super::includes_now(netlist, deck)
            .find(|(path, _)| super::super::deck_files::same_file_path(path, &read.path))
            .map(|(_, text)| text);
        let words = match now {
            None => MessageId::NetlistComparisonFileNotRead,
            Some(now) => {
                let as_run = messages.format(
                    MessageId::NetlistComparisonFileInRun,
                    &[("name", &name), ("id", &run.to_string())],
                );
                // Line breaks are no part of what a file says.
                let (ran, now) = (one_line_break(&read.text), one_line_break(now));
                let diff = if run_first {
                    unified_diff(&ran, &now, &as_run, &name)
                } else {
                    unified_diff(&now, &ran, &name, &as_run)
                };
                if !diff.is_empty() {
                    told.push_str(&file_line(&name));
                    told.push_str(&diff);
                    continue;
                }
                MessageId::NetlistComparisonFileUnchanged
            }
        };
        told.push_str(&format!(
            " {}\n",
            messages.format(words, &[("name", &name)])
        ));
    }
    told
}

/// `text` with every line ended by one line feed.
fn one_line_break(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains("\r\n") {
        text.replace("\r\n", "\n").into()
    } else {
        text.into()
    }
}

/// The text of one side of a comparison and the words its header names it
/// by, or why it has none.
fn side_text(
    model: &Model,
    netlist: &NetlistDocumentState,
    runs: &RunsState,
    side: &CompareSide,
    messages: MessageCatalog,
) -> Result<(String, String), String> {
    let open_deck = |id: &crate::state::DeckId| {
        netlist
            .decks
            .get(*id)
            .ok_or_else(|| messages.text(MessageId::NetlistDeckClosed))
    };
    let source = |id: &crate::state::ProjectSourceId| {
        model
            .workspace
            .content
            .project_sources
            .get_bundle(*id)
            .ok_or_else(|| messages.text(MessageId::SourceRemoved))
    };
    match side {
        CompareSide::Generated => model
            .netlist_artifacts
            .generated_document
            .as_ref()
            .map(|_| {
                (
                    model.netlist_artifacts.generated_source.clone(),
                    messages.text(MessageId::CodeGeneratedNetlist),
                )
            })
            .ok_or_else(|| messages.text(MessageId::NetlistCompareNoGenerated)),
        CompareSide::PreviousGenerated(index) => netlist
            .generated_history
            .get(*index)
            .map(|previous| {
                (
                    previous.source().to_owned(),
                    messages.text(MessageId::NetlistComparePreviousBuild),
                )
            })
            .ok_or_else(|| messages.text(MessageId::NetlistPreviousBuildGone)),
        CompareSide::Deck(id) => {
            let deck = open_deck(id)?;
            Ok((deck.root.text.as_str().to_owned(), deck.root.name()))
        }
        CompareSide::DiskFile(id) => {
            let deck = open_deck(id)?;
            Ok((
                disk_text(deck, messages)?,
                messages.format(
                    MessageId::NetlistCompareOnDisk,
                    &[("name", &deck.root.name())],
                ),
            ))
        }
        CompareSide::RunInput(run) => Ok((
            match &netlist.manual_run_input {
                Some((held, text)) if held == run => text.as_str().to_owned(),
                _ => run_input_text(model, runs, *run, messages)?,
            },
            messages.format(
                MessageId::NetlistRunSnapshotDocument,
                &[("id", &run.to_string())],
            ),
        )),
        CompareSide::Source { id, path } => source(id)?
            .file_content(path)
            .map(|text| (text.to_owned(), source_file_name(path)))
            .ok_or_else(|| messages.text(MessageId::SourceRemoved)),
        CompareSide::SourceOnDisk { id, path } => {
            let name = source_file_name(path);
            let file = source(id)?.disk_path(path).ok_or_else(|| {
                messages.format(MessageId::NetlistDeckKeptInProject, &[("name", &name)])
            })?;
            let bytes = std::fs::read(&file).map_err(|error| {
                messages.format(
                    MessageId::NetlistFileUnreadable,
                    &[("name", &name), ("error", &error.to_string())],
                )
            })?;
            Ok((
                String::from_utf8_lossy(&bytes).into_owned(),
                messages.format(MessageId::NetlistCompareOnDisk, &[("name", &name)]),
            ))
        }
    }
}

/// The name of the source file at the logical path `path`, without its
/// folders.
#[must_use]
pub fn source_file_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_owned()
}

/// The text of the open deck's file as it is on disk now.
#[cfg(not(target_arch = "wasm32"))]
fn disk_text(
    deck: &super::super::deck_files::OpenDeck,
    messages: MessageCatalog,
) -> Result<String, String> {
    if deck.is_stored() {
        return Err(messages.format(
            MessageId::NetlistDeckKeptInProject,
            &[("name", &deck.root.name())],
        ));
    }
    let bytes = std::fs::read(&deck.root.path).map_err(|error| {
        messages.format(
            MessageId::NetlistFileUnreadable,
            &[("name", &deck.root.name()), ("error", &error.to_string())],
        )
    })?;
    Ok(
        super::super::deck_files::OpenFile::from_bytes(deck.root.path.clone(), &bytes, messages)?
            .text
            .into_string(),
    )
}

/// A deck in the browser is kept in the project, with no file to read.
#[cfg(target_arch = "wasm32")]
fn disk_text(
    deck: &super::super::deck_files::OpenDeck,
    messages: MessageCatalog,
) -> Result<String, String> {
    Err(messages.format(
        MessageId::NetlistDeckKeptInProject,
        &[("name", &deck.root.name())],
    ))
}

/// The input run `run` read: the text a deck's last run read, or the one
/// point a run of one point read.
fn run_input_text(
    model: &Model,
    runs: &RunsState,
    run: u64,
    messages: MessageCatalog,
) -> Result<String, String> {
    if let Some(last) = runs.manual_run.of_run(run) {
        return Ok(last.text.as_str().to_owned());
    }
    let deck = model
        .simulation
        .retained
        .executed_decks
        .get(run)
        .ok_or_else(|| {
            messages.format(MessageId::NetlistRunInputGone, &[("run", &run.to_string())])
        })?;
    match deck.points.as_slice() {
        [point] => Ok(point.deck.text().into_owned()),
        _ => Err(messages.format(
            MessageId::NetlistRunInputPoints,
            &[
                ("run", &run.to_string()),
                ("count", &deck.points.len().to_string()),
            ],
        )),
    }
}

/// Put the tab a read-only view was opened from back in front: the deck or
/// the generated netlist.
///
/// The deck is the open deck's text, not the document that was on screen:
/// leaving a view must never overwrite an edit the engineer has not saved
/// yet.
fn return_to_working_deck(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    root: &NetlistTab,
) {
    let deck = match root.root() {
        NetlistTab::Deck(id) => netlist
            .decks
            .get(id)
            .map(|deck| (deck.id, deck.root.text.clone())),
        _ => None,
    };
    match (root.root(), deck) {
        (NetlistTab::Deck(id), Some((open, source))) if id == open => {
            netlist.set_front(NetlistTab::Deck(id));
            model.simulation.source.netlist_content = source;
        }
        _ => {
            netlist.set_front(NetlistTab::Generated);
            model
                .simulation
                .source
                .netlist_content
                .set(model.netlist_artifacts.generated_source.clone());
        }
    }
    netlist.active_document_initialized = true;
    netlist.close_completion();
    netlist.next_revision(&model.simulation.source.netlist_content);
    model.invalidate_source_evidence();
}

pub fn close_revision_comparison(model: &mut Model, netlist: &mut NetlistDocumentState) -> bool {
    let root = netlist.comparison_return.clone();
    return_to_working_deck(model, netlist, &root);
    netlist.generated_diff_source.clear();
    netlist.comparison_sides = None;
    netlist.comparison_include = None;
    true
}

/// Put the comparison of `left` to `right` in front, as the comparison tab.
fn put_comparison_in_front(
    netlist: &mut NetlistDocumentState,
    left: CompareSide,
    right: CompareSide,
) {
    netlist.comparison_sides = Some((left.clone(), right.clone()));
    netlist.comparison_include = None;
    netlist.set_front(NetlistTab::Compare { left, right });
}

/// The synthetic filename the run input in front is filed under. It is an
/// identifier, not translated copy, and it names the run so two inputs of
/// different runs can never be mistaken for one document.
#[must_use]
pub fn run_input_artifact_name(netlist: &NetlistDocumentState) -> String {
    let run = netlist.open_run_input.map_or(0, |(run, _)| run);
    format!("run-{run}.sp")
}

/// Bring the input of manual run `run` to the front on its tab: the text the
/// tab holds, which that run read though later runs have run since, else the
/// text its deck's last run read. Whether either is held. The text is the
/// sealed source the dispatch captured, not a re-derivation from the live
/// editor, so what this shows is what the engine read. It writes the model
/// and the netlist editor's state, and reads the runs.
pub fn show_manual_run_input_in(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    runs: &RunsState,
    run: u64,
) -> bool {
    if netlist
        .manual_run_input
        .as_ref()
        .is_none_or(|(held, _)| *held != run)
    {
        let Some(last) = runs.manual_run.of_run(run) else {
            return false;
        };
        netlist.manual_run_input = Some((run, last.text.clone()));
    }
    netlist.executed_deck_view = None;
    project_run_snapshot_in(model, netlist);
    true
}

/// Open the source one point of a completed run was actually handed.
///
/// Any run, not only a manual one: the deck a corner point solved is the only
/// artifact that settles what that point solved, and every run seals one. The
/// text comes out of the session's executed-deck archive, so a run whose deck
/// this session no longer holds cannot be opened — and says so by refusing,
/// rather than by opening the working deck, which is a different document.
///
/// Read-only is a property of the tab, not of this route: the editor never
/// makes a run input editable and no save action accepts one.
///
/// The deck is checked against its run's receipt here, once, and the verdict
/// travels with the selection. Opening is the only moment the answer can
/// change, because both of its inputs are sealed. It writes the model and the
/// netlist editor's state.
pub fn open_executed_deck_in(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    run_id: u64,
    point: usize,
) -> bool {
    let Some(deck) = model.simulation.retained.executed_decks.get(run_id) else {
        return false;
    };
    let point = point.min(deck.points.len().saturating_sub(1));
    let Some(verification) =
        crate::workbench::documents::netlist_document::ExecutedDeckVerification::of(
            model, run_id, point,
        )
    else {
        return false;
    };
    netlist.executed_deck_view = Some(
        crate::workbench::documents::netlist_document::ExecutedDeckSelection {
            run_id,
            point,
            verification,
        },
    );
    project_run_snapshot_in(model, netlist);
    true
}

/// Open one point's executed deck and put the reader in front of it.
///
/// Callers ask this from the Verify workspace's corners row, from a run's
/// receipt in the inspector, and from the Netlist page's own run strip, and
/// all of them are somewhere else when they ask — so the workspace change
/// belongs here rather than at each call site, where one of them would
/// eventually forget it.
///
/// # What a row elsewhere needs to offer this
///
/// Two things, and nothing more. The **run sequence** — `SimulationRun::id`,
/// not [`crate::product::RunId`] — because that is what the executed-deck
/// archive is keyed on; a surface holding a stable run identity resolves it
/// through the run it already has in hand. And the **point index**, which is a
/// position in [`crate::state::ExecutedDeck::points`]; `0` is the run's first
/// dispatched task and an index past the end resolves back into range rather
/// than opening nothing.
///
/// Whether to offer the route at all is
/// `state.simulation.executed_decks.get(sequence)`: `None` means this project
/// holds no deck for that run, and the row should say so rather than offer a
/// control that refuses. The same lookup gives `points.len()`, which is how
/// many tasks a row can step through.
///
/// This returns `false` in exactly that case, so a caller that offers the
/// route unconditionally still cannot open a deck that is not held.
pub fn reveal_executed_deck(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    workbench: &mut WorkbenchSession,
    run_id: u64,
    point: usize,
) -> bool {
    if !open_executed_deck_in(model, netlist, run_id, point) {
        return false;
    }
    workbench.activate(crate::workbench::state::Workspace::Netlist);
    true
}

/// Projects whatever the run-snapshot document is currently bound to, over
/// the model and the netlist editor's state.
fn project_run_snapshot_in(model: &mut Model, netlist: &mut NetlistDocumentState) {
    if !netlist.front.is_run_input() {
        netlist.run_input_return = netlist.front.clone();
    }
    let source = super::run_snapshot_source_in(model, netlist);
    let (run, point) = match netlist.executed_deck_view {
        Some(selection) => (selection.run_id, Some(selection.point)),
        None => (
            netlist.manual_run_input.as_ref().map_or(0, |(run, _)| *run),
            None,
        ),
    };
    netlist.set_front(NetlistTab::RunInput { run, point });
    netlist.open_run_input = Some((run, point));
    netlist.active_document_initialized = true;
    model.simulation.source.netlist_content.set(source);
    netlist.requested_line = None;
    netlist.cursor_line = 0;
    netlist.close_completion();
    netlist.next_revision(&model.simulation.source.netlist_content);
    model.invalidate_source_evidence();
}

/// Leave the run snapshot for the working deck it was opened from.
pub fn close_run_deck_snapshot(model: &mut Model, netlist: &mut NetlistDocumentState) -> bool {
    if !netlist.front.is_run_input() {
        return false;
    }
    netlist.executed_deck_view = None;
    netlist.manual_run_input = None;
    netlist.open_run_input = None;
    let root = netlist.run_input_return.clone();
    return_to_working_deck(model, netlist, &root);
    true
}

/// Compare the input of the run the tab in front belongs to with the deck or
/// generated netlist the input was opened over, else with the deck in front.
/// It writes the model and the netlist editor's state, and reads the runs.
pub fn compare_run_deck_snapshot_in(
    model: &mut Model,
    netlist: &mut NetlistDocumentState,
    runs: &RunsState,
    messages: MessageCatalog,
) -> Result<(), String> {
    if netlist.executed_deck_view.is_some() {
        // Not a refusal to be worked around: an executed deck is the source a
        // point was handed after expansion, corner materialization and
        // per-point overrides. Diffing it against the deck somebody is editing
        // would report every one of those as an edit.
        return Err(messages.text(MessageId::NetlistPointInputNotCompared));
    }
    let run_id = match super::run_in_front(netlist, runs) {
        Some(RunInFront::Input(run)) => run,
        Some(RunInFront::Deck(last)) => last.run,
        Some(RunInFront::Running(_)) | None => {
            return Err(messages.text(MessageId::NetlistNoRunToCompare));
        }
    };
    // The deck or generated netlist the run input was opened over, else the
    // one in front.
    let working = if netlist.front.is_run_input() {
        netlist.run_input_return.root()
    } else {
        netlist.front.root()
    };
    let right = match working {
        NetlistTab::Deck(id) => CompareSide::Deck(id),
        _ => CompareSide::Generated,
    };
    compare(
        model,
        netlist,
        runs,
        CompareSide::RunInput(run_id),
        right,
        messages,
    )
}
