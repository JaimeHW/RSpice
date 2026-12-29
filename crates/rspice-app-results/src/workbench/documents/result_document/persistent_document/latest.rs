//! A saved document on Latest follows the newest completed run of its test.
//!
//! Each pane moves onto the analysis of that run that answers to its own:
//! the same analysis at the same corner, sweep point or trial. A pane the run
//! has no answer for, or whose analysis failed in it, reads the newest run
//! that has one, and the document says why and which run it shows.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use rspice_results::counterpart::counterpart;

use super::super::create_document::source_analysis_identity;
use super::super::working_view::{
    Tabled, answer_by, answer_in, drawn_analyses, retained_run, run_digest,
};
use super::super::{ResultsParts, ResultsReads, view_edits, working_view};
use crate::product::{DatasetId, ObjectRevision, ResultDocumentId, SimulationPlanId};
use crate::results::visualization_document::{
    DocumentEdit, FollowedAnalysis, PaneDataBinding, ResultDocumentTrackingMode,
    VisualizationDocument, WorkingViewSource,
};
use crate::state::{SimulationRun, SimulationRunLifecycle};

/// What following its test comes to for one document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LatestBinding {
    /// Nothing to say: the document is pinned, or shows its test's newest
    /// completed run.
    Current,
    /// Some of it, or all, shows an earlier run: why, and which.
    Behind(String),
    /// The document is gone, so there is nothing to draw.
    Missing(String),
}

/// What each document on Latest was last followed from, and what was said of
/// it: until a run or the document changes, following it again changes
/// nothing.
#[derive(Debug, Clone, Default)]
pub(in crate::workbench::documents::result_document) struct LatestFollowed(
    HashMap<ResultDocumentId, Followed>,
);

#[derive(Debug, Clone)]
struct Followed {
    runs: crate::state::RunHistoryRevision,
    revision: ObjectRevision,
    said: LatestBinding,
}

/// Move the document `document_id`, if it is on Latest, onto its test's
/// newest completed run.
pub fn refresh_latest_binding(
    state: &mut ResultsParts<'_>,
    document_id: ResultDocumentId,
) -> LatestBinding {
    let Some(document) = state
        .model
        .workspace
        .content
        .visualization_document(document_id)
    else {
        return LatestBinding::Missing(
            "The selected project result document no longer exists.".to_owned(),
        );
    };
    let tracking = document.tracking();
    let (ResultDocumentTrackingMode::Latest, Some(plan_id)) =
        (tracking.mode, tracking.simulation_plan_id)
    else {
        state.results.latest_followed.0.remove(&document_id);
        return LatestBinding::Current;
    };
    let runs = state.model.simulation.retained.runs.revision();
    let revision = document.revision();
    if let Some(followed) = state
        .results
        .latest_followed
        .0
        .get(&document_id)
        .filter(|followed| followed.runs == runs && followed.revision == revision)
    {
        return followed.said.clone();
    }

    let Following { moves, behind } = following(state.results_reads(), document, plan_id);
    let mut said = behind.map_or(LatestBinding::Current, LatestBinding::Behind);
    let mut edits = Vec::with_capacity(moves.len());
    let mut refused = None;
    for Move { run, analyses } in moves {
        // A run still being digested is followed once it is.
        let Some(digest) = run_digest(state, run) else {
            return LatestBinding::Current;
        };
        let Some(run) = retained_run(state.model, run) else {
            continue;
        };
        match working_view::run_reference(run, digest) {
            Ok(next) => edits.push(DocumentEdit::FollowRun { next, analyses }),
            Err(error) => refused = Some(error.to_string()),
        }
    }
    if refused.is_none()
        && !edits.is_empty()
        && let Err(error) = view_edits::apply(state, document_id, revision, edits)
    {
        refused = Some(error.to_string());
    }
    let document = state
        .model
        .workspace
        .content
        .visualization_document(document_id);
    if let (Some(error), Some(document)) = (refused, document) {
        said = LatestBinding::Behind(format!(
            "This document could not move to the newest run of its test and still shows {}: \
             {error}",
            shown_runs(state.results_reads(), document)
        ));
    }
    let revision = document.map_or(revision, VisualizationDocument::revision);
    state.results.latest_followed.0.insert(
        document_id,
        Followed {
            runs,
            revision,
            said: said.clone(),
        },
    );
    said
}

