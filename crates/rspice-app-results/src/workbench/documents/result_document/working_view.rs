//! The working view each plan, and each imported run, has: what the quick
//! view draws, and the one place what the reader does to it is kept.
//!
//! The quick view draws the run a window shows as a stack of strips, one
//! per analysis, from the session's drawing state. That state is a
//! projection of the run's working view: before the quick view draws, each
//! analysis' strip takes what the view's pane for that analysis holds (the
//! signals plotted, the expressions and their units, the X scale, the strips
//! drawn against a signal, the log axes, a closed strip, the event lanes,
//! the markers and the A/B cursors), and what the reader changed is written
//! back through
//! [`view_edits::apply`] once the quick view has drawn. A pane is found by
//! the authored analysis every run of a plan solves, so a window showing an
//! older run of the plan shows it through the same view.
//!
//! A plan's view follows the plan's newest run unless the reader chose a run
//! for it, and then until the plan runs again; an imported run's view reads
//! that run.

use std::collections::{HashMap, HashSet};

use rspice_results::counterpart::{NoCounterpart, counterpart, counterparts};
use rspice_results_ui::session::{DocumentXyPlot, DrawnPanes, PersistentPaneContext, XyStrip};
use rspice_results_ui::waves::lanes::EventLaneLayout;

use crate::product::{DatasetBinding, DatasetId, ResultDocumentId};
use crate::results::visualization_document::{
    AnnotationAnchor, AxisOrientation, AxisScale, DocumentEdit, EntityRef, ExpressionTrace,
    FollowedAnalysis, NewAxis, PaneDataBinding, PaneId, ResultDocumentTracking,
    ResultDocumentTrackingMode, RunSource, SourceDataset, Strip, TypedValue, VisualizationDocument,
    WorkingPane, WorkingViewSource,
};
use crate::state::SimulationRun;
use crate::ui::plot::XScale;

use super::persistent_document::lanes;
use super::readout_pins;
use super::sheet_settings;
use super::{
    AnalysisPresentationKey, DocumentMarker, ExprTrace, ResultsParts, ResultsReads,
    SourceWaveformPresentationKey, WavePanePresentationKey, view_edits,
};

/// The drawing state of one run's analyses besides the reader's ticks, as
/// the quick view last took it from the view or wrote it back. A difference
/// from it is the reader's; the ticks keep which signals the reader set.
#[derive(Debug, Clone, Default, PartialEq)]
struct ViewScratch {
    expressions: HashMap<AnalysisPresentationKey, Vec<ExprTrace>>,
    units: HashMap<(AnalysisPresentationKey, String), String>,
    x_scales: HashMap<AnalysisPresentationKey, XScale>,
    xy_strips: Vec<XyStrip>,
    log_y: HashSet<WavePanePresentationKey>,
    hidden: HashSet<AnalysisPresentationKey>,
    lanes: HashMap<AnalysisPresentationKey, EventLaneLayout>,
    pins: readout_pins::Pins,
    settings: sheet_settings::Settings,
    strips: HashMap<AnalysisPresentationKey, Vec<Strip>>,
    family: HashMap<
        AnalysisPresentationKey,
        crate::results::visualization_document::FamilyPresentationPolicy,
    >,
    maximized: Option<AnalysisPresentationKey>,
    /// The strip the A/B cursors stand on, by its analysis' place in the
    /// run, and where they stand.
    cursors: CursorScratch,
}

/// The A/B cursors as the window shows them: the strip, then A and B.
type CursorScratch = (Option<usize>, Option<f64>, Option<f64>);

fn cursor_scratch(session: &rspice_results_ui::session::ResultViewerState) -> CursorScratch {
    (session.cursor_strip, session.cursors.a, session.cursors.b)
}

/// The view the quick view last drew, the run it drew it over, and the
/// drawing state it left.
#[derive(Debug, Clone)]
pub(crate) struct QuickViewBinding {
    view: ResultDocumentId,
    dataset: DatasetId,
    keys: Vec<(AnalysisPresentationKey, PaneId)>,
    scratch: ViewScratch,
    /// The content of the view, and the run history, it last drew from.
    generation: u64,
    runs: crate::state::RunHistoryRevision,
    /// What it read of the run besides the view, as [`run_drawn_as`]
    /// numbers it.
    signals: Option<u64>,
    /// The drawing state changed in ways the reader's ticks do not name:
    /// it is drawn whole from the view again.
    redraw: bool,
    /// The reader changed the drawing state since it was drawn, these
    /// signals among it: it is drawn from the view again, whether or not
    /// the view took the change.
    retake: Option<Vec<SourceWaveformPresentationKey>>,
    /// The view took the reader's ticks as drawn, in a pane with markers:
    /// a marker sits on its signal only while the signal is drawn, so the
    /// markers are drawn from the view again, and nothing else.
    remark: bool,
    /// The sheets looked over for the curve of a marker or a note that has
    /// found none: each sheet draws the curves of its own analyses, so on
    /// another they are drawn from the view again. Empty once all are
    /// placed. Two windows draw one view on two sheets in turn, so each
    /// sheet is looked over once, not whenever the other was drawn last.
    unplaced: Vec<super::ResultViewer>,
}

impl QuickViewBinding {
    /// Another window's Results state is now on screen: its cursors are
    /// that window's own, not a change the reader made to the view.
    pub(crate) fn window_shown(&mut self, session: &rspice_results_ui::session::ResultViewerState) {
        self.scratch.cursors = cursor_scratch(session);
    }
}

/// The title a change the run's working view did not keep is said under:
/// most are met again on each frame until their cause is undone, and are
/// said once while they last, each at its own site below, which its own
/// next success ends.
const VIEW_NOT_KEPT: &str = "View change not kept";
/// Keeping the shown analysis in the view.
const SHOW_ANALYSIS: &str = "working-view.show-analysis";
/// Keeping what the reader changed since the view last drew.
const KEEP_CHANGES: &str = "working-view.keep-changes";
/// Making a view of a run.
const MAKE_VIEW: &str = "working-view.make";
/// Plotting what a run plots.
const PLOT_OUTPUTS: &str = "working-view.plot-outputs";
/// Plotting a two-net probe's difference.
const PLOT_DIFFERENCE: &str = "working-view.plot-difference";
/// Following the plan's newest run.
const FOLLOW_RUN: &str = "working-view.follow";
/// Moving the view onto another run.
const MOVE_VIEW: &str = "working-view.move";
/// What the notice says when the view did not keep the reader's change.
const CHANGE_NOT_KEPT: &str =
    "Results could not keep this change to the view, so the view is as it was.";
/// What the notice says when no view of a run could be made.
const VIEW_NOT_MADE: &str = "Results could not make a view of this run, so the run is not drawn.";

/// The working view of `source`, when the project has one.
pub(crate) fn view_of(
    state: ResultsReads<'_>,
    source: WorkingViewSource,
) -> Option<ResultDocumentId> {
    state
        .model
        .workspace
        .content
        .visualization_documents
        .iter()
        .find(|document| document.working_view() == Some(source))
        .map(VisualizationDocument::id)
}

/// The working view `run` is drawn through, when it has one.
pub fn view_of_run(state: ResultsReads<'_>, dataset_id: DatasetId) -> Option<ResultDocumentId> {
    let run = state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .find(|run| run.dataset_id == dataset_id)?;
    view_of(state, WorkingViewSource::of(run))
}

/// The analysis a run's view keeps as the one the data browser shows, as the
/// run has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeptAnalysis {
    /// This one of the run's analyses, by its index.
    Solved(usize),
    /// None the run has solved yet.
    Unsolved,
}

/// The analysis `run`'s view keeps: the one the reader last picked in a run
/// of its plan or its deck.
pub(crate) fn kept_analysis(state: ResultsReads<'_>, run: &SimulationRun) -> Option<KeptAnalysis> {
    let view = view_of(state, WorkingViewSource::of(run))?;
    let document = state.model.workspace.content.visualization_document(view)?;
    let kept = document.shown_pane()?.binding?;
    Some(answer_in(state, document, kept, run).map_or(KeptAnalysis::Unsolved, KeptAnalysis::Solved))
}

/// Which of `run`'s analyses answers to the one `read` names, by its index:
/// the one two runs are compared by, the same analysis at the same point.
///
/// Once the history no longer keeps the run `read` names, it is the analysis
/// of the same identity, or, for a deck, whose analyses are known by its
/// text, the one of the kind and in the place the view remembers of that
/// run.
pub(super) fn answer_in(
    state: ResultsReads<'_>,
    document: &VisualizationDocument,
    read: PaneDataBinding,
    run: &SimulationRun,
) -> Option<usize> {
    answer_by(&Walked { document }, state, read, run)
}

/// [`answer_in`], each analysis found as `runs` finds it.
pub(super) fn answer_by(
    runs: &impl FindAnalysis,
    state: ResultsReads<'_>,
    read: PaneDataBinding,
    run: &SimulationRun,
) -> Option<usize> {
    if read.dataset.dataset_id == run.dataset_id {
        return runs.of_identity(run, read.analysis_id);
    }
    if let Some(held) = retained_run(state.model, read.dataset.dataset_id) {
        return runs.counterpart(held, runs.of_identity(held, read.analysis_id)?, run);
    }
    runs.of_identity(run, read.analysis_id).or_else(|| {
        matches!(WorkingViewSource::of(run), WorkingViewSource::Deck { .. })
            .then(|| runs.in_place_of(read, run))
            .flatten()
    })
}

/// How an analysis of a run is found: by a walk of the run for one pane, or
/// looked up for all the panes of a view, one for each point of a run.
pub(super) trait FindAnalysis {
    /// The analysis of `run` known as `id`.
    fn of_identity(
        &self,
        run: &SimulationRun,
        id: crate::product::AnalysisInstanceId,
    ) -> Option<usize>;
    /// The analysis of `run` that answers to the one at `index` of `held`.
    fn counterpart(&self, held: &SimulationRun, index: usize, run: &SimulationRun)
    -> Option<usize>;
    /// The analysis of `run`, a deck's, of the kind and in the place the
    /// view remembers of the one `read` names.
    fn in_place_of(&self, read: PaneDataBinding, run: &SimulationRun) -> Option<usize>;
}

/// The runs a view reads, walked for each answer.
struct Walked<'a> {
    document: &'a VisualizationDocument,
}

impl FindAnalysis for Walked<'_> {
    fn of_identity(
        &self,
        run: &SimulationRun,
        id: crate::product::AnalysisInstanceId,
    ) -> Option<usize> {
        run.analyses.iter().position(|analysis| {
            super::create_document::source_analysis_identity(run, analysis) == id
        })
    }

    fn counterpart(
        &self,
        held: &SimulationRun,
        index: usize,
        run: &SimulationRun,
    ) -> Option<usize> {
        let answer = counterpart(held, &held.analyses[index], run).ok()?;
        let mut analyses = run.analyses.iter();
        analyses.position(|analysis| std::ptr::eq(analysis, answer))
    }

    fn in_place_of(&self, read: PaneDataBinding, run: &SimulationRun) -> Option<usize> {
        let datasets = self.document.datasets().iter();
        let remembered = datasets
            .filter(|dataset| dataset.binding() == read.dataset)
            .find_map(|dataset| dataset.run_source())?;
        in_places_of(remembered, run).remove(&read.analysis_id)
    }
}

/// The analysis of `run` of the kind and in the place of each one the view
/// remembers of a run of the same deck.
fn in_places_of(
    remembered: &RunSource,
    run: &SimulationRun,
) -> HashMap<crate::product::AnalysisInstanceId, usize> {
    let mut of_kind = HashMap::<_, std::collections::VecDeque<usize>>::new();
    for (index, analysis) in run.analyses.iter().enumerate() {
        let places = of_kind.entry(analysis.analysis_type).or_default();
        places.push_back(index);
    }
    remembered
        .analyses()
        .iter()
        .filter_map(|analysis| {
            let places = of_kind.get_mut(&analysis.analysis_type())?;
            Some((analysis.id(), places.pop_front()?))
        })
        .collect()
}

/// The runs a view reads and the one it moves onto, each read once: every
/// answer is then looked up.
pub(super) struct Tabled {
    /// The place of each analysis of a run, by what the view knows it as.
    known: HashMap<DatasetId, HashMap<crate::product::AnalysisInstanceId, usize>>,
    /// What answers to each analysis of a run the view reads, in the run it
    /// moves onto.
    answers: HashMap<DatasetId, Vec<Result<usize, NoCounterpart>>>,
    /// For a run the history no longer keeps, what [`in_places_of`] says of
    /// each analysis the view remembers of it.
    places: HashMap<DatasetId, HashMap<crate::product::AnalysisInstanceId, usize>>,
}

impl Tabled {
    pub(super) fn of(
        state: ResultsReads<'_>,
        document: &VisualizationDocument,
        run: &SimulationRun,
    ) -> Self {
        let mut tabled = Self {
            known: HashMap::from([(run.dataset_id, known_places(run))]),
            answers: HashMap::new(),
            places: HashMap::new(),
        };
        for dataset in document.datasets() {
            let id = dataset.binding().dataset_id;
            if id == run.dataset_id {
                continue;
            }
            if let Some(held) = retained_run(state.model, id) {
                tabled.known.insert(id, known_places(held));
                tabled.answers.insert(id, counterparts(held, run));
            } else if let Some(remembered) = dataset.run_source() {
                tabled.places.insert(id, in_places_of(remembered, run));
            }
        }
        tabled
    }
}

