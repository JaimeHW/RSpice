//! Which run the pages show, and which of its analyses.
//!
//! One record answers it for every page, and it names the run by its
//! identity: a run added to the history, deleted from it or put back moves
//! the others along the list, and none of them may take another's place on
//! screen. The record moves when the reader picks a run and when a run is
//! made; whatever draws a run reads it.
//!
//! A saved result document draws the runs its panes are bound to. While one
//! is read, the pages it stands in read its pane's run, and the run the
//! reader shows waits beneath it, to be shown again once the document is
//! left.

use super::{AnalysisResult, SimulationRun, SimulationRunLifecycle, SimulationState};
use crate::product::{DatasetId, RunId};
use rspice_results::provenance::AnalysisResultPvtPoint;
use std::collections::HashMap;

/// The record of the run shown: see the [module](self).
#[derive(Debug, Clone, Default)]
pub struct ShownRun {
    /// The run the pages read.
    read: Option<RunId>,
    /// The run the reader shows, while a saved document's pane is read.
    beneath_document: Option<RunId>,
    /// The analysis each run was on when another took its place, so going
    /// back to a run goes back to its analysis rather than its first. Two
    /// windows on two runs show each in turn on every frame.
    left_on: HashMap<RunId, usize>,
    /// The run that stands on an analysis nobody picked while it went. Its
    /// nominal point may come later than its first, and it is shown on that
    /// one once the run is over.
    unpicked: Option<RunId>,
}

impl ShownRun {
    /// The run the pages read, by its identity.
    #[must_use]
    pub const fn run(&self) -> Option<RunId> {
        self.read
    }

    /// The run and analysis the reader shows, which a project keeps:
    /// `analysis` is the one the pages read, a saved document's while one is
    /// read.
    #[must_use]
    pub fn of_the_reader(&self, analysis: Option<usize>) -> (Option<RunId>, Option<usize>) {
        match self.beneath_document {
            Some(run) => (Some(run), self.left_on.get(&run).copied()),
            None => (self.read, analysis),
        }
    }
}

impl ShownRun {
    /// The reader picked an analysis of the run read.
    fn note_picked(&mut self) {
        if self.unpicked == self.read {
            self.unpicked = None;
        }
    }
}

/// The point of the run set `analysis` was solved at; `None` where the run
/// has no points of its own.
fn point_of(analysis: &AnalysisResult) -> Option<&AnalysisResultPvtPoint> {
    analysis.provenance()?.pvt_point()
}

/// A point of `run` as a list of its points names it: by its corner or trial
/// where it has one, else by the values it differs from the others in, as the
/// data browser names it, the nominal one said to be it. A run that kept no
/// account of its points has every value of each named.
#[must_use]
pub fn point_name(run: &SimulationRun, point: &AnalysisResultPvtPoint) -> String {
    let named = run
        .facts
        .as_ref()
        .and_then(|facts| facts.point_words(point))
        .or_else(|| point.corner().map(str::to_owned))
        .unwrap_or_else(|| point.words());
    if point.is_nominal() && point.trial().is_none() {
        format!("{named} (nominal)")
    } else {
        named
    }
}

/// Whether `analysis` was solved at its run's nominal point, which the only
/// point of a run is. A trial draws values of its own.
fn is_at_the_nominal_point(analysis: &AnalysisResult) -> bool {
    point_of(analysis).is_none_or(|point| point.is_nominal() && point.trial().is_none())
}

/// Where `run` holds the analysis at `index` as it was solved at the nominal
/// point; `index` itself where the run did not solve it there.
#[must_use]
pub fn at_the_nominal_point(run: &SimulationRun, index: usize) -> usize {
    let solves = |analysis: &AnalysisResult| {
        let provenance = analysis.provenance()?;
        Some((
            provenance.authored_source_instance_id(),
            analysis.analysis_type,
        ))
    };
    let Some(of) = run.analyses.get(index).and_then(solves) else {
        return index;
    };
    if is_at_the_nominal_point(&run.analyses[index]) {
        return index;
    }
    run.analyses
        .iter()
        .position(|analysis| is_at_the_nominal_point(analysis) && solves(analysis) == Some(of))
        .unwrap_or(index)
}