/// The analyses of one run that answer to what a document reads.
struct Move {
    run: DatasetId,
    analyses: Vec<FollowedAnalysis>,
}

/// Where following its test takes a document.
#[derive(Default)]
struct Following {
    moves: Vec<Move>,
    /// Why some of it does not show the newest run, and which run it shows.
    behind: Option<String>,
}

fn following(
    state: ResultsReads<'_>,
    document: &VisualizationDocument,
    plan_id: SimulationPlanId,
) -> Following {
    let test = WorkingViewSource::Plan { plan_id };
    let mut runs: Vec<&SimulationRun> = state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .filter(|run| {
            run.lifecycle == SimulationRunLifecycle::Completed && WorkingViewSource::of(run) == test
        })
        .collect();
    runs.sort_by_key(|run| Reverse(run.id));
    let Some(&newest) = runs.first() else {
        return Following::default();
    };
    let held = |read: &PaneDataBinding| retained_run(state.model, read.dataset.dataset_id);
    let number = |read: &PaneDataBinding| held(read).map_or(0, |run| run.id);
    let mut waiting = reads_of(document);
    waiting.retain(|read| held(read).is_none_or(|run| WorkingViewSource::of(run) == test));
    waiting.sort_by_key(|read| Reverse(number(read)));
    let reads = waiting.len();

    let mut moves = Vec::new();
    let mut late: Vec<PaneDataBinding> = Vec::new();
    for run in runs {
        // What reads one analysis in two runs compares them: the later of
        // the two follows, and the other stays where it is.
        let mut taken = drawn_analyses(document, run);
        let mut analyses = Vec::new();
        let runs = Tabled::of(state, document, run);
        waiting.retain(|read| {
            if number(read) >= run.id {
                return false;
            }
            let answer = answer_by(&runs, state, *read, run)
                .map(|index| &run.analyses[index])
                .filter(|answer| answer.success);
            let Some(answer) = answer else {
                if run.run_id == newest.run_id {
                    late.push(*read);
                }
                return true;
            };
            let next = source_analysis_identity(run, answer);
            if taken.insert(next) {
                analyses.push(FollowedAnalysis { read: *read, next });
            } else {
                late.retain(|other| other != read);
            }
            false
        });
        if !analyses.is_empty() {
            moves.push(Move {
                run: run.dataset_id,
                analyses,
            });
        }
        if waiting.is_empty() {
            break;
        }
    }
    let behind = (!late.is_empty())
        .then(|| why_behind(state, document, newest, &moves, &late, late.len() == reads));
    Following { moves, behind }
}

/// What `document` reads: the analysis of each pane, and of each trace drawn
/// from another, once each.
fn reads_of(document: &VisualizationDocument) -> Vec<PaneDataBinding> {
    let mut seen = HashSet::new();
    let panes = document.panes().iter().filter_map(|pane| pane.binding);
    let traces = document.traces().iter().filter_map(|trace| {
        Some(PaneDataBinding {
            analysis_id: trace.source_analysis()?,
            dataset: trace.binding,
        })
    });
    panes
        .chain(traces)
        .filter(|read| seen.insert(*read))
        .collect()
}

/// Why each of `late`, which is `all` that `document` reads or part of it,
/// does not show the run `newest`, and which run it shows after `moves`.
fn why_behind(
    state: ResultsReads<'_>,
    document: &VisualizationDocument,
    newest: &SimulationRun,
    moves: &[Move],
    late: &[PaneDataBinding],
    all: bool,
) -> String {
    let shown = |read: &PaneDataBinding| {
        let run = moves
            .iter()
            .find(|followed| followed.analyses.iter().any(|to| to.read == *read))
            .map_or(read.dataset.dataset_id, |followed| followed.run);
        run_name(state, document, run)
    };
    let together = all && late.iter().all(|read| shown(read) == shown(&late[0]));
    let mut sentences: Vec<String> = Vec::new();
    for read in late {
        let drawn = drawn_as(document, *read);
        let why = why_no_answer(state, document, *read, newest, drawn);
        if !sentences.contains(&why) {
            sentences.push(why);
        }
        if !together {
            sentences.push(format!("{drawn} still shows {}.", shown(read)));
        }
    }
    if together {
        sentences.push(format!("This document still shows {}.", shown(&late[0])));
    }
    sentences.join(" ")
}