/// The place of each analysis of `run`, by what a view knows it as.
fn known_places(run: &SimulationRun) -> HashMap<crate::product::AnalysisInstanceId, usize> {
    let mut places = HashMap::with_capacity(run.analyses.len());
    for (index, analysis) in run.analyses.iter().enumerate() {
        let id = super::create_document::source_analysis_identity(run, analysis);
        places.entry(id).or_insert(index);
    }
    places
}

impl FindAnalysis for Tabled {
    fn of_identity(
        &self,
        run: &SimulationRun,
        id: crate::product::AnalysisInstanceId,
    ) -> Option<usize> {
        self.known.get(&run.dataset_id)?.get(&id).copied()
    }

    fn counterpart(&self, held: &SimulationRun, index: usize, _: &SimulationRun) -> Option<usize> {
        self.answers.get(&held.dataset_id)?.get(index)?.ok()
    }

    fn in_place_of(&self, read: PaneDataBinding, _: &SimulationRun) -> Option<usize> {
        let places = self.places.get(&read.dataset.dataset_id)?;
        places.get(&read.analysis_id).copied()
    }
}

/// Which analysis of `run` answers to each one the panes of `document` read
/// of another run. No two panes move onto one analysis: where two answer to
/// it, the pane of the newer run does.
fn answers_in(
    state: ResultsReads<'_>,
    document: &VisualizationDocument,
    run: &SimulationRun,
) -> Vec<FollowedAnalysis> {
    let mut taken = drawn_analyses(document, run);
    let mut read: Vec<(u64, PaneDataBinding)> = document
        .panes()
        .iter()
        .filter_map(|pane| pane.binding)
        .filter(|binding| binding.dataset.dataset_id != run.dataset_id)
        .map(|binding| {
            let held = retained_run(state.model, binding.dataset.dataset_id);
            (held.map_or(0, |held| held.id), binding)
        })
        .collect();
    if read.is_empty() {
        return Vec::new();
    }
    read.sort_by_key(|(number, _)| std::cmp::Reverse(*number));
    let runs = Tabled::of(state, document, run);
    read.into_iter()
        .filter_map(|(_, binding)| {
            let answer = &run.analyses[answer_by(&runs, state, binding, run)?];
            let next = super::create_document::source_analysis_identity(run, answer);
            taken.insert(next).then_some(FollowedAnalysis {
                read: binding,
                next,
            })
        })
        .collect()
}

/// The analyses of `run` that a pane of `document` reads already.
pub(super) fn drawn_analyses(
    document: &VisualizationDocument,
    run: &SimulationRun,
) -> HashSet<crate::product::AnalysisInstanceId> {
    document
        .panes()
        .iter()
        .filter_map(|pane| pane.binding)
        .filter(|binding| binding.dataset.dataset_id == run.dataset_id)
        .map(|binding| binding.analysis_id)
        .collect()
}

/// Keep in the view of run `dataset` that the data browser shows its
/// authored analysis `analysis`. A view not made yet, or with no pane for
/// the analysis, keeps nothing.
pub(crate) fn keep_analysis(
    state: &mut ResultsParts<'_>,
    dataset: DatasetId,
    analysis: crate::product::AnalysisInstanceId,
) {
    let Some(view) = view_of_run(state.results_reads(), dataset) else {
        return;
    };
    let Some(document) = state.model.workspace.content.visualization_document(view) else {
        return;
    };
    let Some(pane) = document.pane_of_analysis(analysis) else {
        return;
    };
    if pane.shown {
        state.end_failure(SHOW_ANALYSIS);
        return;
    }
    let (pane_id, revision) = (pane.id, document.revision());
    match view_edits::apply_following(
        state,
        view,
        revision,
        vec![DocumentEdit::ShowPaneAnalysis { pane_id }],
    ) {
        Ok(_) => state.end_failure(SHOW_ANALYSIS),
        Err(error) => state.report_lasting_failure(
            SHOW_ANALYSIS,
            VIEW_NOT_KEPT,
            "Results could not show this analysis in the view, so the view is as it was."
                .to_owned(),
            error.to_string(),
        ),
    }
}

/// Before the quick view draws: keep what the reader changed since it last
/// drew, make or follow the shown run's view, and draw from it. Many ticks
/// the reader set this frame wait for the next frame's start, and the view
/// waits with them: the frame they were set in draws them already.
pub fn sync(state: &mut ResultsParts<'_>) {
    if !keep_or_wait(state, true) {
        return;
    }
    prune(state);
    let Some(shown) = state.model.simulation.active_run() else {
        state.results.session.working_view_panes.clear();
        return;
    };
    let (dataset, source) = (shown.dataset_id, WorkingViewSource::of(shown));
    // Following the shown run reads all of it: a copy of the run, and walks
    // of its signals' names; after a million-device run, most of a frame. A
    // pass that changed nothing changes nothing again until what it reads
    // changes, so until then the view is drawn as it stands, or, for a run
    // that has none, a view is not sought again.
    let held = state
        .results
        .working_view_followed
        .as_ref()
        .filter(|at| {
            followed_at(state.results_reads(), at.view).as_ref() == Some(*at)
                && (at.view.is_some() || view_of(state.results_reads(), source).is_none())
        })
        .map(|at| at.view);
    let view = match held {
        Some(view) => view,
        None => follow_shown(state),
    };
    match view {
        Some(view) => project(state, view, dataset),
        None => state.results.session.working_view_panes.clear(),
    }
}

/// Make or find the shown run's view and follow the run with it, noting
/// what it was followed from when that changed nothing.
fn follow_shown(state: &mut ResultsParts<'_>) -> Option<ResultDocumentId> {
    // Each step reads the run where it is kept: a copy is every signal.
    let shown = state.model.simulation.active_run()?.dataset_id;
    let view = ensure(state, shown);
    let before = followed_at(state.results_reads(), view);
    if let Some(view) = view {
        follow_a_new_run(state, view, shown);
        follow(state, view, shown);
        reread_grown(state, view, shown);
        plot_marked_outputs(state, view, shown);
        take_in_next_run_expressions(state, view, shown);
    }
    // A run still being digested is followed again on a later frame.
    let after = followed_at(state.results_reads(), view)
        .filter(|_| state.results.working_view_digesting.pending.is_none());
    state.results.working_view_followed = after.filter(|after| before.as_ref() == Some(after));
    view
}

/// What following the shown run reads: the retained runs, the one shown,
/// and its view, if it has one, at its revision.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FollowedAt {
    runs: crate::state::RunHistoryRevision,
    shown: Option<crate::product::RunId>,
    view: Option<ResultDocumentId>,
    revision: Option<rspice_vocabulary::product::ObjectRevision>,
}

fn followed_at(state: ResultsReads<'_>, view: Option<ResultDocumentId>) -> Option<FollowedAt> {
    let revision = match view {
        Some(view) => Some(
            state
                .model
                .workspace
                .content
                .visualization_document(view)?
                .revision(),
        ),
        None => None,
    };
    Some(FollowedAt {
        runs: state.model.simulation.retained.runs.revision(),
        shown: state.model.simulation.view.shown.run(),
        view,
        revision,
    })
}

/// After the quick view drew, or before anything else draws over its state:
/// write what the reader changed back to the view it drew. The ticks name
/// the signals the reader set, and the rest of the drawing state is compared
/// where it stands, so a frame in which the reader changed nothing costs
/// next to nothing whatever the view draws.
///
/// More new traces than a frame makes itself are made away from it, and
/// the view takes them in, with the rest of the change, as one step once
/// they are made; until then the quick view draws the reader's ticks.
pub fn capture(state: &mut ResultsParts<'_>) {
    capture_in(state, Capturing::Now);
}

/// When [`capture`] runs, which decides what waits for a frame's start.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Capturing {
    /// At a frame's start, or for a caller that reads the view next:
    /// whatever waits for a frame's start is taken in.
    Now,
    /// At the start of the frame after the reader's ticks waited: their
    /// change is made ready, and the next frame's start takes it in.
    Waited,
    /// At the end of a frame: what waits for a frame's start waits on.
    FrameEnd,
}

fn capture_in(state: &mut ResultsParts<'_>, capturing: Capturing) {
    let at_start = capturing != Capturing::FrameEnd;
    state.results.working_view_plotting.ticks_wait = false;
    let set = state.results.session.waveform_visibility.take_set();
    let Some(mut binding) = state.results.working_view.take() else {
        take_in(state, None, false, at_start);
        return;
    };
    take_in(state, Some(&mut binding), false, at_start);
    let ticks: Option<Vec<SourceWaveformPresentationKey>> = set.map(|set| {
        set.into_iter()
            .filter(|tick| binding.keys.iter().any(|(key, _)| *key == tick.analysis()))
            .collect()
    });
    let held = scratch_holds(state.results_reads(), &binding);
    if ticks.as_ref().is_some_and(Vec::is_empty) && held {
        state.results.working_view = Some(binding);
        return;
    }
    // What the reader changed is kept after what an earlier change of
    // theirs is still making, so the steps stand in the order taken.
    take_in(state, Some(&mut binding), true, at_start);
    let Captured {
        mut edits,
        new,
        normalize,
    } = capture_edits(state, &binding, ticks.as_deref());
    let view = binding.view;
    // Only ticks the view takes as they stand leave the quick view drawing
    // what it draws: the view's change is the reader's, and nothing but
    // the markers it moves on or off their signals is drawn from it.
    let normalize = normalize.filter(|_| {
        held && edits
            .iter()
            .all(|edit| matches!(edit, DocumentEdit::SetSignalsPlotted { .. }))
    });
    let making: usize = new.iter().map(|(_, names)| names.len()).sum();
    let preparations = (making > FRAME_TRACES)
        .then(|| {
            let document = state.model.workspace.content.visualization_document(view)?;
            new.iter()
                .map(|(pane_id, _)| document.plot_preparation(*pane_id))
                .collect::<Option<Vec<_>>>()
        })
        .flatten();
    match preparations {
        Some(preparations) => {
            let work: Vec<_> = preparations
                .into_iter()
                .zip(new.into_iter().map(|(_, names)| names))
                .collect();
            let waker = state.results.working_view_plotting.waker.clone();
            let spawned = std::thread::Builder::new()
                .name("plot traces".to_owned())
                .spawn(move || {
                    let made = work
                        .into_iter()
                        .map(|(preparation, names)| preparation.prepare(names))
                        .collect();
                    if let Some(ctx) = waker {
                        ctx.request_repaint();
                    }
                    made
                });
            match spawned {
                Ok(making) => {
                    state.results.working_view_plotting.pending = Some(Box::new(Plotting {
                        view,
                        edits,
                        ticks,
                        normalize,
                        making: Making::Traces(making),
                    }));
                }
                // A thread that cannot start makes nothing: the ticks are
                // drawn from the view again, as for a change it refused.
                Err(error) => keep(
                    state,
                    view,
                    Some(&mut binding),
                    Err(error.to_string()),
                    ticks,
                    None,
                ),
            }
        }
        None => {
            edits.extend(new.into_iter().map(|(pane_id, signals)| {
                DocumentEdit::SetSignalsPlotted {
                    pane_id,
                    signals,
                    plotted: true,
                }
            }));
            // Many ticks that waited a frame are read on this one, and
            // kept on the next: reading them and keeping them each take
            // most of what a frame of them may.
            if capturing == Capturing::Waited {
                state.results.working_view_plotting.pending = Some(Box::new(Plotting {
                    view,
                    edits,
                    ticks,
                    normalize,
                    making: Making::Ready,
                }));
            } else {
                keep(state, view, Some(&mut binding), Ok(edits), ticks, normalize);
            }
        }
    }
    binding.scratch = scratch_of(state.results_reads(), &binding.keys);
    state.results.working_view = Some(binding);
}

/// [`capture`] at the end of a frame: many ticks the reader set this frame,
/// what waits from it, and a change made ready on it, wait for the next
/// frame's start.
pub fn capture_at_frame_end(state: &mut ResultsParts<'_>) {
    keep_or_wait(state, false);
}

/// Keep the ticks waiting for this frame, now: what comes next reads the
/// view with them.
pub(crate) fn keep_waiting(state: &mut ResultsParts<'_>) {
    if state.results.working_view_plotting.ticks_wait {
        capture(state);
    }
}

/// How many ticks the reader sets in one frame that the view keeps in that
/// frame: keeping one reads the run and the view for it, near a
/// microsecond, so about this many take a few milliseconds. The view keeps
/// more at the next frame's start, apart from the frame that set them and
/// draws them already.
const FRAME_TICKS: usize = 3_000;

