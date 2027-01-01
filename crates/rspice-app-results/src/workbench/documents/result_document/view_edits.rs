//! The one writer of Results view state.
//!
//! Every change the Results workspace makes to a view, whether a reader's
//! edit, a captured viewport or the view following a new run, is one
//! transaction applied here. Nothing else in the workspace transacts a
//! visualization document, so what a view holds, and what undo can step
//! back, has exactly one way in.
//!
//! Each view keeps its own undo and redo. A step is a transaction that holds
//! at least one edit the reader made; moving the viewport or a cursor is
//! navigation, which zoom's own back and forward covers, and following a new
//! run is not the reader's edit, so neither is a step. A step holds only
//! what its edit changed, so undo grows with the edits made, not with the
//! size of the view times the steps.
//!
//! Renaming, duplicating and deleting a saved document are steps too, and so
//! is renaming a kept expression: the project's steps, kept beside the
//! views' own. Undo and Redo take whichever is latest: the shown view's step
//! or the project's.
//!
//! A transaction, or a step taken, moves the view's revision, which names
//! what it leaves behind, and not the workspace's stamp: whether the project
//! holds unsaved work reads the views by revision, so a tick of a hundred
//! thousand signals does not have the whole project captured again. A
//! transaction keeps a valid view valid and never renames it.

use std::collections::HashMap;

use crate::product::{ObjectRevision, ResultDocumentId};
use crate::results::visualization_document::{
    DocumentEdit, ViewStep, VisualizationDocument, VisualizationTransactionReceipt,
};
use crate::state::workspace::VisualizationDocumentPersistenceError;

use super::{ResultsParts, ResultsReads};

/// The undo and redo steps of every view the session has edited, and of
/// what the project keeps of Results: the saved documents renamed,
/// duplicated or deleted, and the kept expressions renamed.
#[derive(Debug, Clone, Default)]
pub(crate) struct ViewHistories {
    views: HashMap<ResultDocumentId, ViewHistory>,
    project: History<ProjectStep>,
    /// Counts the steps recorded and taken, so Undo and Redo take the
    /// latest of the shown view's steps and the project's.
    clock: u64,
}

impl ViewHistories {
    /// The stamp of a step recorded or taken now, later than every other.
    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }
}

/// Undo and redo stacks, each step stamped with when it was recorded or
/// last taken.
#[derive(Debug, Clone)]
struct History<T> {
    undo: Vec<(u64, T)>,
    redo: Vec<(u64, T)>,
}

impl<T> Default for History<T> {
    fn default() -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }
}

impl<T> History<T> {
    fn stack_mut(&mut self, direction: Step) -> &mut Vec<(u64, T)> {
        match direction {
            Step::Undo => &mut self.undo,
            Step::Redo => &mut self.redo,
        }
    }

    /// When the step `direction` takes next was recorded or last taken.
    fn latest(&self, direction: Step) -> Option<u64> {
        let stack = match direction {
            Step::Undo => &self.undo,
            Step::Redo => &self.redo,
        };
        stack.last().map(|(stamp, _)| *stamp)
    }
}

type ViewHistory = History<ViewStep>;

/// What taking a step of the project's does: each step taken leaves the
/// step that reverses it on the other stack.
#[derive(Debug, Clone)]
enum ProjectStep {
    /// Give the expression kept as `name` the name `to`.
    RenameKept { name: String, to: String },
    /// Give the document `document` the title `to`.
    Rename {
        document: ResultDocumentId,
        to: String,
    },
    /// Take the document `document` out of the project, then show `show`:
    /// the document a duplicate was made of.
    Remove {
        document: ResultDocumentId,
        show: Option<ResultDocumentId>,
    },
    /// Put `document` back at place `at` with its view's own steps and the
    /// time it last changed; taking it out again shows `then`.
    Insert {
        document: Box<VisualizationDocument>,
        at: usize,
        history: Option<ViewHistory>,
        changed_at: Option<u64>,
        then: Option<ResultDocumentId>,
    },
}

impl Step {
    const fn other(self) -> Self {
        match self {
            Self::Undo => Self::Redo,
            Self::Redo => Self::Undo,
        }
    }
}

/// Which way a history step goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Undo,
    Redo,
}

/// Why a history step was not taken: in the reader's words, and, when the
/// store refused the step, its own account, which only the Console line
/// carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StepRefused {
    pub(crate) said: String,
    pub(crate) cause: Option<String>,
}

impl StepRefused {
    /// The step `direction` that the store refused, for `cause`.
    fn by_store(direction: Step, cause: impl std::fmt::Display) -> Self {
        Self {
            said: match direction {
                Step::Undo => "This step can no longer be undone, so nothing changed.",
                Step::Redo => "This step can no longer be redone, so nothing changed.",
            }
            .to_owned(),
            cause: Some(cause.to_string()),
        }
    }
}