/// The first analysis of `run` at its nominal point, else its first: a run
/// whose rows and corners leave that point out has none there.
pub(super) fn first_at_the_nominal_point(run: &SimulationRun) -> Option<usize> {
    run.analyses
        .iter()
        .position(|analysis| is_at_the_nominal_point(analysis))
        .or_else(|| (!run.analyses.is_empty()).then_some(0))
}

impl SimulationState {
    /// The run the pages read, if any.
    #[must_use]
    pub fn active_run(&self) -> Option<&SimulationRun> {
        self.retained.run_by_stable_id(self.view.shown.read?)
    }

    /// Where the run the pages read stands in the history, newest first.
    #[must_use]
    pub fn active_run_index(&self) -> Option<usize> {
        self.run_index(self.view.shown.read?)
    }

    fn run_index(&self, run: RunId) -> Option<usize> {
        self.retained
            .runs
            .iter()
            .position(|held| held.run_id == run)
    }

    /// The analysis the pages read, if any.
    #[must_use]
    pub fn active_analysis(&self) -> Option<&AnalysisResult> {
        self.active_run()?
            .analyses
            .get(self.view.active_analysis_idx?)
    }

    /// The run the reader shows: the one the pages read, or, while a saved
    /// document is read, the one shown before it.
    #[must_use]
    pub fn reader_run(&self) -> Option<&SimulationRun> {
        self.run_beneath_document().or_else(|| self.active_run())
    }

    /// The run the reader shows while a saved document's pane is read;
    /// `None` when none is.
    #[must_use]
    pub fn run_beneath_document(&self) -> Option<&SimulationRun> {
        self.retained
            .run_by_stable_id(self.view.shown.beneath_document?)
    }

    /// The analysis of [`Self::reader_run`] it is on.
    #[must_use]
    pub fn reader_analysis(&self) -> Option<&AnalysisResult> {
        let (_, analysis) = self.view.shown.of_the_reader(self.view.active_analysis_idx);
        self.reader_run()?.analyses.get(analysis?)
    }

    /// The analysis of the run shown that `fits`, read at the point of the
    /// analysis shown: that one itself, else the one solved beside it at the
    /// same point, else one at the run's nominal point, else its first.
    #[must_use]
    pub fn beside_the_analysis_shown(
        &self,
        fits: impl Fn(&AnalysisResult) -> bool,
    ) -> Option<&AnalysisResult> {
        let index = self.index_beside_the_analysis_shown(fits)?;
        self.active_run()?.analyses.get(index)
    }

    /// Where [`Self::beside_the_analysis_shown`] stands in its run.
    #[must_use]
    pub fn index_beside_the_analysis_shown(
        &self,
        fits: impl Fn(&AnalysisResult) -> bool,
    ) -> Option<usize> {
        let analyses = &self.active_run()?.analyses;
        let shown = self
            .view
            .active_analysis_idx
            .filter(|index| *index < analyses.len());
        if let Some(shown) = shown {
            if fits(&analyses[shown]) {
                return Some(shown);
            }
            // The solves of one point stand near each other in the run.
            let point = point_of(&analyses[shown]);
            let beside = (shown..analyses.len())
                .chain(0..shown)
                .find(|index| point_of(&analyses[*index]) == point && fits(&analyses[*index]));
            if beside.is_some() {
                return beside;
            }
        }
        analyses
            .iter()
            .position(|analysis| is_at_the_nominal_point(analysis) && fits(analysis))
            .or_else(|| analyses.iter().position(fits))
    }

    /// The points the run shown was solved at, each once and in the run's
    /// order, with the first of its analyses there. Empty for a run with no
    /// points of its own.
    #[must_use]
    pub fn points_of_the_run_shown(&self) -> Vec<(usize, &AnalysisResultPvtPoint)> {
        let Some(run) = self.active_run() else {
            return Vec::new();
        };
        let mut seen = std::collections::HashSet::new();
        run.analyses
            .iter()
            .enumerate()
            .filter_map(|(index, analysis)| Some((index, point_of(analysis)?)))
            .filter(|(_, point)| seen.insert((point.corner(), point.words())))
            .collect()
    }