/// [`capture`], unless the reader set more ticks than a frame keeps: those
/// wait for the start of the next frame, which `at_start` says this is.
/// Whether the view keeps what the reader changed.
fn keep_or_wait(state: &mut ResultsParts<'_>, at_start: bool) -> bool {
    let many = state
        .results
        .session
        .waveform_visibility
        .set_count()
        .is_some_and(|count| count > FRAME_TICKS);
    let slot = &mut state.results.working_view_plotting;
    if many && !(at_start && slot.ticks_wait) {
        if !std::mem::replace(&mut slot.ticks_wait, true)
            && let Some(ctx) = &slot.waker
        {
            ctx.request_repaint();
        }
        return false;
    }
    let capturing = match (at_start, slot.ticks_wait) {
        (false, _) => Capturing::FrameEnd,
        (true, true) => Capturing::Waited,
        (true, false) => Capturing::Now,
    };
    capture_in(state, capturing);
    true
}

/// How many new traces a frame makes itself: each is a few small
/// allocations, a third of a microsecond, so about this many take a
/// millisecond. More are made away from the frame. The page has one
/// thread, and makes them all.
const FRAME_TRACES: usize = if cfg!(target_arch = "wasm32") {
    usize::MAX
} else {
    3_000
};

/// A tick the quick view draws other than the view draws it: the reader's
/// setting as it stood, and the view's.
type Normal = (SourceWaveformPresentationKey, Option<bool>, Option<bool>);

/// One change of the reader's that the view takes in later, and what it
/// waits on.
struct Plotting {
    view: ResultDocumentId,
    edits: Vec<DocumentEdit>,
    ticks: Option<Vec<SourceWaveformPresentationKey>>,
    normalize: Option<Vec<Normal>>,
    making: Making,
}

/// What a change of the reader's waits on before the view takes it in.
enum Making {
    /// Its new traces, being made away from the frame.
    Traces(
        std::thread::JoinHandle<
            Result<
                Vec<crate::results::visualization_document::PreparedPlot>,
                crate::results::visualization_document::VisualizationError,
            >,
        >,
    ),
    /// Nothing: made ready on one frame, the next frame's start takes it in.
    Ready,
}

/// The change a working view takes in later, if any, the window to wake
/// once its traces are made, and what waits for the next frame.
#[derive(Default)]
pub(crate) struct PlottingSlot {
    pending: Option<Box<Plotting>>,
    waker: Option<egui::Context>,
    /// The reader set more ticks than a frame keeps: the view keeps them
    /// at the next frame's start.
    ticks_wait: bool,
    /// The view changed more signals than a frame draws besides making
    /// the change: they are drawn on the next frame.
    draw_waits: bool,
}

impl Clone for PlottingSlot {
    /// A copy is not given the traces being made: they go to the view of
    /// the state they were made for. It wakes the same window.
    fn clone(&self) -> Self {
        Self {
            pending: None,
            waker: self.waker.clone(),
            ticks_wait: false,
            draw_waits: false,
        }
    }
}

impl std::fmt::Debug for PlottingSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlottingSlot")
            .field(
                "pending",
                &self.pending.as_ref().map(|pending| pending.view),
            )
            .finish_non_exhaustive()
    }
}

impl PlottingSlot {
    /// The view traces are being made for, while they are.
    pub(crate) fn view(&self) -> Option<ResultDocumentId> {
        self.pending.as_ref().map(|pending| pending.view)
    }

    /// Whether the reader's ticks wait for the next frame to be kept.
    pub(crate) fn waits(&self) -> bool {
        self.ticks_wait
    }

    /// Make nothing more for `view`, which is gone.
    pub(crate) fn forget(&mut self, view: ResultDocumentId) {
        if self.view() == Some(view) {
            self.pending = None;
        }
    }
}

/// Wake `ctx` when traces made away from the frame are ready for the view.
pub(crate) fn wake_on_plotted(state: &mut ResultsParts<'_>, ctx: &egui::Context) {
    let slot = &mut state.results.working_view_plotting;
    if slot.waker.is_none() {
        slot.waker = Some(ctx.clone());
    }
}

/// A retained run being digested away from the frame, for the working view
/// to read it by.
#[derive(Default)]
pub(crate) struct DigestSlot {
    pending: Option<Digesting>,
}

/// The digest of run `dataset` being taken from the retained runs as they
/// stood at `source`.
struct Digesting {
    dataset: DatasetId,
    source: crate::state::RunHistoryRevision,
    stage: Stage,
}

/// Where a digest taken away from the frame is.
enum Stage {
    /// The run's analyses being copied, a share of their signals a frame:
    /// each copied so far, the last with the signals copied so far.
    Copying(Vec<CopiedAnalysis>),
    /// The copy being digested.
    Taking(std::thread::JoinHandle<crate::product::ContentDigest>),
}

/// An analysis as its digest reads it: its waveforms without the colour
/// and tick the run keeps with each.
type CopiedAnalysis =
    rspice_results::analysis_result::AnalysisResult<rspice_results::waveform::RetainedWaveform>;

impl DigestSlot {
    /// The run being digested, while one is.
    pub(crate) fn dataset(&self) -> Option<DatasetId> {
        self.pending.as_ref().map(|pending| pending.dataset)
    }
}

impl Clone for DigestSlot {
    /// A copy digests what it needs itself.
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for DigestSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DigestSlot")
            .field("pending", &self.dataset())
            .finish()
    }
}

/// How large a run a frame digests itself, in signals and in samples. A
/// run's digest reads every sample of every signal, and hashes each signal
/// twice, about two microseconds a signal and a millisecond for half a
/// megabyte of samples, so a run this size is digested in a few tens of
/// milliseconds. A larger one is digested away from the frame. The page has
/// one thread, and digests every run itself.
const FRAME_DIGEST: (usize, usize) = if cfg!(target_arch = "wasm32") {
    (usize::MAX, usize::MAX)
} else {
    (10_000, 2_000_000)
};

/// How many signals of a run a frame copies for its digest: each is a name,
/// a unit and two shared sample arrays, a few hundredths of a microsecond,
/// so this many take a few milliseconds.
const FRAME_COPY: usize = 50_000;

/// The digest of the retained run `dataset`, which the view reads it by: of
/// a run a frame digests itself, now; of a larger one, once it is copied a
/// share a frame and digested away from the frame, `None` until then.
pub(super) fn run_digest(
    state: &mut ResultsParts<'_>,
    dataset: DatasetId,
) -> Option<crate::product::ContentDigest> {
    let simulation = &state.model.simulation;
    if let Some(digest) = state.results.dataset_digests.get(simulation, &dataset) {
        return Some(digest);
    }
    let run = retained_run(state.model, dataset)?;
    let source = simulation.retained.runs.revision();
    let slot = &mut state.results.working_view_digesting;
    // A digest of another run, or of this one as it stood before, is let
    // go.
    let mut pending = slot
        .pending
        .take()
        .filter(|pending| pending.dataset == dataset && pending.source == source);
    if pending.is_none() {
        // A run a frame digests itself is digested here; a larger one is
        // not walked again while it is copied and digested.
        let (signals, samples) = run
            .analyses
            .iter()
            .flat_map(|analysis| &analysis.waveforms)
            .fold((0usize, 0usize), |(signals, samples), waveform| {
                (signals + 1, samples + waveform.x.len() + waveform.y.len())
            });
        if signals <= FRAME_DIGEST.0 && samples <= FRAME_DIGEST.1 {
            return Some(super::retained_dataset_digest(state.results_reads(), run));
        }
        pending = Some(Digesting {
            dataset,
            source: source.clone(),
            stage: Stage::Copying(Vec::new()),
        });
    }
    let mut pending = pending?;
    match pending.stage {
        Stage::Copying(mut copy) => {
            if !copy_share(&mut copy, run, FRAME_COPY) {
                pending.stage = Stage::Copying(copy);
                state.results.working_view_digesting.pending = Some(pending);
                return None;
            }
            let waker = state.results.working_view_plotting.waker.clone();
            let spawned = std::thread::Builder::new()
                .name("digest run".to_owned())
                .spawn(move || {
                    let digest = crate::state::run_store::analyses_digest(&copy);
                    if let Some(ctx) = waker {
                        ctx.request_repaint();
                    }
                    digest
                });
            match spawned {
                Ok(taking) => {
                    pending.stage = Stage::Taking(taking);
                    state.results.working_view_digesting.pending = Some(pending);
                    None
                }
                // A thread that cannot start digests nothing: the frame
                // does.
                Err(_) => Some(super::retained_dataset_digest(state.results_reads(), run)),
            }
        }
        Stage::Taking(taking) if !taking.is_finished() => {
            pending.stage = Stage::Taking(taking);
            state.results.working_view_digesting.pending = Some(pending);
            None
        }
        Stage::Taking(taking) => {
            // A digest that could not be taken there is taken here.
            let digest = taking
                .join()
                .unwrap_or_else(|_| super::retained_dataset_digest(state.results_reads(), run));
            state
                .results
                .dataset_digests
                .insert(simulation, &source, dataset, digest);
            Some(digest)
        }
    }
}

/// Copy up to `share` more signals of `run`'s analyses into `copy`, in
/// order: whether every analysis is copied whole.
fn copy_share(copy: &mut Vec<CopiedAnalysis>, run: &SimulationRun, mut share: usize) -> bool {
    loop {
        let index = match copy.last() {
            Some(last) if last.waveforms.len() < run.analyses[copy.len() - 1].waveforms.len() => {
                copy.len() - 1
            }
            _ if copy.len() == run.analyses.len() => return true,
            _ => {
                copy.push(run.analyses[copy.len()].data.without_waveforms());
                copy.len() - 1
            }
        };
        let from = &run.analyses[index].waveforms;
        let to = &mut copy[index].waveforms;
        let start = to.len();
        let end = from.len().min(start.saturating_add(share));
        to.extend(from[start..end].iter().map(|trace| trace.data.clone()));
        share -= end - start;
        if share == 0 {
            return end == from.len() && copy.len() == run.analyses.len();
        }
    }
}

/// Wait for the run being digested away from the frame, if one is, and
/// keep its digest: whether there was one.
fn wait_for_digest(state: &mut ResultsParts<'_>) -> bool {
    let Some(pending) = state.results.working_view_digesting.pending.take() else {
        return false;
    };
    let simulation = &state.model.simulation;
    let Some(run) = retained_run(state.model, pending.dataset) else {
        return true;
    };
    let digest = match pending.stage {
        Stage::Copying(mut copy) => {
            copy_share(&mut copy, run, usize::MAX);
            crate::state::run_store::analyses_digest(&copy)
        }
        Stage::Taking(taking) => taking
            .join()
            .unwrap_or_else(|_| super::retained_dataset_digest(state.results_reads(), run)),
    };
    state
        .results
        .dataset_digests
        .insert(simulation, &pending.source, pending.dataset, digest);
    true
}

/// Have the view take in the traces being made for it, waiting for them,
/// and read the run it waits to be digested, once it is: before anything
/// else changes the view or draws from it.
pub fn settle(state: &mut ResultsParts<'_>) {
    keep_waiting(state);
    if wait_for_digest(state) {
        sync(state);
    }
    if state.results.working_view_plotting.pending.is_some() {
        let mut binding = state.results.working_view.take();
        take_in(state, binding.as_deref_mut(), true, true);
        if state.results.working_view.is_none() {
            state.results.working_view = binding;
        }
    }
    if state.results.working_view_plotting.draw_waits {
        sync(state);
    }
}

/// Have the view take in the change it waits to, once its traces are made
/// or, made ready, at a frame's start, which `at_start` says this is; with
/// `wait` as soon as it can.
fn take_in(
    state: &mut ResultsParts<'_>,
    binding: Option<&mut QuickViewBinding>,
    wait: bool,
    at_start: bool,
) {
    let slot = &mut state.results.working_view_plotting;
    if !slot.pending.as_ref().is_some_and(|pending| {
        wait || match &pending.making {
            Making::Traces(making) => making.is_finished(),
            Making::Ready => at_start,
        }
    }) {
        return;
    }
    let Some(pending) = slot.pending.take() else {
        return;
    };
    let Plotting {
        view,
        mut edits,
        ticks,
        normalize,
        making,
    } = *pending;
    let made = match making {
        Making::Traces(making) => match making.join() {
            Ok(made) => made,
            // A preparation that failed fails the frame, as it would have
            // had the frame made the traces.
            Err(panic) => std::panic::resume_unwind(panic),
        },
        Making::Ready => Ok(Vec::new()),
    };
    let edits = made
        .map(|prepared| {
            edits.extend(prepared.into_iter().map(DocumentEdit::PlotPrepared));
            edits
        })
        .map_err(|error| error.to_string());
    keep(state, view, binding, edits, ticks, normalize);
}