/// Why `newest` has nothing for `read`, which `document` draws as `drawn`.
fn why_no_answer(
    state: ResultsReads<'_>,
    document: &VisualizationDocument,
    read: PaneDataBinding,
    newest: &SimulationRun,
    drawn: &str,
) -> String {
    let name = newest.name();
    if let Some(failed) = answer_in(state, document, read, newest) {
        return format!("{} failed in {name}.", newest.analyses[failed].label);
    }
    retained_run(state.model, read.dataset.dataset_id)
        .and_then(|held| {
            let analysis = held
                .analyses
                .iter()
                .find(|analysis| source_analysis_identity(held, analysis) == read.analysis_id)?;
            let why = counterpart(held, analysis, newest).err()?;
            Some(why.sentence(analysis, name))
        })
        .unwrap_or_else(|| format!("{name} has no result of {drawn}."))
}

/// The title of the pane that draws `read`, or the label of a trace that
/// does in a pane of another analysis.
fn drawn_as(document: &VisualizationDocument, read: PaneDataBinding) -> &str {
    document
        .panes()
        .iter()
        .find(|pane| pane.binding == Some(read))
        .map(|pane| pane.title.as_str())
        .or_else(|| {
            document
                .traces()
                .iter()
                .find(|trace| {
                    trace.binding == read.dataset
                        && trace.source_analysis() == Some(read.analysis_id)
                })
                .map(|trace| trace.label.as_str())
        })
        .unwrap_or_default()
}

/// The name of the run `dataset`, as the document remembers it once the
/// history no longer keeps the run.
fn run_name(
    state: ResultsReads<'_>,
    document: &VisualizationDocument,
    dataset: DatasetId,
) -> String {
    retained_run(state.model, dataset)
        .map(|run| run.name().to_owned())
        .or_else(|| {
            document
                .datasets()
                .iter()
                .find(|held| held.binding().dataset_id == dataset)
                .and_then(|held| held.run_source())
                .map(|run| run.run_label().to_owned())
        })
        .unwrap_or_else(|| "a run no longer kept".to_owned())
}

/// The runs `document` shows, each once, by name.
fn shown_runs(state: ResultsReads<'_>, document: &VisualizationDocument) -> String {
    run_names(state, document).join(" and ")
}

/// The runs `document` shows as its bar names them: more than two by how
/// many they are.
pub(in crate::workbench::documents::result_document) fn named_runs(
    state: ResultsReads<'_>,
    document: &VisualizationDocument,
) -> String {
    let names = run_names(state, document);
    if names.len() > 2 {
        format!("its {} runs", names.len())
    } else {
        names.join(" and ")
    }
}

fn run_names(state: ResultsReads<'_>, document: &VisualizationDocument) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for pane in document.panes() {
        if let Some(binding) = pane.binding {
            let name = run_name(state, document, binding.dataset.dataset_id);
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

/// What has changed since the runs `document` reads were solved, a sentence
/// for each; `None` when nothing has. Nothing is known of the runs of a test
/// that is not open.
pub(in crate::workbench::documents::result_document) fn changed_since_read(
    state: ResultsReads<'_>,
    document: &VisualizationDocument,
) -> Option<String> {
    let mut read = Vec::new();
    for binding in document.panes().iter().filter_map(|pane| pane.binding) {
        if !read.contains(&binding.dataset.dataset_id) {
            read.push(binding.dataset.dataset_id);
        }
    }
    let changed: Vec<String> = read
        .into_iter()
        .filter_map(|dataset| {
            state
                .model
                .changed_since(retained_run(state.model, dataset)?)
        })
        .collect();
    (!changed.is_empty()).then(|| changed.join(" "))
}

#[cfg(test)]
#[path = "latest_tests.rs"]
mod tests;
