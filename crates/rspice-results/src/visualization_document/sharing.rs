//! A view for another person, who gets some of the results it was made over.

use std::collections::{HashMap, HashSet};

use rspice_vocabulary::product::{AnalysisInstanceId, ContentDigest, DatasetId};

use super::{
    ANALYSIS_ID_COLUMN, DatasetBinding, PaneId, Trace, TypedValue, VisualizationDocument,
    VisualizationError, apply, journal,
};

/// What is left of a run that some analyses were taken out of.
#[derive(Debug, Clone)]
pub struct KeptRun {
    pub content_digest: ContentDigest,
    pub analyses: HashSet<AnalysisInstanceId>,
}

impl VisualizationDocument {
    /// Takes out every pane that draws an analysis that is not in `kept`, and
    /// everything on it, and reads the runs that stay as they are now.
    /// Answers whether the view still has a pane.
    pub fn keep_analyses(
        &mut self,
        kept: &HashMap<DatasetId, KeptRun>,
    ) -> Result<bool, VisualizationError> {
        let stays = |dataset: DatasetBinding, analysis: Option<AnalysisInstanceId>| {
            kept.get(&dataset.dataset_id)
                .is_some_and(|run| analysis.is_none_or(|analysis| run.analyses.contains(&analysis)))
        };
        let mut gone: HashSet<PaneId> = self
            .panes
            .iter()
            .filter(|pane| {
                pane.binding
                    .is_some_and(|binding| !stays(binding.dataset, Some(binding.analysis_id)))
            })
            .map(|pane| pane.id)
            .collect();
        gone.extend(
            (self.traces.iter())
                .filter(|trace| !stays(trace.binding, analysis_of(trace)))
                .map(|trace| trace.pane_id),
        );
        gone.extend(
            (self.expression_traces.iter())
                .filter(|trace| trace.datasets.iter().any(|dataset| !stays(*dataset, None)))
                .map(|trace| trace.pane_id),
        );
        let mut removed = Vec::new();
        let revision = self.revision;
        self.remove_panes_cascade(gone.into_iter().collect(), revision, &mut removed);
        if self.panes.is_empty() {
            return Ok(false);
        }
        let used: HashSet<_> = self.panes.iter().map(|pane| pane.page_id).collect();
        self.pages.retain(|page| used.contains(&page.id));
        self.link_groups
            .retain(|group| !group.members.iter().any(|member| removed.contains(member)));
        self.comparisons.retain(|_| false);
        self.datasets
            .retain(|dataset| kept.contains_key(&dataset.binding.dataset_id));
        for index in 0..self.datasets.len() {
            let previous = self.datasets[index].binding;
            let Some(run) = kept.get(&previous.dataset_id) else {
                continue;
            };
            let next = DatasetBinding::new(previous.dataset_id, run.content_digest);
            if next == previous {
                continue;
            }
            let dataset = &mut self.datasets.edit()[index];
            dataset.binding = next;
            if let Some(source) = &mut dataset.run {
                source.keep_analyses(&run.analyses);
            }
            self.rebind_consumers(
                previous,
                next,
                |analysis| analysis,
                "shared",
                apply::RebindMode::Follow,
            )?;
        }
        self.changes = journal::Changes::fresh();
        self.validate()?;
        Ok(true)
    }
}

/// The analysis whose signal the trace is, where it says.
fn analysis_of(trace: &Trace) -> Option<AnalysisInstanceId> {
    trace
        .row_predicates
        .iter()
        .find_map(|coordinate| match &coordinate.value {
            TypedValue::Text(analysis) if coordinate.column == ANALYSIS_ID_COLUMN => {
                analysis.parse().ok()
            }
            _ => None,
        })
}