/// Write `edits`, what the reader changed since the quick view drew, to
/// `view`. With `normalize`, the edits are ticks alone: when the view takes
/// them as the quick view drew it, the quick view goes on drawing what it
/// draws, each tick as the view would draw it. Otherwise, whatever the view
/// took, the state is drawn from it again: what it refused or could not
/// hold goes back to what it holds.
fn keep(
    state: &mut ResultsParts<'_>,
    view: ResultDocumentId,
    mut binding: Option<&mut QuickViewBinding>,
    edits: Result<Vec<DocumentEdit>, String>,
    ticks: Option<Vec<SourceWaveformPresentationKey>>,
    normalize: Option<Vec<Normal>>,
) {
    let drew = binding
        .as_deref()
        .map(|binding| (binding.view, binding.generation));
    let stands = |state: &ResultsParts<'_>| {
        state
            .model
            .workspace
            .content
            .visualization_document(view)
            .map(|document| (document.revision(), document.generation()))
    };
    // A marker sits on its signal while the signal is drawn: ticks in a
    // pane with markers draw the markers again.
    let remark = normalize.is_some()
        && edits.as_ref().is_ok_and(|edits| {
            let document = state.model.workspace.content.visualization_document(view);
            edits.iter().any(|edit| match edit {
                DocumentEdit::SetSignalsPlotted { pane_id, .. } => {
                    document.is_some_and(|document| {
                        document
                            .markers()
                            .iter()
                            .any(|marker| marker.pane_id == *pane_id)
                    })
                }
                _ => false,
            })
        });
    let mut drawn = false;
    match edits {
        Ok(edits) if edits.is_empty() => {
            state.end_failure(KEEP_CHANGES);
            drawn = drew.is_some() && drew == stands(state).map(|(_, at)| (view, at));
        }
        Ok(edits) => {
            if let Some((revision, generation)) = stands(state) {
                match view_edits::apply(state, view, revision, edits) {
                    Ok(receipt) => {
                        state.end_failure(KEEP_CHANGES);
                        drawn = drew == Some((view, generation))
                            && receipt
                                .created
                                .iter()
                                .all(|entity| matches!(entity, EntityRef::Trace(_)));
                    }
                    Err(error) => {
                        state.report_lasting_failure(
                            KEEP_CHANGES,
                            VIEW_NOT_KEPT,
                            CHANGE_NOT_KEPT.to_owned(),
                            error.to_string(),
                        );
                    }
                }
            }
        }
        Err(error) => state.report_lasting_failure(
            KEEP_CHANGES,
            VIEW_NOT_KEPT,
            CHANGE_NOT_KEPT.to_owned(),
            error,
        ),
    }
    let normalize = normalize.filter(|_| drawn);
    if let Some(normalize) = normalize {
        if let (Some(binding), Some((_, generation))) = (binding.as_deref_mut(), stands(state)) {
            binding.generation = generation;
            binding.remark |= remark;
        }
        for (key, set, visible) in normalize {
            // A tick the reader set again since is theirs, kept next.
            if state.results.session.waveform_visibility.get(&key).copied() == set {
                state.results.project_waveform_visible(&key, visible);
            }
        }
        return;
    }
    if let Some(binding) = binding.filter(|binding| binding.view == view) {
        match ticks {
            Some(ticks) => binding.retake.get_or_insert_with(Vec::new).extend(ticks),
            None => binding.redraw = true,
        }
    }
}

/// Whether following the shown run, when it last changed nothing, would
/// change nothing still for `view` as it stands.
pub(crate) fn following_holds(state: ResultsReads<'_>, view: ResultDocumentId) -> bool {
    state
        .results
        .working_view_followed
        .as_ref()
        .is_some_and(|at| at.view == Some(view) && followed_at(state, at.view).as_ref() == Some(at))
}

/// After an edit of `view` that changes nothing following the run reads
/// (its tracking, the runs its panes read, the signals it drew), committed
/// at `revision`: a follow that changed nothing before, with `followed`,
/// still changes nothing.
pub(crate) fn still_followed(
    state: &mut ResultsParts<'_>,
    followed: bool,
    revision: rspice_vocabulary::product::ObjectRevision,
) {
    if followed && let Some(at) = &mut state.results.working_view_followed {
        at.revision = Some(revision);
    }
}

/// Forget the drawing state the quick view left: something else, a saved
/// document's pane, is about to draw over it.
pub(crate) fn release(state: &mut ResultsParts<'_>) {
    capture(state);
    settle(state);
    if state.results.working_view.take().is_some() {
        state
            .results
            .session
            .project_document_markers(DrawnPanes::All, Vec::new());
    }
    state.results.session.working_view_panes.clear();
}

/// Forget the working views of imported runs the history no longer keeps:
/// nothing can draw them again. A plan's view, and a deck's, stays for its
/// next run.
fn prune(state: &mut ResultsParts<'_>) {
    let runs = &state.model.simulation.retained.runs;
    let gone: Vec<ResultDocumentId> = state
        .model
        .workspace
        .content
        .visualization_documents
        .iter()
        .filter(|document| match document.working_view() {
            Some(WorkingViewSource::Imported { dataset_id }) => {
                !runs.iter().any(|run| run.dataset_id == dataset_id)
            }
            _ => false,
        })
        .map(VisualizationDocument::id)
        .collect();
    for view in gone {
        view_edits::forget(state, view);
    }
}

/// The working view `run` is drawn through, made the first time a run of
/// its plan or its deck, or the imported run itself, is shown.
fn ensure(state: &mut ResultsParts<'_>, shown: DatasetId) -> Option<ResultDocumentId> {
    let source = WorkingViewSource::of(retained_run(state.model, shown)?);
    if let Some(view) = view_of(state.results_reads(), source) {
        return Some(view);
    }
    // A run is drawn from the reader's ticks until it is digested.
    let digest = run_digest(state, shown)?;
    let run = retained_run(state.model, shown)?;
    let dataset = run_reference(run, digest).ok()?;
    let panes: Vec<WorkingPane> = run
        .analyses
        .iter()
        .filter_map(|analysis| {
            let mut pane = working_pane(run, analysis)?;
            pane.plotted = first_plotted(&state.results.session, run, analysis);
            Some(pane)
        })
        .collect();
    if panes.is_empty() {
        return None;
    }
    let tracking = match source {
        WorkingViewSource::Plan { plan_id } => {
            ResultDocumentTracking::for_plan(ResultDocumentTrackingMode::Latest, plan_id)
        }
        WorkingViewSource::Deck { .. } => ResultDocumentTracking::latest_of_deck(),
        WorkingViewSource::Imported { .. } => ResultDocumentTracking::pinned(),
    };
    let document = match VisualizationDocument::new_working_view(source, dataset, tracking, panes) {
        Ok(document) => document,
        Err(error) => {
            state.report_lasting_failure(
                MAKE_VIEW,
                VIEW_NOT_KEPT,
                VIEW_NOT_MADE.to_owned(),
                error.to_string(),
            );
            return None;
        }
    };
    match view_edits::create(state, document) {
        Ok(view) => {
            state.end_failure(MAKE_VIEW);
            Some(view)
        }
        Err(error) => {
            state.report_lasting_failure(
                MAKE_VIEW,
                VIEW_NOT_KEPT,
                VIEW_NOT_MADE.to_owned(),
                error.to_string(),
            );
            None
        }
    }
}

/// The pane a view draws `analysis` of `run` in, plotting nothing yet; `None`
/// for one no view draws.
fn working_pane(
    run: &SimulationRun,
    analysis: &crate::state::AnalysisResult,
) -> Option<WorkingPane> {
    let viewer = super::create_document::view_pane_viewer(analysis)?;
    Some(WorkingPane {
        title: analysis.label.clone(),
        kind: super::create_document::pane_kind(viewer.art),
        viewer_id: viewer.id.to_owned(),
        analysis_id: super::create_document::source_analysis_identity(run, analysis),
        plotted: Vec::new(),
    })
}

/// Plot on `view` the signals `run` plots (a plan's outputs marked Plot)
/// that the view has never drawn: an output a re-run adds, the outputs of
/// an analysis it adds, and the rest of a run whose first signals were shown
/// while it was still running. A signal the reader took off keeps its
/// hidden trace and stays off. The view does this of itself: no step of the
/// reader's to undo.
fn plot_marked_outputs(state: &mut ResultsParts<'_>, view: ResultDocumentId, shown: DatasetId) {
    let (Some(document), Some(run)) = (
        state.model.workspace.content.visualization_document(view),
        retained_run(state.model, shown),
    ) else {
        return;
    };
    let mut edits = Vec::new();
    for (index, _, pane_id) in bound_panes(document, run) {
        let reads_run = document.panes().iter().any(|pane| {
            pane.id == pane_id
                && pane
                    .binding
                    .is_some_and(|binding| binding.dataset.dataset_id == run.dataset_id)
        });
        if !reads_run {
            continue;
        }
        // The signals the run plots are looked up in the view, not every
        // signal the view draws gathered.
        let signals: Vec<String> = run.analyses[index]
            .waveforms
            .iter()
            .filter(|waveform| {
                waveform.visible && document.signal_drawn(pane_id, &waveform.name).is_none()
            })
            .map(|waveform| waveform.name.clone())
            .collect();
        if !signals.is_empty() {
            edits.push(DocumentEdit::SetSignalsPlotted {
                pane_id,
                signals,
                plotted: true,
            });
        }
    }
    if edits.is_empty() {
        return;
    }
    let revision = document.revision();
    let label = run.label.clone();
    match view_edits::apply_following(state, view, revision, edits) {
        Ok(_) => state.end_failure(PLOT_OUTPUTS),
        Err(error) => state.report_lasting_failure(
            PLOT_OUTPUTS,
            VIEW_NOT_KEPT,
            format!("Results could not plot what {label} plots, so the view is as it was."),
            error.to_string(),
        ),
    }
}

/// Give `view` the differences a two-net probe left for its plan's next run
/// while no run was shown, on each pane that reads `shown`, and let them
/// go. Until the view reads a run of the plan they wait.
fn take_in_next_run_expressions(
    state: &mut ResultsParts<'_>,
    view: ResultDocumentId,
    shown: DatasetId,
) {
    let Some(WorkingViewSource::Plan { plan_id }) =
        retained_run(state.model, shown).map(|run| WorkingViewSource::of(run))
    else {
        return;
    };
    let texts: Vec<String> = state
        .results
        .next_run_expressions
        .iter()
        .filter(|(plan, _)| *plan == plan_id)
        .map(|(_, text)| text.clone())
        .collect();
    if texts.is_empty() {
        return;
    }
    let Some(document) = state.model.workspace.content.visualization_document(view) else {
        return;
    };
    let mut reads_shown = false;
    let mut edits = Vec::new();
    for pane in document.panes() {
        let Some(binding) = pane
            .binding
            .filter(|binding| binding.dataset.dataset_id == shown)
        else {
            continue;
        };
        reads_shown = true;
        for text in &texts {
            if document
                .expression_traces()
                .iter()
                .any(|trace| trace.pane_id == pane.id && trace.text == *text)
            {
                continue;
            }
            edits.push(DocumentEdit::AddExpressionTrace(ExpressionTrace {
                pane_id: pane.id,
                text: text.clone(),
                datasets: vec![binding.dataset],
                unit: None,
                visible: true,
            }));
        }
    }
    if !reads_shown {
        return;
    }
    state
        .results
        .next_run_expressions
        .retain(|(plan, _)| *plan != plan_id);
    if edits.is_empty() {
        return;
    }
    let revision = document.revision();
    match view_edits::apply_following(state, view, revision, edits) {
        Ok(_) => state.end_failure(PLOT_DIFFERENCE),
        Err(error) => state.report_lasting_failure(
            PLOT_DIFFERENCE,
            VIEW_NOT_KEPT,
            "Results could not plot the probed difference, so the view is as it was.".to_owned(),
            error.to_string(),
        ),
    }
}

/// The signals Results plots of `analysis` of `run`, by name, in the run's
/// order: what the view draws of it, else what the run plots, with the
/// reader's ticks the view has not taken in yet.
pub(crate) fn shown_signals(
    state: ResultsReads<'_>,
    run: &SimulationRun,
    analysis: &crate::state::AnalysisResult,
) -> Vec<String> {
    let key = AnalysisPresentationKey::new(run.dataset_id, analysis);
    let set: HashMap<&str, bool> = state
        .results
        .session
        .waveform_visibility
        .iter()
        .filter(|(signal, _)| signal.analysis() == key)
        .map(|(signal, visible)| (signal.source_name(), *visible))
        .collect();
    let drawn = drawn_signals(state, run, analysis);
    analysis
        .waveforms
        .iter()
        .filter(|waveform| {
            set.get(waveform.name.as_str()).copied().unwrap_or_else(|| {
                drawn.as_ref().map_or(waveform.visible, |drawn| {
                    drawn.contains(&waveform.name.as_str())
                })
            })
        })
        .map(|waveform| waveform.name.clone())
        .collect()
}

/// The signals the view of `run` draws of `analysis`, or `None` when it has
/// no pane over it.
fn drawn_signals<'a>(
    state: ResultsReads<'a>,
    run: &SimulationRun,
    analysis: &crate::state::AnalysisResult,
) -> Option<Vec<&'a str>> {
    let view = view_of(state, WorkingViewSource::of(run))?;
    let document = state.model.workspace.content.visualization_document(view)?;
    let pane = document.pane_of_analysis(super::create_document::source_analysis_identity(
        run, analysis,
    ))?;
    Some(
        document
            .traces()
            .iter()
            .filter(|trace| trace.pane_id == pane.id && trace.visible)
            .map(crate::results::visualization_document::Trace::signal)
            .collect(),
    )
}