    /// The point of the analysis shown, in a run solved at several.
    #[must_use]
    pub fn point_shown_of_several(&self) -> Option<&AnalysisResultPvtPoint> {
        let shown = point_of(self.active_analysis()?)?;
        self.active_run()?
            .analyses
            .iter()
            .filter_map(point_of)
            .any(|point| point != shown)
            .then_some(shown)
    }

    /// Show the point analysis `at` of the run shown was solved at: the
    /// analysis shown as the run solved it there, else analysis `at` itself.
    pub fn select_point_of(&mut self, at: usize) -> bool {
        let authored = |analysis: &AnalysisResult| {
            analysis
                .provenance()
                .map(|provenance| provenance.authored_source_instance_id())
        };
        let same = self.active_run().and_then(|run| {
            let point = point_of(run.analyses.get(at)?)?;
            let shown = authored(self.active_analysis()?)?;
            run.analyses.iter().position(|analysis| {
                authored(analysis) == Some(shown) && point_of(analysis) == Some(point)
            })
        });
        self.select_analysis(same.unwrap_or(at))
    }

    /// Show the run at `run_idx` of the history, on the analysis it was last
    /// left on, else the first at its nominal point, else its first. A run
    /// with no analyses shows none, and
    /// nothing of the run shown before it. Returns whether there is such a
    /// run.
    ///
    /// Showing the run already shown, on an analysis it holds, changes
    /// nothing: a window or document already on its run asks on every frame.
    pub fn select_run(&mut self, run_idx: usize) -> bool {
        let Some(run) = self.retained.runs.get(run_idx) else {
            return false;
        };
        let (run_id, analyses) = (run.run_id, run.analyses.len());
        // The nominal point of a run still going may be solved later.
        let unpicked = !run.lifecycle.is_terminal()
            && run.lifecycle != SimulationRunLifecycle::Imported
            && analyses > 0
            && !self.view.shown.left_on.contains_key(&run_id);
        let shown = self.view.shown.read == Some(run_id);
        let held = shown
            .then_some(self.view.active_analysis_idx)
            .flatten()
            .filter(|index| *index < analyses);
        self.show(Some(run_id), held.or_else(|| self.analysis_left_on(run_id)));
        if held.is_none() && unpicked {
            self.note_unpicked();
        }
        true
    }

    /// Show the run of display sequence `run_sequence`, as
    /// [`Self::select_run`] does.
    pub fn select_run_by_sequence(&mut self, run_sequence: u64) -> bool {
        self.retained
            .runs
            .iter()
            .position(|run| run.id == run_sequence)
            .is_some_and(|run_idx| self.select_run(run_idx))
    }

    /// Show one analysis of one run, moving the data version once. Showing
    /// the run and then the analysis moved it twice and showed the run's
    /// first analysis in between.
    pub fn select_run_analysis(&mut self, run_idx: usize, analysis_idx: usize) -> bool {
        let Some(run_id) = self.run_holding(run_idx, analysis_idx) else {
            return false;
        };
        self.show(Some(run_id), Some(analysis_idx));
        self.view.shown.note_picked();
        true
    }