/// Whether an edit is one the reader made, as opposed to navigation or the
/// view following a run.
fn is_reader_edit(edit: &DocumentEdit) -> bool {
    !matches!(
        edit,
        DocumentEdit::SetAxisRange { .. }
            | DocumentEdit::MoveCursor { .. }
            | DocumentEdit::AddCursor { .. }
            | DocumentEdit::FollowRun { .. }
            | DocumentEdit::AddViewPanes { .. }
            | DocumentEdit::SetTracking(_)
    )
}

/// Whether an edit leaves what following a run reads as it stood: all but
/// those that change the view's tracking or the runs its panes read.
fn follows_alike(edit: &DocumentEdit) -> bool {
    !matches!(
        edit,
        DocumentEdit::FollowRun { .. }
            | DocumentEdit::AddViewPanes { .. }
            | DocumentEdit::SetTracking(_)
    )
}

/// Keep `document`, a new view, in the project: a run's working view, or a
/// document saved from one.
pub(crate) fn create(
    state: &mut ResultsParts<'_>,
    document: VisualizationDocument,
) -> Result<ResultDocumentId, VisualizationDocumentPersistenceError> {
    state
        .model
        .workspace
        .content
        .insert_visualization_document(document)
}

/// Forget the view `document_id` and its steps: a run's working view once
/// nothing can draw it again.
pub(crate) fn forget(state: &mut ResultsParts<'_>, document_id: ResultDocumentId) {
    state.results.working_view_plotting.forget(document_id);
    state
        .model
        .workspace
        .content
        .remove_visualization_document(document_id);
    state.results.view_edits.views.remove(&document_id);
}

/// Apply `edits` to the view `document_id` as one transaction at `revision`.
pub(crate) fn apply(
    state: &mut ResultsParts<'_>,
    document_id: ResultDocumentId,
    revision: ObjectRevision,
    edits: Vec<DocumentEdit>,
) -> Result<VisualizationTransactionReceipt, VisualizationDocumentPersistenceError> {
    settle(state, document_id);
    let followed = edits.iter().all(follows_alike)
        && super::working_view::following_holds(state.results_reads(), document_id);
    if !edits.iter().any(is_reader_edit) {
        let receipt = state
            .model
            .workspace
            .content
            .unstamped_mut()
            .transact_visualization_document(document_id, revision, edits)?;
        super::working_view::still_followed(state, followed, receipt.committed_revision);
        return Ok(receipt);
    }
    let (receipt, undo) = state
        .model
        .workspace
        .content
        .unstamped_mut()
        .transact_visualization_document_with_undo(document_id, revision, edits)?;
    super::working_view::still_followed(state, followed, receipt.committed_revision);
    let stamp = state.results.view_edits.tick();
    let history = state
        .results
        .view_edits
        .views
        .entry(document_id)
        .or_default();
    history.undo.push((stamp, undo));
    history.redo.clear();
    Ok(receipt)
}

/// Apply `edits` the view makes of itself, following its run (taking in
/// the signals a run plots, say): no step of the reader's to undo.
pub(crate) fn apply_following(
    state: &mut ResultsParts<'_>,
    document_id: ResultDocumentId,
    revision: ObjectRevision,
    edits: Vec<DocumentEdit>,
) -> Result<VisualizationTransactionReceipt, VisualizationDocumentPersistenceError> {
    settle(state, document_id);
    state
        .model
        .workspace
        .content
        .unstamped_mut()
        .transact_visualization_document(document_id, revision, edits)
}

/// Have `document_id` take in the traces being made for it first, so a
/// change of the view comes after the reader's change they belong to.
fn settle(state: &mut ResultsParts<'_>, document_id: ResultDocumentId) {
    super::working_view::keep_waiting(state);
    if state.results.working_view_plotting.view() == Some(document_id) {
        super::working_view::settle(state);
    }
}

/// Take one undo or redo step of the view `document_id`. A step addresses
/// the view, not the run it read: one taken before the view followed a
/// newer run is put back on the run shown now. A step the view can no
/// longer take is dropped and the reason returned.
pub(crate) fn step(
    state: &mut ResultsParts<'_>,
    document_id: ResultDocumentId,
    direction: Step,
) -> Result<(), StepRefused> {
    settle(state, document_id);
    let Some(revision) = state
        .model
        .workspace
        .content
        .visualization_document(document_id)
        .map(VisualizationDocument::revision)
    else {
        state.results.view_edits.views.remove(&document_id);
        return Err(StepRefused {
            said: "The result view is no longer in the project.".to_owned(),
            cause: None,
        });
    };
    let Some(history) = state.results.view_edits.views.get_mut(&document_id) else {
        return Ok(());
    };
    let Some((_, target)) = history.stack_mut(direction).pop() else {
        return Ok(());
    };
    // A step takes back or puts back the reader's own edits, which change
    // nothing following the run reads.
    let followed = super::working_view::following_holds(state.results_reads(), document_id);
    let reverse = match state
        .model
        .workspace
        .content
        .unstamped_mut()
        .take_visualization_document_step(document_id, revision, target)
    {
        Ok((receipt, reverse)) => {
            super::working_view::still_followed(state, followed, receipt.committed_revision);
            reverse
        }
        Err(error) => return Err(StepRefused::by_store(direction, error)),
    };
    let stamp = state.results.view_edits.tick();
    state
        .results
        .view_edits
        .views
        .entry(document_id)
        .or_default()
        .stack_mut(direction.other())
        .push((stamp, reverse));
    Ok(())
}