/// The signals a plan's first run plots: the outputs it marks for plotting,
/// and any the reader plotted or took off before the run was first shown
/// (from a deck's Plot command, say).
fn first_plotted(
    session: &rspice_results_ui::session::ResultViewerState,
    run: &SimulationRun,
    analysis: &crate::state::AnalysisResult,
) -> Vec<String> {
    let key = AnalysisPresentationKey::new(run.dataset_id, analysis);
    // What the reader set of the analysis, by signal: a signal with nothing
    // set plots as the run plots it.
    let set: HashMap<&str, bool> = session
        .waveform_visibility
        .iter()
        .filter(|(signal, _)| signal.analysis() == key)
        .map(|(signal, visible)| (signal.source_name(), *visible))
        .collect();
    analysis
        .waveforms
        .iter()
        .filter(|waveform| {
            set.get(waveform.name.as_str())
                .copied()
                .unwrap_or(waveform.visible)
        })
        .map(|waveform| waveform.name.clone())
        .collect()
}

/// `run` as a view reads it: by identity and digest, and every analysis it
/// solved. The view lists none of its signals, so a run of any size has one.
pub(super) fn run_reference(
    run: &SimulationRun,
    digest: crate::product::ContentDigest,
) -> Result<SourceDataset, crate::results::visualization_document::VisualizationError> {
    let analyses = run
        .analyses
        .iter()
        .map(|analysis| super::create_document::run_source_analysis(run, analysis))
        .collect();
    SourceDataset::run_reference(
        DatasetBinding::new(run.dataset_id, digest),
        super::create_document::reference_run_label(run),
        analyses,
    )
}

/// The newest retained run of `source`.
pub(crate) fn newest_run_of(
    model: &crate::workbench::app_state::Model,
    source: WorkingViewSource,
) -> Option<&SimulationRun> {
    model
        .simulation
        .retained
        .runs
        .iter()
        .filter(|run| WorkingViewSource::of(run) == source)
        .max_by_key(|run| run.id)
}

/// A plan or a deck that runs again shows its new run, as Assembler's
/// Results tab turns to the history a run makes: a view kept on an earlier
/// run follows the newest again once the newest is the run shown. The view
/// changes itself here, so the reader has no step to undo.
fn follow_a_new_run(state: &mut ResultsParts<'_>, view: ResultDocumentId, shown: DatasetId) {
    let Some(source) = retained_run(state.model, shown).map(|run| WorkingViewSource::of(run))
    else {
        return;
    };
    if !source.is_run_again() {
        return;
    }
    let Some(document) = state.model.workspace.content.visualization_document(view) else {
        return;
    };
    let mut tracking = document.tracking();
    let reads_shown = document
        .panes()
        .iter()
        .filter_map(|pane| pane.binding)
        .any(|binding| binding.dataset.dataset_id == shown);
    if tracking.mode != ResultDocumentTrackingMode::Pinned
        || reads_shown
        || newest_run_of(state.model, source).map(|run| run.dataset_id) != Some(shown)
    {
        return;
    }
    tracking.mode = ResultDocumentTrackingMode::Latest;
    let revision = document.revision();
    match view_edits::apply_following(
        state,
        view,
        revision,
        vec![DocumentEdit::SetTracking(tracking)],
    ) {
        Ok(_) => state.end_failure(FOLLOW_RUN),
        Err(error) => {
            let label = retained_run(state.model, shown)
                .map_or_else(|| "the newest run".to_owned(), |run| run.label.clone());
            state.report_lasting_failure(
                FOLLOW_RUN,
                VIEW_NOT_KEPT,
                format!(
                    "Results could not follow {label}, so the view still shows the run it showed."
                ),
                error.to_string(),
            );
        }
    }
}

/// Move a view that follows its plan or its deck onto the newest run of it.
fn follow(state: &mut ResultsParts<'_>, view: ResultDocumentId, shown: DatasetId) {
    let Some(source) = retained_run(state.model, shown).map(|run| WorkingViewSource::of(run))
    else {
        return;
    };
    let Some(document) = state.model.workspace.content.visualization_document(view) else {
        return;
    };
    if document.tracking().mode != ResultDocumentTrackingMode::Latest {
        return;
    }
    let Some(newest) = newest_run_of(state.model, source).map(|run| run.dataset_id) else {
        return;
    };
    show_run(state, view, newest);
}

/// Read `run` again through `view` when the view reads it and it grew since
/// (it was shown while still running), whether the view follows its plan or
/// stays on this run.
fn reread_grown(state: &mut ResultsParts<'_>, view: ResultDocumentId, run: DatasetId) {
    let reads_run = state
        .model
        .workspace
        .content
        .visualization_document(view)
        .is_some_and(|document| {
            document
                .panes()
                .iter()
                .filter_map(|pane| pane.binding)
                .any(|binding| binding.dataset.dataset_id == run)
        });
    if reads_run {
        show_run(state, view, run);
    }
}

/// Read `run` through `view`: each pane onto the analysis of `run` that
/// answers to its own, and a pane for each analysis of `run` that answers to
/// none.
fn show_run(state: &mut ResultsParts<'_>, view: ResultDocumentId, dataset: DatasetId) {
    let Some(terminal) = retained_run(state.model, dataset).map(|run| run.lifecycle.is_terminal())
    else {
        return;
    };
    let finished = if terminal {
        state.results.read_while_running.remove(&dataset)
    } else {
        state.results.read_while_running.insert(dataset);
        false
    };
    let (Some(document), Some(run)) = (
        state.model.workspace.content.visualization_document(view),
        retained_run(state.model, dataset),
    ) else {
        return;
    };
    let reads_run = document
        .panes()
        .iter()
        .filter_map(|pane| pane.binding)
        .any(|binding| binding.dataset.dataset_id == run.dataset_id);
    // The run the view reads grew since the view last read it: it was shown
    // while still running, and has analyses now that it had not then, or it
    // finished with samples it had not then. A signal it gained needs no
    // reading: the view names the signals it plots, not the run's list.
    let held = document
        .datasets()
        .iter()
        .find(|dataset| dataset.binding().dataset_id == run.dataset_id)
        .map(|held| {
            let analyses_changed = held.run_source().is_none_or(|source| {
                run.analyses.iter().any(|analysis| {
                    source
                        .analysis(super::create_document::source_analysis_identity(
                            run, analysis,
                        ))
                        .is_none()
                })
            });
            (analyses_changed, held.binding().content_digest)
        });
    let drawn = drawn_analyses(document, run);
    let missing = run.analyses.iter().any(|analysis| {
        super::create_document::view_pane_viewer(analysis).is_some()
            && !drawn.contains(&super::create_document::source_analysis_identity(
                run, analysis,
            ))
    });
    let analyses_changed = reads_run && held.is_some_and(|(changed, _)| changed);
    if reads_run && !missing && !analyses_changed && !finished {
        return;
    }
    // The run as it stands is read by its digest: one still being digested
    // is read once it is, and a finished one counts as finished till then.
    let Some(digest) = run_digest(state, dataset) else {
        if finished {
            state.results.read_while_running.insert(dataset);
        }
        return;
    };
    let grown =
        analyses_changed || (reads_run && finished && held.is_some_and(|(_, held)| held != digest));
    if reads_run && !missing && !grown {
        return;
    }
    let (Some(document), Some(run)) = (
        state.model.workspace.content.visualization_document(view),
        retained_run(state.model, dataset),
    ) else {
        return;
    };
    let answers = answers_in(state.results_reads(), document, run);
    let mut drawn = drawn_analyses(document, run);
    drawn.extend(answers.iter().map(|answer| answer.next));
    let panes: Vec<WorkingPane> = run
        .analyses
        .iter()
        .filter_map(|analysis| working_pane(run, analysis))
        .filter(|pane| !drawn.contains(&pane.analysis_id))
        .collect();
    let revision = document.revision();
    let Ok(next) = run_reference(run, digest) else {
        return;
    };
    let binding = next.binding();
    let mut edits = vec![DocumentEdit::FollowRun {
        next,
        analyses: answers,
    }];
    if !panes.is_empty() {
        edits.push(DocumentEdit::AddViewPanes {
            dataset: binding,
            panes,
        });
    }
    let label = run.label.clone();
    match view_edits::apply(state, view, revision, edits) {
        Ok(_) => state.end_failure(MOVE_VIEW),
        Err(error) => state.report_lasting_failure(
            MOVE_VIEW,
            VIEW_NOT_KEPT,
            format!(
                "Results could not move the view onto {label}, so the view still shows the run \
                 it showed."
            ),
            error.to_string(),
        ),
    }
}

/// Choose the run `view` reads and show it: `Some` keeps the view on that
/// run, `None` makes it follow the newest run of its plan or deck again.
pub fn choose_run(
    state: &mut ResultsParts<'_>,
    view: ResultDocumentId,
    run: Option<DatasetId>,
) -> Result<(), String> {
    let document = state
        .model
        .workspace
        .content
        .visualization_document(view)
        .ok_or_else(|| "The view is no longer in the project.".to_owned())?;
    let source = document
        .working_view()
        .ok_or_else(|| "Only a working view chooses its run.".to_owned())?;
    let mut tracking = document.tracking();
    let target = match run {
        Some(dataset_id) => state
            .model
            .simulation
            .retained
            .runs
            .iter()
            .find(|run| run.dataset_id == dataset_id && WorkingViewSource::of(run) == source)
            .map(|run| run.dataset_id)
            .ok_or_else(|| "That run is not one of this view's.".to_owned())?,
        None => newest_run_of(state.model, source)
            .map(|run| run.dataset_id)
            .ok_or_else(|| "There is no run in the history for the view to follow.".to_owned())?,
    };
    if source.is_run_again() {
        tracking.mode = if run.is_some() {
            ResultDocumentTrackingMode::Pinned
        } else {
            ResultDocumentTrackingMode::Latest
        };
        if tracking != document.tracking() {
            let revision = document.revision();
            view_edits::apply(
                state,
                view,
                revision,
                vec![DocumentEdit::SetTracking(tracking)],
            )
            .map_err(|error| error.to_string())?;
        }
    }
    show_run(state, view, target);
    let simulation = &mut state.model.simulation;
    if let Some(index) = simulation
        .retained
        .runs
        .iter()
        .position(|run| run.dataset_id == target)
    {
        simulation.select_run(index);
        super::open_shown_run(state);
    }
    Ok(())
}

/// Save the working view `view` as a document named `title`, copied whole:
/// its hidden traces, markers, axes and expressions, and whether it follows
/// its plan's newest run or stays on the run it shows. What the reader did in
/// the quick view since it last drew is kept in the view first.
pub fn save_as_document(
    state: &mut ResultsParts<'_>,
    view: ResultDocumentId,
    title: &str,
) -> Result<ResultDocumentId, String> {
    capture(state);
    let saved = state
        .model
        .workspace
        .content
        .visualization_document(view)
        .ok_or_else(|| "The view is no longer in the project.".to_owned())?
        .saved_copy(title.trim())
        .map_err(|error| error.to_string())?;
    view_edits::create(state, saved).map_err(|error| error.to_string())
}

/// The analyses of `run` and the panes of `view` that draw them.
fn bound_panes(
    document: &VisualizationDocument,
    run: &SimulationRun,
) -> Vec<(usize, AnalysisPresentationKey, PaneId)> {
    run.analyses
        .iter()
        .enumerate()
        .filter_map(|(index, analysis)| {
            let pane = document.pane_of_analysis(
                super::create_document::source_analysis_identity(run, analysis),
            )?;
            Some((
                index,
                AnalysisPresentationKey::new(run.dataset_id, analysis),
                pane.id,
            ))
        })
        .collect()
}

/// The retained run `dataset`, borrowed where it is kept.
pub(super) fn retained_run(
    model: &rspice_app_state::workbench::app_state::model::Model,
    dataset: DatasetId,
) -> Option<&SimulationRun> {
    model
        .simulation
        .retained
        .runs
        .iter()
        .find(|run| run.dataset_id == dataset)
}