    /// Show another analysis of the run the pages read.
    pub fn select_analysis(&mut self, analysis_idx: usize) -> bool {
        if self
            .active_run()
            .is_none_or(|run| analysis_idx >= run.analyses.len())
        {
            return false;
        }
        self.view.active_analysis_idx = Some(analysis_idx);
        self.view.shown.note_picked();
        self.sync_selected_analysis_waveforms();
        true
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn select_latest_analysis(&mut self) -> bool {
        self.active_run()
            .and_then(|run| run.analyses.len().checked_sub(1))
            .is_some_and(|last| self.select_analysis(last))
    }

    /// Have the pages of the test `plan` read a run of its own: where the run
    /// shown belongs to another test, its newest is shown instead. Nothing
    /// changes where it has none, or where the run shown is not another
    /// test's.
    pub fn show_own_run_of(&mut self, plan: crate::product::SimulationPlanId) {
        if self.evidence_domain(Some(plan)) != super::EvidenceDomain::AnotherPlan {
            return;
        }
        let newest = self
            .retained
            .runs
            .iter()
            .enumerate()
            .filter(|(_, run)| run.evidence_domain(Some(plan)).answers_a_plan_limit())
            .max_by_key(|(_, run)| run.id)
            .map(|(index, _)| index);
        if let Some(index) = newest {
            self.select_run(index);
        }
    }

    /// Read one analysis of one run for a saved document's pane. The run the
    /// reader shows waits beneath the document, on the analysis it is on.
    pub fn read_for_document(&mut self, run_idx: usize, analysis_idx: usize) -> bool {
        let Some(run_id) = self.run_holding(run_idx, analysis_idx) else {
            return false;
        };
        if self.view.shown.beneath_document.is_none() {
            self.note_analysis_left();
            self.view.shown.beneath_document = self.view.shown.read;
        }
        self.read(Some(run_id), Some(analysis_idx));
        true
    }

    /// Show the reader's run again where a saved document's was read. Nothing
    /// changes when none was.
    pub fn leave_document(&mut self) {
        if let Some(run) = self.view.shown.beneath_document.take() {
            let analysis = self.analysis_left_on(run);
            self.read(Some(run), analysis);
        }
    }

    /// Show the run `run_id`, one just made, as the reader's: a saved
    /// document read meanwhile goes on reading its own.
    pub fn show_made_run(&mut self, run_id: RunId) {
        if self.view.shown.beneath_document.is_some() {
            self.view.shown.beneath_document = Some(run_id);
        } else if let Some(run_idx) = self.run_index(run_id) {
            self.select_run(run_idx);
        }
    }

    /// Show what a window shows: analysis `analysis` of the run holding the
    /// dataset `read`, with the run holding `beneath` waiting beneath the
    /// saved document in front of it. A run that left the history leaves the
    /// record as it is.
    pub fn show_for_window(
        &mut self,
        read: Option<DatasetId>,
        beneath: Option<DatasetId>,
        analysis: Option<usize>,
    ) {
        let identity = |dataset: Option<DatasetId>| {
            dataset
                .and_then(|dataset| self.retained.run_by_dataset_id(dataset))
                .map(|run| (run.run_id, run.analyses.len()))
        };
        let beneath = identity(beneath).map(|(run, _)| run);
        if let Some((run, analyses)) = identity(read) {
            if self.view.shown.beneath_document.is_none() && self.view.shown.read != Some(run) {
                self.note_analysis_left();
            }
            let analysis = analysis
                .filter(|index| *index < analyses)
                .or_else(|| self.analysis_left_on(run));
            self.read(Some(run), analysis);
        }
        self.view.shown.beneath_document = beneath;
    }

    /// The run at `run_idx` of the history, if it holds an analysis at
    /// `analysis_idx`.
    fn run_holding(&self, run_idx: usize, analysis_idx: usize) -> Option<RunId> {
        self.retained
            .runs
            .get(run_idx)
            .filter(|run| analysis_idx < run.analyses.len())
            .map(|run| run.run_id)
    }

    /// The run the pages read stands on an analysis nobody picked, which it
    /// holds as it goes on.
    pub(super) fn note_unpicked(&mut self) {
        self.view.shown.unpicked = self.view.shown.read;
    }

    /// Show the run just completed on its nominal point, unless the reader
    /// picked one of its analyses as it went. Returns whether that is another
    /// analysis than the one shown until then.
    pub fn settle_on_the_nominal_point(&mut self) -> bool {
        let Some(run) = self.view.shown.read else {
            return false;
        };
        let held = self
            .view
            .active_analysis_idx
            .is_some_and(|index| self.active_analysis_exists(index));
        let analysis = if held && self.view.shown.unpicked != Some(run) {
            self.view.active_analysis_idx
        } else {
            self.active_run().and_then(first_at_the_nominal_point)
        };
        self.view.shown.unpicked = None;
        let moves = self.view.active_analysis_idx != analysis;
        if moves {
            self.view.active_analysis_idx = analysis;
            self.sync_selected_analysis_waveforms();
        }
        moves
    }

    fn active_analysis_exists(&self, index: usize) -> bool {
        self.active_run()
            .is_some_and(|run| index < run.analyses.len())
    }

    /// The analysis `run` was on when another took its place, else the first
    /// at its nominal point, else its first; `None` for a run with none.
    fn analysis_left_on(&self, run: RunId) -> Option<usize> {
        let held = self.retained.run_by_stable_id(run)?;
        let analyses = held.analyses.len();
        self.view
            .shown
            .left_on
            .get(&run)
            .copied()
            .filter(|index| *index < analyses && self.view.shown.unpicked != Some(run))
            .or_else(|| first_at_the_nominal_point(held))
    }

    /// Show analysis `analysis` of `run` as the reader's, whatever was read
    /// before.
    fn show(&mut self, run: Option<RunId>, analysis: Option<usize>) {
        if self.view.shown.beneath_document.take().is_none() && self.view.shown.read != run {
            self.note_analysis_left();
        }
        self.read(run, analysis);
    }

    /// Have the pages read analysis `analysis` of `run`. Reading what they
    /// read already changes nothing, so asking on every frame costs nothing
    /// and leaves the cursors and caches alone.
    fn read(&mut self, run: Option<RunId>, analysis: Option<usize>) {
        if self.view.shown.read == run && self.view.active_analysis_idx == analysis {
            return;
        }
        self.view.shown.read = run;
        self.view.active_analysis_idx = analysis;
        self.sync_selected_analysis_waveforms();
    }

    fn note_analysis_left(&mut self) {
        if let Some(run) = self.view.shown.read
            && let Some(analysis) = self.view.active_analysis_idx
        {
            self.view.shown.left_on.insert(run, analysis);
        }
    }

    /// The runs the record names, which no limit on kept runs may drop while
    /// they are on screen.
    pub(super) fn runs_on_screen(&self) -> impl Iterator<Item = DatasetId> + '_ {
        let shown = &self.view.shown;
        shown
            .read
            .into_iter()
            .chain(shown.beneath_document)
            .filter_map(|run| self.retained.run_by_stable_id(run))
            .map(|run| run.dataset_id)
    }

