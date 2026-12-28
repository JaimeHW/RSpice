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

use super::{AnalysisResult, SimulationRun, SimulationState};
use crate::product::{DatasetId, RunId};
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

    /// Show the run at `run_idx` of the history, on the analysis it was last
    /// left on, else its first. A run with no analyses shows none, and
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
        let shown = self.view.shown.read == Some(run_id);
        let analysis = shown
            .then_some(self.view.active_analysis_idx)
            .flatten()
            .filter(|index| *index < analyses)
            .or_else(|| self.analysis_left_on(run_id));
        self.show(Some(run_id), analysis);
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
        self.sync_selected_analysis_waveforms();
        true
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn select_latest_analysis(&mut self) -> bool {
        self.active_run()
            .and_then(|run| run.analyses.len().checked_sub(1))
            .is_some_and(|last| self.select_analysis(last))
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

    /// The analysis `run` was on when another took its place, else its first;
    /// `None` for a run with none.
    fn analysis_left_on(&self, run: RunId) -> Option<usize> {
        let analyses = self.retained.run_by_stable_id(run)?.analyses.len();
        self.view
            .shown
            .left_on
            .get(&run)
            .copied()
            .filter(|index| *index < analyses)
            .or_else(|| (analyses > 0).then_some(0))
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