/// Draw the retained run `dataset` from `view`. The first time, or once the
/// run history changed, each pane is drawn whole; after that only what the
/// view changed since the quick view last drew it, and what the reader
/// changed that the view may not have taken. A frame in which neither
/// changed draws nothing.
fn project(state: &mut ResultsParts<'_>, view: ResultDocumentId, dataset: DatasetId) {
    // What is drawn from the view again waits for the traces being made
    // for it, which the quick view draws already.
    if state.results.working_view_plotting.view().is_some()
        && !drawn_as_it_stands(state.results_reads(), view, dataset)
    {
        settle(state);
    }
    let runs = state.model.simulation.retained.runs.revision();
    let viewer = state.results.session.viewer;
    let Some(document) = state.model.workspace.content.visualization_document(view) else {
        return;
    };
    let generation = document.generation();
    let held =
        state.results.working_view.as_deref().filter(|binding| {
            binding.view == view && binding.dataset == dataset && !binding.redraw
        });
    // A run that grew since the view was drawn over it, as a run does when
    // it finishes, is drawn from what changed while it gives each pane the
    // analysis, and each signal the name, place and default, it gave them.
    let signals = match held {
        Some(binding) if binding.runs == runs => binding.signals,
        _ => retained_run(state.model, dataset).map(|run| run_drawn_as(document, run)),
    };
    let drawn = held.filter(|binding| {
        binding.runs == runs || (binding.signals.is_some() && binding.signals == signals)
    });
    let as_it_stands = drawn.filter(|binding| {
        binding.generation == generation && binding.retake.is_none() && !binding.remark
    });
    let mut sheets = as_it_stands.map_or_else(Vec::new, |binding| binding.unplaced.clone());
    if as_it_stands.is_some() && (sheets.is_empty() || sheets.contains(&viewer)) {
        let results = &mut *state.results;
        if let Some(binding) = results.working_view.as_deref_mut() {
            binding.runs = runs;
            binding.signals = signals;
            let session = &mut results.session;
            let panes = binding
                .keys
                .iter()
                .map(|&(analysis, pane_id)| PersistentPaneContext {
                    document_id: view,
                    pane_id,
                    analysis,
                });
            if !session.working_view_panes.iter().copied().eq(panes.clone()) {
                session.working_view_panes = panes.collect();
            }
        }
        return;
    }
    // A change of more signals than a frame draws besides making it, as a
    // step of a bulk tick is, is drawn on the frame after the one that
    // made it.
    let many = drawn.is_some_and(|binding| {
        document
            .signals_changed_count_since(binding.generation)
            .is_some_and(|count| count > FRAME_TICKS)
    });
    let slot = &mut state.results.working_view_plotting;
    if many && !std::mem::replace(&mut slot.draw_waits, true) {
        if let Some(ctx) = &slot.waker {
            ctx.request_repaint();
        }
        return;
    }
    slot.draw_waits = false;
    // The reader's change drawn again is taken from the binding, which is
    // made anew below, so the names it holds are read, not copied.
    let drawn = drawn.map(|binding| (binding.generation, binding.keys.clone()));
    let retake = state
        .results
        .working_view
        .as_deref_mut()
        .and_then(|binding| binding.retake.take())
        .filter(|_| drawn.is_some())
        .unwrap_or_default();
    // The signals each pane drawn before draws again, with their traces
    // where the view's change read them; a pane it does not name is drawn
    // whole.
    let again: Option<HashMap<PaneId, Vec<DrawnAgain<'_>>>> =
        drawn.as_ref().and_then(|(drawn, keys)| {
            let changed = document.signal_traces_changed_since(*drawn)?;
            let mut again: HashMap<PaneId, Vec<DrawnAgain<'_>>> = keys
                .iter()
                .map(|&(_, pane_id)| (pane_id, Vec::new()))
                .collect();
            for (pane_id, signal, traces) in changed {
                if let Some(signals) = again.get_mut(&pane_id) {
                    signals.push((signal, Some(traces)));
                }
            }
            for tick in &retake {
                if let Some((_, pane_id)) = keys.iter().find(|(key, _)| *key == tick.analysis())
                    && let Some(signals) = again.get_mut(pane_id)
                {
                    signals.push((tick.source_name(), None));
                }
            }
            Some(again)
        });
    // A pane of event lanes draws its lanes again where the view changed
    // them, or an event net they list, or the reader's change is retaken.
    let lanes_again = drawn
        .as_ref()
        .is_none_or(|(drawn, _)| document.event_lanes_changed_since(*drawn) != Some(false));
    let retaken: Vec<AnalysisPresentationKey> = retake
        .iter()
        .map(SourceWaveformPresentationKey::analysis)
        .collect();
    // The run is borrowed where it is kept, not copied: a copy is every
    // signal's name.
    let Some(run) = retained_run(state.model, dataset) else {
        return;
    };
    let panes = bound_panes(document, run);
    let previous = state
        .results
        .working_view
        .as_ref()
        .map(|binding| binding.view);
    if previous != Some(view) {
        project_cursors(
            &mut state.results.session,
            document,
            &panes,
            previous.is_some(),
        );
    }
    // Where each marker drawn from the view sits, while the view is drawn
    // from what changed.
    let anchors: HashMap<
        crate::results::visualization_document::MarkerId,
        (AnalysisPresentationKey, super::WaveformPresentationKey),
    > = match again {
        Some(_) => state
            .results
            .session
            .document_markers
            .iter()
            .filter(|marker| marker.document_id == view)
            .map(|marker| (marker.retained_id, (marker.analysis, marker.anchor.clone())))
            .collect(),
        None => HashMap::new(),
    };
    let mut markers = Vec::new();
    let mut notes = Vec::new();
    for &(index, key, pane_id) in &panes {
        let analysis = &run.analyses[index];
        let Some(pane) = document.panes().iter().find(|pane| pane.id == pane_id) else {
            continue;
        };
        let events = lanes::has_event_lanes(analysis);
        let event_names = || {
            let index = state
                .results
                .session
                .signal_indices
                .index(&runs, key, &analysis.data);
            lanes::EventNames::of(analysis, index.as_deref())
        };
        let names = match again.as_ref().and_then(|again| again.get(&pane_id)) {
            Some(signals) => {
                let names = (events
                    && (lanes_again
                        || retaken.contains(&key)
                        || signals.iter().any(|(signal, _)| is_event_net(signal))))
                .then(event_names)
                .flatten();
                project_signals(
                    state.results,
                    &runs,
                    document,
                    key,
                    pane_id,
                    analysis,
                    signals,
                );
                if let Some(names) = &names {
                    project_history_nets(state.results, document, key, pane_id, names);
                }
                names
            }
            None => {
                let names = events.then(event_names).flatten();
                project_traces(
                    state.results,
                    &runs,
                    document,
                    key,
                    pane_id,
                    analysis,
                    names.as_ref(),
                );
                names
            }
        };

        let held: Vec<_> = document
            .expression_traces()
            .iter()
            .filter(|trace| trace.pane_id == pane_id)
            .collect();
        state.results.session.project_document_expressions(
            key,
            index,
            held.iter()
                .map(|trace| ExprTrace {
                    text: trace.text.clone(),
                    complex_policy: crate::state::ComplexExpressionPolicy::Rectangular,
                    visible: trace.visible,
                })
                .collect(),
            held.iter()
                .filter_map(|trace| Some((trace.text.clone(), trace.unit.clone()?)))
                .collect(),
        );
        if let Some(names) = names {
            let session = &mut state.results.session;
            let layout =
                lanes::projected_layout(document, pane_id, &names, session.event_lanes.get(&key));
            if session.event_lanes.get(&key) != Some(&layout) {
                session.event_lanes.insert(key, layout);
            }
        }
        let axes: Vec<_> = document
            .axes()
            .iter()
            .filter(|axis| axis.pane_id == pane_id)
            .collect();
        if let Some(axis) = axes
            .iter()
            .find(|axis| axis.orientation == AxisOrientation::Horizontal)
        {
            state.results.session.project_document_x_scale(
                key,
                if axis.scale == AxisScale::Logarithmic {
                    XScale::Log10
                } else {
                    XScale::Linear
                },
            );
        }
        state.results.session.project_document_xy_strips(
            key,
            document
                .xy_plots()
                .iter()
                .filter(|plot| plot.pane_id == pane_id)
                .map(|plot| DocumentXyPlot {
                    unit: plot.unit.clone(),
                    abscissa: plot.abscissa.clone(),
                    sweep_range: plot.sweep_range.map(|range| (range.minimum, range.maximum)),
                    follow_view: plot.follow_sweep_view,
                    log_x: plot.log_abscissa,
                })
                .collect(),
        );
        let session = &mut state.results.session;
        // A unit axis the view records has the scale the reader left it on.
        session.log_y_settled.extend(
            axes.iter()
                .filter(|axis| axis.orientation == AxisOrientation::VerticalLeft)
                .filter_map(|axis| {
                    Some(WavePanePresentationKey {
                        analysis: key,
                        unit: pane_unit(axis.unit.as_deref()?).to_owned(),
                    })
                }),
        );
        session.log_y_panes.retain(|pane| pane.analysis != key);
        session.log_y_panes.extend(
            axes.iter()
                .filter(|axis| {
                    axis.orientation == AxisOrientation::VerticalLeft
                        && axis.scale == AxisScale::Logarithmic
                })
                .filter_map(|axis| {
                    Some(WavePanePresentationKey {
                        analysis: key,
                        unit: pane_unit(axis.unit.as_deref()?).to_owned(),
                    })
                }),
        );
        if pane.hidden {
            session.hidden_strips.insert(key);
        } else {
            session.hidden_strips.remove(&key);
        }
        readout_pins::project(&mut session.readout_pins, document, key, pane_id);
        sheet_settings::project(&mut session.sheet_settings, document, key, pane_id);
        if pane.strips.is_empty() {
            session.strip_layouts.remove(&key);
        } else if session.strip_layouts.get(&key) != Some(&pane.strips) {
            session.strip_layouts.insert(key, pane.strips.clone());
        }
        // The family slice and the maximized strip are the view's too.
        match &pane.family_policy {
            Some(policy) if session.family_policies.get(&key) != Some(policy) => {
                session.family_policies.insert(key, policy.clone());
            }
            Some(_) => {}
            None => {
                session.family_policies.remove(&key);
            }
        }
        if pane.maximized {
            session.maximized_strip = Some(key);
        } else if session.maximized_strip == Some(key) {
            session.maximized_strip = None;
        }

        for marker in document
            .markers()
            .iter()
            .filter(|marker| marker.pane_id == pane_id)
        {
            let TypedValue::Real(x) = &marker.coordinate else {
                continue;
            };
            if let Some(anchor) = super::marker_curve::anchor(key, &marker.on) {
                let name = super::marker_curve::name(&state.model.simulation, key, &anchor);
                markers.push(MarkerAt {
                    index,
                    pane_id,
                    retained_id: marker.id,
                    drawn: true,
                    signal: anchor.trace.source_name.clone(),
                    trace_name: name,
                    x: *x,
                    kind: marker.kind,
                    note: super::marker_note(&marker.label, &anchor.trace.source_name),
                    sits: Some((key, anchor)),
                });
                continue;
            }
            let trace = marker.on.trace().and_then(|trace| document.trace(trace));
            let Some(trace) = trace else {
                continue;
            };
            if trace.pane_id != pane_id {
                continue;
            }
            let signal = trace.signal();
            markers.push(MarkerAt {
                index,
                pane_id,
                retained_id: marker.id,
                drawn: document.signal_drawn(pane_id, signal) == Some(true),
                signal: signal.to_owned(),
                trace_name: trace.label.clone(),
                x: *x,
                kind: marker.kind,
                note: super::marker_note(&marker.label, &trace.label),
                sits: None,
            });
        }
        // A note is taken with the trace it stands on, to be drawn once
        // the strip models can be read.
        for annotation in document
            .annotations()
            .iter()
            .filter(|annotation| annotation.pane_id == pane_id)
        {
            let trace = match &annotation.anchor {
                AnnotationAnchor::Trace { trace_id, .. } => document
                    .trace(*trace_id)
                    .filter(|trace| trace.pane_id == pane_id)
                    .cloned(),
                _ => None,
            };
            notes.push((index, key, pane_id, annotation.clone(), trace));
        }
    }
    // A marker's anchor is read through the strip models, which may be
    // built as it is read, once every pane is drawn. A marker on a trace
    // that is not drawn has nothing to sit on. One drawn before on the same
    // signal sits where it sat while its signal is drawn, so a change of the
    // view builds no models for the markers it left alone.
    let mut unplaced = false;
    let mut anchored = Vec::with_capacity(markers.len());
    for marker in markers {
        let held = marker.sits.as_ref().or_else(|| {
            let held = anchors.get(&marker.retained_id);
            held.filter(|(_, anchor)| anchor.trace.source_name == marker.signal)
        });
        let sits = match held {
            Some(held) => marker.drawn.then(|| held.clone()),
            None => {
                let sits =
                    super::waves::source_waveform_anchor_in(state, marker.index, &marker.signal);
                unplaced |= sits.is_none();
                sits
            }
        };
        let Some((analysis, anchor)) = sits else {
            continue;
        };
        anchored.push(DocumentMarker {
            document_id: view,
            pane_id: marker.pane_id,
            retained_id: marker.retained_id,
            analysis,
            anchor,
            trace_name: marker.trace_name,
            x: marker.x,
            kind: super::marker_kind_of_retained(marker.kind),
            note: marker.note,
        });
    }
    // A note on a trace stands on its drawn curve, read through the strip
    // models as a marker's anchor is, once every pane is drawn.
    let notes: Vec<_> = notes
        .into_iter()
        .filter_map(|(index, key, pane_id, annotation, trace)| {
            let trace: Vec<_> = trace.iter().collect();
            super::notes::document_note((view, pane_id, key), &annotation, &trace, |trace| {
                let stands = super::waves::source_waveform_anchor_in(state, index, trace.signal());
                unplaced |= stands.is_none();
                stands
            })
        })
        .collect();
    if unplaced {
        sheets.push(viewer);
    } else {
        sheets.clear();
    }
    let session = &mut state.results.session;
    session.project_document_markers(DrawnPanes::All, anchored);
    session.project_document_notes(DrawnPanes::All, notes);
    session.working_view_panes = panes
        .iter()
        .map(|&(_, analysis, pane_id)| PersistentPaneContext {
            document_id: view,
            pane_id,
            analysis,
        })
        .collect();
    let moved = session.keep_zoom_with_panes();
    if !moved.is_empty() {
        super::view_history::follow_analyses(&mut state.results.view_histories, &moved);
    }
    let keys: Vec<_> = panes.iter().map(|&(_, key, pane)| (key, pane)).collect();
    let scratch = scratch_of(state.results_reads(), &keys);
    state.results.working_view = Some(Box::new(QuickViewBinding {
        view,
        dataset,
        keys,
        scratch,
        generation,
        runs,
        signals,
        redraw: false,
        retake: None,
        remark: false,
        unplaced: sheets,
    }));
}