    /// Settle the record after runs left the history: the newest run kept
    /// takes the place of one that went.
    pub(super) fn replace_absent_shown_run(&mut self) {
        let runs = &self.retained.runs;
        let held = |run: RunId| runs.iter().any(|kept| kept.run_id == run);
        let newest = runs.first().map(|run| run.run_id);
        let shown = &mut self.view.shown;
        shown.left_on.retain(|run, _| held(*run));
        if shown.beneath_document.is_some_and(|run| !held(run)) {
            shown.beneath_document = newest;
        }
        if shown.read.is_some_and(|run| !held(run)) {
            let analysis = newest.and_then(|run| self.analysis_left_on(run));
            self.read(newest, analysis);
        }
    }

    /// Start the record over for a history just opened, on analysis
    /// `analysis` of the run at `run_idx`.
    pub(super) fn open_on(&mut self, run_idx: Option<usize>, analysis: Option<usize>) {
        self.view.shown = ShownRun {
            read: run_idx
                .and_then(|index| self.retained.runs.get(index))
                .map(|run| run.run_id),
            ..ShownRun::default()
        };
        self.view.active_analysis_idx = analysis;
        self.sync_selected_analysis_waveforms();
    }

    /// Put the run at `run_idx` of a fixture's history on screen, with no
    /// analysis chosen and nothing copied for the view.
    #[cfg(any(test, feature = "test-support"))]
    pub fn place_shown_run(&mut self, run_idx: Option<usize>) {
        self.view.shown = ShownRun {
            read: run_idx.map(|index| self.retained.runs[index].run_id),
            ..ShownRun::default()
        };
    }
}

#[cfg(test)]
mod tests;