/// The view Ctrl+Z and Ctrl+Y step in Results: the one the workspace shows,
/// a saved document or the working view of the run it shows.
pub(crate) fn shown_view(state: ResultsReads<'_>) -> Option<ResultDocumentId> {
    super::document_edit::shown_view(state)
}

/// Whose step Undo or Redo takes next in Results.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NextStep {
    /// The shown view's own.
    View(ResultDocumentId),
    /// The project's: a saved document's rename, duplicate or delete, or a
    /// kept expression's rename.
    Project,
}

/// The step Undo or Redo takes next in Results: the latest of the shown
/// view's and the project's.
fn next_step(state: ResultsReads<'_>, direction: Step) -> Option<NextStep> {
    let histories = &state.results.view_edits;
    let shown = shown_view(state);
    // A change whose traces are still being made, or whose ticks wait for
    // the next frame, is the latest step, and leaves the view nothing to
    // redo.
    let plotting = &state.results.working_view_plotting;
    let making = shown.filter(|view| plotting.view() == Some(*view) || plotting.waits());
    if let (Some(view), Step::Undo) = (making, direction) {
        return Some(NextStep::View(view));
    }
    let view = shown.filter(|_| making.is_none()).and_then(|document_id| {
        histories
            .views
            .get(&document_id)
            .and_then(|history| history.latest(direction))
            .map(|stamp| (stamp, NextStep::View(document_id)))
    });
    let project = histories
        .project
        .latest(direction)
        .map(|stamp| (stamp, NextStep::Project));
    view.into_iter()
        .chain(project)
        .max_by_key(|(stamp, _)| *stamp)
        .map(|(_, next)| next)
}

/// Whether Undo or Redo in Results would take a step.
pub(crate) fn shown_view_can_step(state: ResultsReads<'_>, direction: Step) -> bool {
    next_step(state, direction).is_some()
}

/// Take one undo or redo step in Results, the shown view's or the
/// project's, saying in a notice why when it cannot.
pub(crate) fn step_shown_view(state: &mut ResultsParts<'_>, direction: Step) {
    // Ticks waiting for the next frame are the reader's latest change.
    super::working_view::keep_waiting(state);
    let outcome = match next_step(state.results_reads(), direction) {
        Some(NextStep::View(document_id)) => step(state, document_id, direction),
        Some(NextStep::Project) => step_project(state, direction),
        None => return,
    };
    if let Err(refused) = outcome {
        let title = match direction {
            Step::Undo => "Nothing undone",
            Step::Redo => "Nothing redone",
        };
        match refused.cause {
            Some(cause) => state.report_failure_with_cause(title, refused.said, &cause),
            None => state.report_failure(title, refused.said),
        }
    }
}

/// Note a step of the project's the reader took, as one Undo takes back.
fn record(state: &mut ResultsParts<'_>, reverse: ProjectStep) {
    let stamp = state.results.view_edits.tick();
    let project = &mut state.results.view_edits.project;
    project.undo.push((stamp, reverse));
    project.redo.clear();
}

/// Give the expression kept as `name` the name `typed`, a step Undo takes
/// back, and return the name it has now.
pub(crate) fn rename_kept_expression(
    state: &mut ResultsParts<'_>,
    name: &str,
    typed: &str,
) -> Result<String, String> {
    let given = rename_kept(state, name, typed)?;
    if given != name {
        record(
            state,
            ProjectStep::RenameKept {
                name: given.clone(),
                to: name.to_owned(),
            },
        );
    }
    Ok(given)
}

/// Keep the expression kept as `name` under the name `typed`, and read it by
/// that name in the calculator.
fn rename_kept(state: &mut ResultsParts<'_>, name: &str, typed: &str) -> Result<String, String> {
    let given = state.results.rename_kept_expression(name, typed)?;
    let simulation = &state.model.simulation;
    state.calculator.rename_kept(name, &given, simulation);
    Ok(given)
}