/// What drawing the view reads of `run` besides the view, as one number:
/// the analysis each pane draws, each signal's name, place and whether the
/// run plots it, and the nets and buses an event history names.
fn run_drawn_as(document: &VisualizationDocument, run: &SimulationRun) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    for (index, key, pane_id) in bound_panes(document, run) {
        let analysis = &run.analyses[index];
        (index, key, pane_id.get()).hash(&mut hasher);
        analysis.waveforms.len().hash(&mut hasher);
        for waveform in &analysis.waveforms {
            waveform.name.hash(&mut hasher);
            waveform.visible.hash(&mut hasher);
        }
        if let Some(rspice_results::analysis_payload::AnalysisResultPayload::TransientEvents {
            digital_traces,
            real_traces,
            digital_buses,
            ..
        }) = analysis.result_payload.as_ref()
        {
            digital_traces.len().hash(&mut hasher);
            for trace in digital_traces {
                trace.node_name.hash(&mut hasher);
            }
            real_traces.len().hash(&mut hasher);
            for trace in real_traces {
                trace.node_name.hash(&mut hasher);
            }
            digital_buses.len().hash(&mut hasher);
            for bus in digital_buses {
                (&bus.name, bus.msb, bus.lsb, &bus.members).hash(&mut hasher);
            }
        }
    }
    hasher.finish()
}

/// Whether the quick view draws `view` over the retained run `dataset` as
/// the view stands, with nothing of the reader's to draw from it again.
fn drawn_as_it_stands(state: ResultsReads<'_>, view: ResultDocumentId, dataset: DatasetId) -> bool {
    let Some(document) = state.model.workspace.content.visualization_document(view) else {
        return false;
    };
    state
        .results
        .working_view
        .as_deref()
        .is_some_and(|binding| {
            binding.view == view
                && binding.dataset == dataset
                && binding.runs == state.model.simulation.retained.runs.revision()
                && !binding.redraw
                && binding.generation == document.generation()
                && binding.retake.is_none()
        })
}

/// A marker of the view, read off it before its anchor is.
struct MarkerAt {
    index: usize,
    pane_id: PaneId,
    retained_id: crate::results::visualization_document::MarkerId,
    /// Whether the view draws its signal: every trace of it shown.
    drawn: bool,
    /// Where it stands when its curve is no trace of the pane.
    sits: Option<(AnalysisPresentationKey, super::WaveformPresentationKey)>,
    signal: String,
    trace_name: String,
    x: f64,
    kind: crate::results::visualization_document::PlotMarkerKind,
    note: String,
}

/// Draw each signal pane `pane_id` draws as the view holds it: whether it
/// is shown, its colour and its look.
fn project_traces(
    results: &mut super::ResultsState,
    runs: &crate::state::RunHistoryRevision,
    document: &VisualizationDocument,
    key: AnalysisPresentationKey,
    pane_id: PaneId,
    analysis: &crate::state::AnalysisResult,
    names: Option<&lanes::EventNames>,
) {
    let traces: Vec<_> = document
        .traces()
        .iter()
        .filter(|trace| trace.pane_id == pane_id)
        .collect();
    // Each signal the pane draws, and whether every trace of it is shown.
    let mut drawn = HashMap::<&str, bool>::new();
    for trace in &traces {
        *drawn.entry(trace.signal()).or_insert(true) &= trace.visible;
    }
    let entry = |waveform: &crate::state::RetainedTrace| {
        let plotted = drawn.get(waveform.name.as_str()).copied().unwrap_or(false);
        (waveform.name.clone(), waveform.visible, plotted)
    };
    // Only a signal the pane draws or the dataset plots can be plotted
    // other than where its dataset put it, so with the analysis indexed
    // only those columns are read, not a million.
    let mut visibility: Vec<(String, bool, bool)> =
        match results
            .session
            .signal_indices
            .index(runs, key, &analysis.data)
        {
            Some(index) => {
                let mut columns = index.plotted().to_vec();
                for name in drawn.keys() {
                    columns.extend(index.columns_named(&analysis.data, name));
                }
                columns.sort_unstable();
                columns.dedup();
                columns
                    .into_iter()
                    .map(|column| entry(&analysis.waveforms[column]))
                    .collect()
            }
            None => analysis.waveforms.iter().map(entry).collect(),
        };
    if let Some(names) = names {
        let listed = lanes::plotted_history_nets(document, pane_id, names);
        for name in names.history_only() {
            let plotted = listed.as_ref().map_or_else(
                || {
                    results
                        .session
                        .waveform_visibility(&SourceWaveformPresentationKey::new(key, name), false)
                },
                |listed| listed.contains(name),
            );
            visibility.push((name.clone(), false, plotted));
        }
    }
    results.project_waveform_visibility(key, visibility);
    results.project_waveform_colors(
        key,
        traces
            .iter()
            .filter_map(|trace| Some((trace.signal().to_owned(), trace.color?))),
    );
    results.project_waveform_looks(
        key,
        traces
            .iter()
            .map(|trace| super::trace_style::look_of(trace)),
    );
}

/// A signal a pane draws again, with every trace of the pane reading it
/// when the view's change read them, or `None` for them to be looked up.
type DrawnAgain<'a> = (
    &'a str,
    Option<Vec<&'a crate::results::visualization_document::Trace>>,
);