/// Give the saved document `document_id` the title `title`, a step Undo
/// takes back.
pub(crate) fn rename_document(
    state: &mut ResultsParts<'_>,
    document_id: ResultDocumentId,
    title: &str,
) -> Result<(), String> {
    let from = state
        .model
        .workspace
        .content
        .visualization_document(document_id)
        .ok_or_else(|| GONE.to_owned())?
        .title()
        .to_owned();
    state
        .model
        .workspace
        .content
        .rename_visualization_document(document_id, title)
        .map_err(|error| error.to_string())?;
    record(
        state,
        ProjectStep::Rename {
            document: document_id,
            to: from,
        },
    );
    Ok(())
}

/// Keep `copy`, a duplicate of the saved document `of`, in the project, a
/// step Undo takes back.
pub(crate) fn add_duplicate(
    state: &mut ResultsParts<'_>,
    copy: VisualizationDocument,
    of: ResultDocumentId,
) -> Result<ResultDocumentId, String> {
    let document = create(state, copy).map_err(|error| error.to_string())?;
    record(
        state,
        ProjectStep::Remove {
            document,
            show: Some(of),
        },
    );
    Ok(document)
}

/// Delete the saved document `document_id` and its view's steps, a step
/// Undo takes back: the document returns where it stood, with its steps.
pub(crate) fn delete_document(
    state: &mut ResultsParts<'_>,
    document_id: ResultDocumentId,
) -> Result<(), String> {
    let reverse = take_out(state, document_id, None)?;
    record(state, reverse);
    Ok(())
}

const GONE: &str = "The document is no longer in the project.";

/// Take the document `document_id` out of the project with its view's
/// steps, and return the step that puts both back; taking it out again
/// then shows `then`.
fn take_out(
    state: &mut ResultsParts<'_>,
    document_id: ResultDocumentId,
    then: Option<ResultDocumentId>,
) -> Result<ProjectStep, String> {
    let content = &mut state.model.workspace.content;
    let at = content
        .visualization_documents
        .iter()
        .position(|document| document.id() == document_id)
        .ok_or_else(|| GONE.to_owned())?;
    let document = Box::new(content.visualization_documents[at].clone());
    let changed_at = content.visualization_document_changed_at(document_id);
    content.remove_visualization_document(document_id);
    let history = state.results.view_edits.views.remove(&document_id);
    Ok(ProjectStep::Insert {
        document,
        at,
        history,
        changed_at,
        then,
    })
}

/// Take the project's next step in `direction`, leave the step that
/// reverses it on the other stack, and show the document it leaves in
/// front. A step that can no longer be taken is dropped and the reason
/// returned.
fn step_project(state: &mut ResultsParts<'_>, direction: Step) -> Result<(), StepRefused> {
    let Some((_, next)) = state.results.view_edits.project.stack_mut(direction).pop() else {
        return Ok(());
    };
    let (reverse, show) =
        take_project_step(state, next).map_err(|error| StepRefused::by_store(direction, error))?;
    let stamp = state.results.view_edits.tick();
    state
        .results
        .view_edits
        .project
        .stack_mut(direction.other())
        .push((stamp, reverse));
    if let Some(document_id) = show {
        crate::workbench::chrome::document_bar::results::show_visualization_document(
            state,
            &document_id,
        );
    }
    Ok(())
}

/// Do what `step` says, and return the step that reverses it with the
/// document to show after it, if it is a document's.
fn take_project_step(
    state: &mut ResultsParts<'_>,
    step: ProjectStep,
) -> Result<(ProjectStep, Option<ResultDocumentId>), String> {
    match step {
        ProjectStep::RenameKept { name, to } => {
            let given = rename_kept(state, &name, &to)?;
            let reverse = ProjectStep::RenameKept {
                name: given,
                to: name,
            };
            Ok((reverse, None))
        }
        ProjectStep::Rename { document, to } => {
            let content = &mut state.model.workspace.content;
            let from = content
                .visualization_document(document)
                .ok_or_else(|| GONE.to_owned())?
                .title()
                .to_owned();
            content
                .rename_visualization_document(document, &to)
                .map_err(|error| error.to_string())?;
            Ok((ProjectStep::Rename { document, to: from }, Some(document)))
        }
        ProjectStep::Remove { document, show } => Ok((take_out(state, document, show)?, show)),
        ProjectStep::Insert {
            document,
            at,
            history,
            changed_at,
            then,
        } => {
            let content = &mut state.model.workspace.content;
            let document_id = content
                .insert_visualization_document_at(*document, at)
                .map_err(|error| error.to_string())?;
            // Put back, it is the document it was, changed when it was.
            content.restore_visualization_document_changed_at(document_id, changed_at);
            if let Some(history) = history {
                state.results.view_edits.views.insert(document_id, history);
            }
            Ok((
                ProjectStep::Remove {
                    document: document_id,
                    show: then,
                },
                Some(document_id),
            ))
        }
    }
}