/// Draw `signals` of pane `pane_id` as the view holds them, as
/// [`project_traces`] draws every signal of the pane: whether each is
/// shown, its colour and its look, read from its own traces alone.
fn project_signals(
    results: &mut super::ResultsState,
    runs: &crate::state::RunHistoryRevision,
    document: &VisualizationDocument,
    key: AnalysisPresentationKey,
    pane_id: PaneId,
    analysis: &crate::state::AnalysisResult,
    signals: &[DrawnAgain<'_>],
) {
    if signals.is_empty() {
        return;
    }
    let names: Vec<&str> = signals.iter().map(|(signal, _)| *signal).collect();
    let columns = match results
        .session
        .signal_indices
        .index(runs, key, &analysis.data)
    {
        Some(index) => index.first_columns(&analysis.data, &names),
        None => {
            let mut found: HashMap<&str, Option<usize>> =
                names.iter().map(|name| (*name, None)).collect();
            for (column, waveform) in analysis.waveforms.iter().enumerate() {
                if let Some(first) = found.get_mut(waveform.name.as_str()) {
                    first.get_or_insert(column);
                }
            }
            names.iter().map(|name| found[name]).collect()
        }
    };
    for (&(signal, ref traces), column) in signals.iter().zip(columns) {
        let looked_up;
        let traces = match traces {
            Some(traces) => traces,
            None => {
                looked_up = document.traces_reading(pane_id, signal);
                &looked_up
            }
        };
        // One pass over the signal's traces: whether each shows, and the
        // colour and look of the last that has one.
        let mut held = false;
        let mut shown = true;
        let mut color = None;
        let mut look = None;
        for trace in traces {
            held = true;
            shown &= trace.visible;
            color = trace.color.or(color);
            let drawn = super::trace_style::trace_look(trace);
            if drawn != rspice_results_ui::session::WaveformLook::default() {
                look = Some(drawn);
            }
        }
        let presentation = SourceWaveformPresentationKey::new(key, signal);
        if let Some(column) = column {
            let dataset_default = analysis.waveforms[column].visible;
            let plotted = held && shown;
            results.project_waveform_visible(
                &presentation,
                (plotted != dataset_default).then_some(plotted),
            );
        }
        // A colour or look none is held for, and none drawn, is not looked
        // up.
        if color.is_some() || !results.session.waveform_colors.is_empty() {
            results.draw_waveform_color(&presentation, color);
        }
        if look.is_some() || !results.session.waveform_looks.is_empty() {
            results.draw_waveform_look(&presentation, look.unwrap_or_default());
        }
    }
}

/// Whether `signal` names an event net, the `D()` or `E()` column or
/// history of one, which a pane's event lanes may list.
fn is_event_net(signal: &str) -> bool {
    signal.starts_with("D(") || signal.starts_with("E(")
}

/// Draw the nets `names` keeps only as history on pane `pane_id` as the
/// view lists them; while the pane lists no lanes, the reader's choice
/// stands.
fn project_history_nets(
    results: &mut super::ResultsState,
    document: &VisualizationDocument,
    key: AnalysisPresentationKey,
    pane_id: PaneId,
    names: &lanes::EventNames,
) {
    let Some(listed) = lanes::plotted_history_nets(document, pane_id, names) else {
        return;
    };
    for name in names.history_only() {
        results.project_waveform_visible(
            &SourceWaveformPresentationKey::new(key, name),
            listed.contains(name).then_some(true),
        );
    }
}

/// The drawing state of the strips `keys` name, besides the ticks.
fn scratch_of(state: ResultsReads<'_>, keys: &[(AnalysisPresentationKey, PaneId)]) -> ViewScratch {
    let session = &state.results.session;
    let shown = |analysis: &AnalysisPresentationKey| keys.iter().any(|(key, _)| key == analysis);
    ViewScratch {
        expressions: session
            .analysis_exprs
            .iter()
            .filter(|(key, _)| shown(key))
            .map(|(key, traces)| (*key, traces.clone()))
            .collect(),
        units: session
            .expression_units
            .iter()
            .filter(|((key, _), _)| shown(key))
            .map(|(key, unit)| (key.clone(), unit.clone()))
            .collect(),
        x_scales: session
            .x_scales
            .iter()
            .filter(|(key, _)| shown(key))
            .map(|(key, scale)| (*key, *scale))
            .collect(),
        xy_strips: session
            .xy_strips
            .iter()
            .filter(|strip| shown(&strip.analysis))
            .cloned()
            .collect(),
        log_y: session
            .log_y_panes
            .iter()
            .filter(|pane| shown(&pane.analysis))
            .cloned()
            .collect(),
        hidden: session
            .hidden_strips
            .iter()
            .copied()
            .filter(|key| shown(key))
            .collect(),
        lanes: session
            .event_lanes
            .iter()
            .filter(|(key, _)| shown(key))
            .map(|(key, layout)| (*key, layout.clone()))
            .collect(),
        pins: readout_pins::scratch(&session.readout_pins, keys),
        settings: sheet_settings::scratch(&session.sheet_settings, keys),
        strips: session
            .strip_layouts
            .iter()
            .filter(|(key, _)| shown(key))
            .map(|(key, strips)| (*key, strips.clone()))
            .collect(),
        family: session
            .family_policies
            .iter()
            .filter(|(key, _)| shown(key))
            .map(|(key, policy)| (*key, policy.clone()))
            .collect(),
        maximized: session.maximized_strip.filter(|key| shown(key)),
        cursors: cursor_scratch(session),
    }
}

/// Whether the drawing state of `binding`'s strips, besides the ticks, is
/// still what the quick view left: compared where it stands, copying none.
fn scratch_holds(state: ResultsReads<'_>, binding: &QuickViewBinding) -> bool {
    let session = &state.results.session;
    let scratch = &binding.scratch;
    let shown =
        |analysis: &AnalysisPresentationKey| binding.keys.iter().any(|(key, _)| key == analysis);
    same_entries(&session.analysis_exprs, &scratch.expressions, shown)
        && same_entries(&session.expression_units, &scratch.units, |(key, _)| {
            shown(key)
        })
        && same_entries(&session.x_scales, &scratch.x_scales, shown)
        && session
            .xy_strips
            .iter()
            .filter(|strip| shown(&strip.analysis))
            .eq(scratch.xy_strips.iter())
        && same_members(&session.log_y_panes, &scratch.log_y, |pane| {
            shown(&pane.analysis)
        })
        && same_members(&session.hidden_strips, &scratch.hidden, shown)
        && same_entries(&session.event_lanes, &scratch.lanes, shown)
        && readout_pins::scratch(&session.readout_pins, &binding.keys) == scratch.pins
        && sheet_settings::scratch(&session.sheet_settings, &binding.keys) == scratch.settings
        && same_entries(&session.strip_layouts, &scratch.strips, shown)
        && same_entries(&session.family_policies, &scratch.family, shown)
        && session.maximized_strip.filter(|key| shown(key)) == scratch.maximized
        && cursor_scratch(session) == scratch.cursors
}

/// Whether the entries of `now` that `shown` picks are exactly `then`.
fn same_entries<K: Eq + std::hash::Hash, V: PartialEq>(
    now: &HashMap<K, V>,
    then: &HashMap<K, V>,
    shown: impl Fn(&K) -> bool,
) -> bool {
    let mut picked = 0;
    for (key, value) in now {
        if shown(key) {
            if then.get(key) != Some(value) {
                return false;
            }
            picked += 1;
        }
    }
    picked == then.len()
}

/// Whether the members of `now` that `shown` picks are exactly `then`.
fn same_members<K: Eq + std::hash::Hash>(
    now: &HashSet<K>,
    then: &HashSet<K>,
    shown: impl Fn(&K) -> bool,
) -> bool {
    let mut picked = 0;
    for key in now {
        if shown(key) {
            if !then.contains(key) {
                return false;
            }
            picked += 1;
        }
    }
    picked == then.len()
}

/// Where the A or B cursor `label` stands on `pane_id`, as `document`
/// keeps it.
fn held_cursor(document: &VisualizationDocument, pane_id: PaneId, label: &str) -> Option<f64> {
    document
        .cursors()
        .iter()
        .find(|cursor| cursor.pane_id == pane_id && cursor.label == label)
        .and_then(|cursor| match cursor.position {
            TypedValue::Real(position) => Some(position),
            _ => None,
        })
}

/// Show the A/B cursors `document` keeps, on the strip of the pane that
/// keeps them, as the view is drawn anew. A view that keeps none clears
/// the cursors of the view it takes over from (`replacing`), and leaves a
/// window's restored cursors be when it is the first drawn.
fn project_cursors(
    session: &mut rspice_results_ui::session::ResultViewerState,
    document: &VisualizationDocument,
    panes: &[(usize, AnalysisPresentationKey, PaneId)],
    replacing: bool,
) {
    let held = panes.iter().find_map(|&(index, _, pane_id)| {
        let pair = (
            held_cursor(document, pane_id, "A"),
            held_cursor(document, pane_id, "B"),
        );
        (pair.0.is_some() || pair.1.is_some()).then_some((index, pair))
    });
    match held {
        Some((index, (a, b))) => {
            session.clear_cursors();
            session.cursors.a = a;
            session.cursors.b = b;
            session.cursor_strip = Some(index);
        }
        None if replacing => session.clear_cursors(),
        None => {}
    }
}

/// The edits that leave the A/B cursors where the window shows them: on
/// the pane of the strip they stand on (the first strip's, when none is
/// named), and on no other.
fn cursor_edits(
    document: &VisualizationDocument,
    panes: &[(usize, AnalysisPresentationKey, PaneId)],
    (strip, a, b): CursorScratch,
) -> Vec<DocumentEdit> {
    let strip = strip.or_else(|| panes.first().map(|&(index, _, _)| index));
    let mut edits = Vec::new();
    for &(index, _, pane_id) in panes {
        let desired = if Some(index) == strip {
            (a, b)
        } else {
            (None, None)
        };
        let held = (
            held_cursor(document, pane_id, "A"),
            held_cursor(document, pane_id, "B"),
        );
        // A pane with no X axis has nowhere to keep a cursor; the window
        // keeps it, as it always has.
        if held != desired
            && let Ok(more) =
                super::document_edit::links::cursor_pair_edits(document, pane_id, desired)
        {
            edits.extend(more);
        }
    }
    edits
}

/// What the quick view drew that its view does not hold yet.
struct Captured {
    /// The edits that make the view hold it, but for its new traces.
    edits: Vec<DocumentEdit>,
    /// The signals each pane plots now that it has no trace of, in the
    /// order the run lists them.
    new: Vec<(PaneId, Vec<String>)>,
    /// With the reader's ticks known, each a signal of its analysis: those
    /// the quick view draws other than the view draws them.
    normalize: Option<Vec<Normal>>,
}

/// The edits that make `binding`'s view hold what the quick view drew.
///
/// With `ticks`, the reader set only those signals' ticks since the quick
/// view drew; without, any of them.
fn capture_edits(
    state: &ResultsParts<'_>,
    binding: &QuickViewBinding,
    ticks: Option<&[SourceWaveformPresentationKey]>,
) -> Captured {
    let mut normalize = ticks.map(|_| Vec::new());
    let mut all_new = Vec::new();
    let (Some(document), Some(run)) = (
        state
            .model
            .workspace
            .content
            .visualization_document(binding.view),
        state
            .model
            .simulation
            .retained
            .runs
            .iter()
            .find(|run| run.dataset_id == binding.dataset),
    ) else {
        return Captured {
            edits: Vec::new(),
            new: all_new,
            normalize: None,
        };
    };
    let session = &state.results.session;
    let mut edits = Vec::new();
    for &(key, pane_id) in &binding.keys {
        let Some((_, analysis)) = key.resolve(run) else {
            continue;
        };
        let Some(pane) = document.panes().iter().find(|pane| pane.id == pane_id) else {
            continue;
        };
        // However many signals one gesture ticks or unticks, the view takes
        // them as one edit each way, in the order the run lists them. With
        // the signals the reader set known, only those are read.
        // A signal is drawn when every trace of it is shown; one with no
        // trace yet is new.
        let (mut ticked, mut unticked, mut new) = (Vec::new(), Vec::new(), Vec::new());
        // Whether the reader set any signal of the strip, or may have.
        let mut touched = ticks.is_none();
        let mut differ = |column: usize, name: &str, wanted: bool, drawn: Option<bool>| {
            let to = match (wanted, drawn) {
                (true, None) => &mut new,
                (true, Some(false)) => &mut ticked,
                (false, Some(true)) => &mut unticked,
                _ => return,
            };
            to.push((column, name.to_owned()));
        };
        match ticks {
            Some(ticks) => {
                let ticks: Vec<&SourceWaveformPresentationKey> =
                    ticks.iter().filter(|tick| tick.analysis() == key).collect();
                touched = !ticks.is_empty();
                let names: Vec<&str> = ticks.iter().map(|tick| tick.source_name()).collect();
                let columns = match session.signal_indices.index(
                    &state.model.simulation.retained.runs.revision(),
                    key,
                    &analysis.data,
                ) {
                    Some(index) => index.first_columns(&analysis.data, &names),
                    None => names
                        .iter()
                        .map(|name| {
                            analysis
                                .waveforms
                                .iter()
                                .position(|waveform| waveform.name == *name)
                        })
                        .collect(),
                };
                for ((tick, name), column) in ticks.into_iter().zip(names).zip(columns) {
                    let Some(column) = column else {
                        normalize = None;
                        continue;
                    };
                    let dataset_default = analysis.waveforms[column].visible;
                    let set = session.waveform_visibility.get(tick).copied();
                    let wanted = set.unwrap_or(dataset_default);
                    if let Some(normalize) = &mut normalize {
                        let drawn = (wanted != dataset_default).then_some(wanted);
                        if set != drawn {
                            normalize.push((tick.clone(), set, drawn));
                        }
                    }
                    differ(column, name, wanted, document.signal_drawn(pane_id, name));
                }
            }
            None => {
                // Each signal the pane draws, and whether every trace of it
                // is shown.
                let mut drawn = HashMap::<&str, bool>::new();
                for trace in document
                    .traces()
                    .iter()
                    .filter(|trace| trace.pane_id == pane_id)
                {
                    *drawn.entry(trace.signal()).or_insert(true) &= trace.visible;
                }
                for (column, waveform) in analysis.waveforms.iter().enumerate() {
                    let wanted = session.waveform_visibility(
                        &SourceWaveformPresentationKey::new(key, &waveform.name),
                        waveform.visible,
                    );
                    let drawn = drawn.get(waveform.name.as_str()).copied();
                    differ(column, &waveform.name, wanted, drawn);
                }
            }
        }
        for (mut signals, plotted) in [(ticked, true), (unticked, false)] {
            if !signals.is_empty() {
                signals.sort_unstable_by_key(|(column, _)| *column);
                signals.dedup_by_key(|(column, _)| *column);
                edits.push(DocumentEdit::SetSignalsPlotted {
                    pane_id,
                    signals: signals.into_iter().map(|(_, name)| name).collect(),
                    plotted,
                });
            }
        }
        if !new.is_empty() {
            new.sort_unstable_by_key(|(column, _)| *column);
            new.dedup_by_key(|(column, _)| *column);
            all_new.push((pane_id, new.into_iter().map(|(_, name)| name).collect()));
        }
        // The lanes are taken where the reader changed them, or set a
        // signal they may list.
        let layout = session.event_lanes.get(&key);
        if (touched || layout != binding.scratch.lanes.get(&key))
            && lanes::has_event_lanes(analysis)
            && let Some(layout) = layout
            && let Some(names) = lanes::EventNames::of(
                analysis,
                session
                    .signal_indices
                    .index(
                        &state.model.simulation.retained.runs.revision(),
                        key,
                        &analysis.data,
                    )
                    .as_deref(),
            )
        {
            let plotted: Vec<&str> = names
                .history_only()
                .iter()
                .filter(|name| {
                    session.waveform_visibility(
                        &SourceWaveformPresentationKey::new(key, (*name).clone()),
                        false,
                    )
                })
                .map(String::as_str)
                .collect();
            edits.extend(lanes::lane_edits(
                document, pane_id, &names, layout, &plotted,
            ));
        }
        if let Some(dataset) = pane.binding.map(|binding| binding.dataset) {
            edits.extend(super::persistent_document::expression_edits_for(
                state, document, pane_id, dataset, run, key,
            ));
        }
        edits.extend(super::persistent_document::x_scale_edit_for(
            state, document, pane_id, key,
        ));
        edits.extend(super::persistent_document::xy_plot_edit_for(
            state, document, pane_id, key,
        ));
        edits.extend(log_axis_edits(state, document, pane_id, key));
        let hidden = session.hidden_strips.contains(&key);
        if hidden != pane.hidden {
            edits.push(DocumentEdit::SetPaneHidden { pane_id, hidden });
        }
        edits.extend(readout_pins::edits_for(
            &session.readout_pins,
            document,
            key,
            pane_id,
        ));
        edits.extend(sheet_settings::edits_for(
            &session.sheet_settings,
            document,
            key,
            pane_id,
        ));
        let strips = session
            .strip_layouts
            .get(&key)
            .map_or(&[][..], Vec::as_slice);
        if strips != pane.strips.as_slice() {
            edits.push(DocumentEdit::SetPaneStrips {
                pane_id,
                strips: strips.to_vec(),
            });
        }
        let policy = session.family_policies.get(&key);
        if policy != pane.family_policy.as_ref() {
            edits.push(DocumentEdit::SetPaneFamilyPresentation {
                pane_id,
                policy: policy.cloned(),
            });
        }
        let maximized = session.maximized_strip == Some(key);
        if maximized != pane.maximized {
            edits.push(DocumentEdit::SetPaneMaximized { pane_id, maximized });
        }
    }
    let cursors = cursor_scratch(session);
    if cursors != binding.scratch.cursors {
        edits.extend(cursor_edits(document, &bound_panes(document, run), cursors));
    }
    Captured {
        edits,
        new: all_new,
        normalize,
    }
}

/// The unit a pane's axis keeps for a unit pane of the waveform stack: a
/// plain number's pane, which has no unit, keeps the dimensionless `1`.
fn axis_unit(pane_unit: &str) -> &str {
    if pane_unit.is_empty() { "1" } else { pane_unit }
}

/// The unit pane of the waveform stack an axis unit names.
fn pane_unit(axis_unit: &str) -> &str {
    if axis_unit == "1" { "" } else { axis_unit }
}

/// The edits that put exactly the unit panes the reader set logarithmic on
/// log axes of the pane.
fn log_axis_edits(
    state: &ResultsParts<'_>,
    document: &VisualizationDocument,
    pane_id: PaneId,
    key: AnalysisPresentationKey,
) -> Vec<DocumentEdit> {
    let wanted: HashSet<&str> = state
        .results
        .session
        .log_y_panes
        .iter()
        .filter(|pane| pane.analysis == key)
        .map(|pane| axis_unit(&pane.unit))
        .collect();
    let unit_axes: Vec<_> = document
        .axes()
        .iter()
        .filter(|axis| {
            axis.pane_id == pane_id
                && axis.orientation == AxisOrientation::VerticalLeft
                && axis.unit.is_some()
        })
        .collect();
    let mut edits = Vec::new();
    for axis in &unit_axes {
        let log = wanted.contains(axis.unit.as_deref().unwrap_or_default());
        let scale = if log {
            AxisScale::Logarithmic
        } else {
            AxisScale::Linear
        };
        if axis.scale != scale {
            edits.push(DocumentEdit::SetAxisScale {
                axis_id: axis.id,
                scale,
            });
        }
    }
    for unit in wanted {
        if !unit_axes
            .iter()
            .any(|axis| axis.unit.as_deref() == Some(unit))
        {
            edits.push(DocumentEdit::AddAxis(NewAxis {
                pane_id,
                label: unit.to_owned(),
                orientation: AxisOrientation::VerticalLeft,
                scale: AxisScale::Logarithmic,
                unit: Some(unit.to_owned()),
                range: None,
            }));
        }
    }
    edits
}
