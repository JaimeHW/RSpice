//! Result viewer interaction state and retained presentation mutations.

use super::*;
use crate::results::visualization_document::TraceColor;
use rspice_results::result_presentation::{KeptExpression, KeptInResults};
use rspice_results_ui::derived::DerivedSeries;

impl ResultsState {
    pub fn clear_project_scoped_state(&mut self) {
        self.session.clear_project_scoped_state();
        *self = Self {
            session: std::mem::take(&mut self.session),
            ..Self::default()
        };
    }

    pub(crate) fn clear_design_scoped_state(&mut self) {
        self.session.clear_design_scoped_state();
        *self = Self {
            session: std::mem::take(&mut self.session),
            ..Self::default()
        };
    }

    /// The shown window's own Results state, kept for it while another
    /// window is drawn and saved with the session.
    pub fn window_view(
        &self,
        simulation: &crate::state::SimulationState,
    ) -> rspice_results_ui::session::WindowResultsView {
        let run = simulation.active_run().map(|run| run.dataset_id);
        let mut view = self
            .session
            .window_view(run, simulation.view.active_analysis_idx);
        view.quick_view_viewer = self.quick_view_viewer;
        view.quick_view_run = simulation.run_beneath_document().map(|run| run.dataset_id);
        view
    }

    /// Put a window's own Results state back on screen: the analysis it
    /// shows of the run its document shows, its sheet, cursors, zoom and
    /// selection. Going back to a window is not a change of what the reader
    /// looks at in it, so nothing placed there is retired for it.
    pub fn show_window_view(
        &mut self,
        simulation: &mut crate::state::SimulationState,
        view: &rspice_results_ui::session::WindowResultsView,
    ) {
        simulation.show_for_window(view.run, view.quick_view_run, view.analysis);
        self.session.show_window_view(view);
        if let Some(binding) = self.working_view.as_mut() {
            binding.window_shown(&self.session);
        }
        self.quick_view_viewer = view.quick_view_viewer;
        self.seen_selection = shown_selection(simulation);
        if let Some(kind) = self.seen_selection.and_then(|shown| shown.kind) {
            self.cursor_kind = Some(kind);
        }
    }

    /// Return the selection only while it resolves to the exact active
    /// retained dataset and source waveform that created it.
    pub fn valid_selected_trace<'a>(
        &'a self,
        simulation: &crate::state::SimulationState,
    ) -> Option<&'a SelectedResultTrace> {
        let selected = self.session.selected_trace.as_ref()?;
        let run = simulation.active_run()?;
        selected.resolve(run).map(|_| selected)
    }

    /// Take the schematic cross-probe's trace: drop the one it selected
    /// before while that is still the selection, so a trace chosen by hand
    /// since stays, then select `trace` when there is one.
    pub fn project_cross_probe_trace(
        &mut self,
        released: Option<SelectedResultTrace>,
        trace: Option<SelectedResultTrace>,
    ) {
        if released.is_some() && self.session.selected_trace == released {
            self.session.selected_trace = None;
        }
        if let Some(trace) = trace {
            self.session.selected_trace = Some(trace);
        }
    }

    pub(super) fn set_sample_selection(&mut self, selection: Option<SourceSampleSelection>) {
        let current = self
            .session
            .sample_selection
            .as_ref()
            .map(SourceSampleSelection::fingerprint);
        let next = selection.as_ref().map(SourceSampleSelection::fingerprint);
        if current != next {
            self.models.invalidate();
            self.analysis_expr_cache.clear();
            self.session.cache.invalidate();
            self.session.derived = DerivedSeries::default();
            self.session.clear_cursors();
            self.session.hidden_family_traces.clear();
        }
        self.session.sample_selection = selection;
    }

    pub(super) fn toggle_family_trace_visibility(&mut self, key: waves::FamilyTraceVisibilityKey) {
        self.session.hidden_family_traces.toggle(key);
        // Hiding a member changes what is drawn, not any trace's samples: the
        // cursors stay, and every cached series stays good for its trace.
        self.models.invalidate();
    }

    /// Hide the curves of every other member of the family the analysis of
    /// `run` at `analysis` is drawn in, and show its own, its row in the data
    /// browser too.
    pub(crate) fn show_member_alone(&mut self, run: &SimulationRun, analysis: usize) {
        self.opened_point = run
            .analyses
            .get(analysis)
            .map(|opened| AnalysisPresentationKey::new(run.dataset_id, opened));
        let hidden = &mut self.session.hidden_family_traces;
        if rspice_results_ui::waves::show_member_alone(run, analysis, hidden) {
            self.models.invalidate();
        }
    }

    /// Reveal a stored output's members through presentation state only.
    pub fn reveal_waveforms(
        &mut self,
        waveforms: impl IntoIterator<Item = (SourceWaveformPresentationKey, bool)>,
    ) {
        // The strip models follow the ticks by the edits they record: only
        // the strips of the signals change.
        for (key, dataset_default) in waveforms {
            if !self.session.waveform_visibility(&key, dataset_default) {
                let visible = (!dataset_default).then_some(true);
                self.session.waveform_visibility.set(key.clone(), visible);
            }
            self.session.note_recent_signal(key);
        }
    }

    pub(super) fn toggle_waveform_visibility(
        &mut self,
        key: SourceWaveformPresentationKey,
        dataset_default: bool,
    ) -> bool {
        let visible = !self.session.waveform_visibility(&key, dataset_default);
        // A hide is kept even when it restores the dataset's default: a pane
        // whose signal the reader plotted and then hid keeps its header, where
        // the signal waits to be shown again.
        let kept = !(visible && visible == dataset_default);
        self.session
            .waveform_visibility
            .set(key, kept.then_some(visible));
        // Hiding or showing a trace keeps the A/B cursors, and the cached
        // series of every other trace: each is keyed by its own trace, so the
        // one shown again is the only one built. The strip models follow the
        // tick by the edit it records: only the strip of the signal changes.
        visible
    }

    /// Forget the reader's hide of a source the dataset hides by default, so
    /// it is unplotted as it was before the reader plotted it: a signal taken
    /// off the plot from the browser leaves no pane behind for itself.
    pub(super) fn forget_waveform_hide(
        &mut self,
        key: &SourceWaveformPresentationKey,
        dataset_default: bool,
    ) {
        if !dataset_default && self.session.waveform_visibility.get(key) == Some(&false) {
            // Hidden before and hidden after: no trace's samples change, and
            // every other trace's envelope stays good for it.
            self.session.waveform_visibility.set(key.clone(), None);
        }
    }

    /// Replace quick-view visibility for one analysis with a document-owned
    /// projection. Reconciliation is idempotent so rendering the same document
    /// on another frame does not invalidate waveform caches.
    pub(crate) fn project_waveform_visibility(
        &mut self,
        analysis: AnalysisPresentationKey,
        traces: impl IntoIterator<Item = (String, bool, bool)>,
    ) {
        let desired = traces
            .into_iter()
            .filter_map(|(source_name, dataset_default, visible)| {
                (visible != dataset_default).then(|| {
                    (
                        SourceWaveformPresentationKey::new(analysis, source_name),
                        visible,
                    )
                })
            })
            .collect::<HashMap<_, _>>();
        // The strip models follow by the signals this changes.
        self.session
            .waveform_visibility
            .project_analysis(analysis, desired);
    }

    /// Draw `key`'s signal shown (`Some(true)`), hidden (`Some(false)`) or as
    /// its dataset draws it (`None`), as the view being drawn has it.
    pub(crate) fn project_waveform_visible(
        &mut self,
        key: &SourceWaveformPresentationKey,
        visible: Option<bool>,
    ) {
        // The strip models follow by the signal this changes.
        self.session.waveform_visibility.project(key, visible);
    }

    /// Draw `analysis`'s traces in the colours the view being drawn gives
    /// them, by signal, and every other in its own. Idempotent, like
    /// [`Self::project_waveform_visibility`].
    pub(crate) fn project_waveform_colors(
        &mut self,
        analysis: AnalysisPresentationKey,
        colors: impl IntoIterator<Item = (String, TraceColor)>,
    ) {
        let desired = colors
            .into_iter()
            .map(|(signal, color)| (SourceWaveformPresentationKey::new(analysis, signal), color))
            .collect::<HashMap<_, _>>();
        let colors = &mut self.session.waveform_colors;
        let unchanged = colors
            .iter()
            .filter(|(key, _)| key.analysis() == analysis)
            .count()
            == desired.len()
            && desired
                .iter()
                .all(|(key, color)| colors.get(key) == Some(color));
        if unchanged {
            return;
        }
        // The strip models are keyed by the colours they draw in, so each
        // pane of a document drawing its own keeps its models.
        colors.retain(|key, _| key.analysis() != analysis);
        colors.extend(desired);
    }

    /// Draw `analysis`' traces in the styles and names the view being drawn
    /// gives them, by signal, and every other as its palette place draws
    /// it. Idempotent, like [`Self::project_waveform_colors`].
    pub(crate) fn project_waveform_looks(
        &mut self,
        analysis: AnalysisPresentationKey,
        looks: impl IntoIterator<Item = (String, rspice_results_ui::session::WaveformLook)>,
    ) {
        let desired = looks
            .into_iter()
            .filter(|(_, look)| *look != rspice_results_ui::session::WaveformLook::default())
            .map(|(signal, look)| (SourceWaveformPresentationKey::new(analysis, signal), look))
            .collect::<HashMap<_, _>>();
        let looks = &mut self.session.waveform_looks;
        let unchanged = looks
            .iter()
            .filter(|(key, _)| key.analysis() == analysis)
            .count()
            == desired.len()
            && desired
                .iter()
                .all(|(key, look)| looks.get(key) == Some(look));
        if unchanged {
            return;
        }
        // Keyed by the looks as by the colours.
        looks.retain(|key, _| key.analysis() != analysis);
        looks.extend(desired);
    }

    /// Draw `key`'s signal with `look` from this frame on: the view that
    /// keeps it was just given the style or the name.
    pub(super) fn draw_waveform_look(
        &mut self,
        key: &SourceWaveformPresentationKey,
        look: rspice_results_ui::session::WaveformLook,
    ) {
        let looks = &mut self.session.waveform_looks;
        let changed = if look == rspice_results_ui::session::WaveformLook::default() {
            looks.remove(key).is_some()
        } else {
            match looks.get_mut(key) {
                Some(held) if *held == look => false,
                Some(held) => {
                    *held = look;
                    true
                }
                None => {
                    looks.insert(key.clone(), look);
                    true
                }
            }
        };
        if changed {
            self.models.invalidate();
        }
    }

    /// Draw `key`'s signal in `color` from this frame on, or with `None` in
    /// its own colour: the view that keeps it was just given the colour.
    pub(super) fn draw_waveform_color(
        &mut self,
        key: &SourceWaveformPresentationKey,
        color: Option<TraceColor>,
    ) {
        let colors = &mut self.session.waveform_colors;
        let changed = match color {
            Some(color) => match colors.get_mut(key) {
                Some(held) => std::mem::replace(held, color) != color,
                None => {
                    colors.insert(key.clone(), color);
                    true
                }
            },
            None => colors.remove(key).is_some(),
        };
        if changed {
            self.models.invalidate();
        }
    }

    /// Both frame preparation and direct plot/readout actions cross this
    /// boundary. A repeated display version cannot authorize cached data from
    /// a restored history, and nested source edits cannot bypass invalidation.
    pub(super) fn synchronize_wave_caches(&mut self, simulation: &crate::state::SimulationState) {
        let source = (
            simulation.retained.runs.revision(),
            simulation.view.data_version,
        );
        let selection = (
            simulation.view.shown.run(),
            simulation.view.active_analysis_idx,
        );
        if self.wave_cache_source.as_ref() == Some(&source) {
            return;
        }
        // Only a change to the history changes samples. A new selection or
        // overlay moves the data version alone, and the decimated and derived
        // series, each keyed by its run, analysis and trace, still hold.
        let history_changed = self
            .wave_cache_source
            .as_ref()
            .is_none_or(|(revision, _)| *revision != source.0);
        // Selecting another run or analysis, and nothing else, moves the
        // data version by one, as a document's pane on another analysis
        // does each time it is drawn: the strip models are keyed by the run
        // they show and hold every analysis of it, so they still hold.
        let reselected = !history_changed
            && selection != self.wave_cache_selection
            && self
                .wave_cache_source
                .as_ref()
                .is_some_and(|(_, version)| version.wrapping_add(1) == source.1);
        self.wave_cache_source = Some(source);
        self.wave_cache_selection = selection;
        let drawn = simulation.display_runs();
        // A change of a run that is not drawn, as one still running makes
        // many times a second, leaves everything read from the others.
        let change = if history_changed {
            self.run_contents
                .refresh(&simulation.retained.runs, |dataset| {
                    drawn.iter().any(|run| run.dataset_id == dataset)
                })
        } else {
            run_contents::ContentChange::default()
        };
        for run in drawn {
            self.run_contents.draw(run);
        }
        if change.results {
            self.samples_generation = self.samples_generation.wrapping_add(1);
            self.session.cache.invalidate();
            self.session.derived = DerivedSeries::default();
        }
        if change.results || change.names || !(history_changed || reselected) {
            self.models.invalidate();
        }
        self.session.derived.ensure_version(self.samples_generation);
    }

    pub(super) fn reconcile_expression_projection(
        &mut self,
        simulation: &crate::state::SimulationState,
    ) {
        let Some(run) = simulation.active_run() else {
            self.session.exprs.clear();
            self.session.expr_projection_keys.clear();
            return;
        };
        let current = run
            .analyses
            .iter()
            .enumerate()
            .map(|(index, analysis)| {
                (
                    index,
                    AnalysisPresentationKey::new(run.dataset_id, analysis),
                )
            })
            .collect::<Vec<_>>();

        // An ordinal row may be imported only while it still names the
        // identity it named when this projection was emitted. A reorder
        // therefore cannot relabel an expression as belonging to the new
        // occupant of the same slot.
        for (index, key) in &current {
            let may_import = self
                .session
                .expr_projection_keys
                .get(index)
                .is_none_or(|projected| projected == key);
            if may_import && let Some(projected) = self.session.exprs.get(index) {
                self.session.analysis_exprs.insert(*key, projected.clone());
            }
        }
        self.session.exprs = current
            .iter()
            .filter_map(|(index, key)| {
                self.session
                    .analysis_exprs
                    .get(key)
                    .cloned()
                    .map(|exprs| (*index, exprs))
            })
            .collect();
        self.session.expr_projection_keys = current.into_iter().collect();
    }

    pub(crate) fn expression_entries_for_analysis(
        &mut self,
        simulation: &crate::state::SimulationState,
        analysis: AnalysisPresentationKey,
    ) -> Vec<(ResultExpressionPresentationKey, ExprTrace)> {
        self.reconcile_expression_projection(simulation);
        self.session
            .analysis_exprs
            .get(&analysis)
            .map(|traces| {
                traces
                    .iter()
                    .cloned()
                    .map(|trace| {
                        (
                            ResultExpressionPresentationKey::new(analysis, trace.text.clone()),
                            trace,
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn add_expression_trace(
        &mut self,
        simulation: &crate::state::SimulationState,
        key: AnalysisPresentationKey,
        text: String,
    ) -> Result<bool, String> {
        self.reconcile_expression_projection(simulation);
        let run = simulation.active_run().ok_or_else(|| {
            "Select a retained result dataset before plotting an expression.".to_owned()
        })?;
        let (analysis_index, _) = key
            .resolve(run)
            .ok_or_else(|| "The selected result analysis is no longer retained.".to_owned())?;
        let traces = self.session.analysis_exprs.entry(key).or_default();
        if let Some(trace) = traces.iter_mut().find(|trace| trace.text == text) {
            // Explicitly re-evaluating an expression that reads magnitudes
            // adopts rectangular arithmetic. Merely opening the document
            // does not.
            let upgraded = trace.complex_policy.reads_magnitudes();
            trace.complex_policy = crate::state::ComplexExpressionPolicy::Rectangular;
            self.session.sync_expression_projection(key, analysis_index);
            return Ok(upgraded);
        }
        traces.push(ExprTrace {
            text,
            complex_policy: crate::state::ComplexExpressionPolicy::Rectangular,
            visible: true,
        });
        self.session.sync_expression_projection(key, analysis_index);
        Ok(true)
    }

    pub(crate) fn toggle_expression_visibility_by_key(
        &mut self,
        simulation: &crate::state::SimulationState,
        key: &ResultExpressionPresentationKey,
    ) -> Result<(), String> {
        self.reconcile_expression_projection(simulation);
        let run = simulation.active_run().ok_or_else(|| {
            "The expression's retained dataset is no longer available.".to_owned()
        })?;
        let (analysis_index, _) = key.analysis().resolve(run).ok_or_else(|| {
            "The expression's retained analysis is no longer available.".to_owned()
        })?;
        let traces = self
            .session
            .analysis_exprs
            .get_mut(&key.analysis())
            .ok_or_else(|| "The selected expression no longer exists.".to_owned())?;
        let mut matches = traces.iter_mut().filter(|trace| trace.text == key.text());
        let trace = matches
            .next()
            .filter(|_| matches.next().is_none())
            .ok_or_else(|| "The selected expression no longer resolves uniquely.".to_owned())?;
        trace.visible = !trace.visible;
        self.session
            .sync_expression_projection(key.analysis(), analysis_index);
        Ok(())
    }

    /// What the project keeps of Results beside its visualization
    /// documents: the reader's signal sets and kept expressions. What the
    /// reader made of a run is its view's.
    pub(crate) fn kept_in_results(&self) -> KeptInResults {
        KeptInResults {
            signal_sets: self.signal_sets.clone(),
            expressions: self.kept_expressions.clone(),
        }
    }

    /// Keep `text` under the next free name. One already kept stays under the
    /// name it has.
    pub(crate) fn keep_expression(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() || self.keeps_expression(text) {
            return;
        }
        // Past the highest name in use, so a name taken off the list by its
        // removal is not mistaken for the one that had it before.
        let highest = self
            .kept_expressions
            .iter()
            .filter_map(|kept| {
                let number = kept.name.strip_prefix(['E', 'e'])?;
                number.parse::<usize>().ok()
            })
            .max()
            .unwrap_or(0);
        self.kept_expressions.push(KeptExpression {
            name: format!("E{}", highest + 1),
            text: text.to_owned(),
        });
    }

    /// Whether `text` is kept.
    pub(crate) fn keeps_expression(&self, text: &str) -> bool {
        self.kept_expressions.iter().any(|kept| kept.text == text)
    }

    /// Give the expression kept as `name` the name `typed`, one an expression
    /// can read and no other has, and return it. No other kept expression
    /// reads it: each is kept with the names it read written out.
    pub(crate) fn rename_kept_expression(
        &mut self,
        name: &str,
        typed: &str,
    ) -> Result<String, String> {
        let others = self
            .kept_expressions
            .iter()
            .map(|kept| kept.name.as_str())
            .filter(|other| *other != name);
        let typed = rspice_results::calculator::kept::kept_name(typed, others)?;
        let kept = self
            .kept_expressions
            .iter_mut()
            .find(|kept| kept.name == name)
            .ok_or_else(|| format!("{name} is no longer kept."))?;
        kept.name.clone_from(&typed);
        Ok(typed)
    }

    /// Release discarded local state and source-derived caches together.
    pub(crate) fn retain_datasets(&mut self, retained: &HashSet<DatasetId>) {
        self.retained_history_revision = None;
        self.session.retain_datasets(retained);
        let live = |analysis: AnalysisPresentationKey| retained.contains(&analysis.dataset_id());
        if self
            .event_order_cache
            .as_ref()
            .is_some_and(|cache| !live(cache.analysis))
        {
            self.event_order_cache = None;
        }
        self.network_matrix.retain_datasets(retained);
        self.analysis_expr_cache
            .retain(|(analysis, _), _| live(*analysis));
        self.expression_jobs.retain(|(analysis, _), evaluating| {
            let kept = live(*analysis);
            if !kept {
                evaluating.job.cancel();
            }
            kept
        });
        self.retained_evidence_validity
            .retain(|analysis, _| live(*analysis));
        self.evidence_checks.retain(live);
        self.dataset_digests
            .retain(|dataset, _| retained.contains(dataset));
        self.noise_spectrum_shapes
            .retain(|analysis, _| live(*analysis));
        self.structural_gates
            .retain(|(analysis, _), _| live(*analysis));
        self.plans = view_plans::ViewPlans::default();
    }

    /// Bring dataset-scoped presentation state in step with the retained
    /// history, at whatever moment the workspace next looks at it.
    ///
    /// Pruning happens in several places inside the simulation state, which
    /// has no reach into presentation state at all. Reconciling against the
    /// retained set here gives that one owner. Unchanged history is checked
    /// through its mutation revision without allocating another dataset set.
    pub fn reconcile_retained_datasets(&mut self, simulation: &crate::state::SimulationState) {
        let revision = simulation.retained.runs.revision();
        if self.retained_history_revision.as_ref() == Some(&revision) {
            return;
        }
        frame_work::note(frame_work::DatasetWalk::RetainedHistoryScan);
        let retained: HashSet<DatasetId> = simulation
            .retained
            .runs
            .iter()
            .map(|run| run.dataset_id)
            .collect();
        if retained == self.retained_datasets {
            self.retained_history_revision = Some(revision);
            return;
        }
        self.retain_datasets(&retained);
        self.retained_datasets = retained;
        self.retained_history_revision = Some(revision);
    }

    /// Restore a strip addressed by the current run's transient ordinal.
    /// Command/search integrations may still produce an ordinal, but the
    /// retained presentation state is removed by its stable identity.
    pub fn restore_analysis_strip(
        &mut self,
        simulation: &crate::state::SimulationState,
        analysis_index: usize,
    ) {
        let Some(run) = simulation.active_run() else {
            return;
        };
        let Some(analysis) = run.analyses.get(analysis_index) else {
            return;
        };
        self.session
            .hidden_strips
            .remove(&AnalysisPresentationKey::new(run.dataset_id, analysis));
    }
}

/// The project lifecycle captures what it saves of Results through this.
impl rspice_app_services::workbench::lifecycle::project_lifecycle::KeptInResultsSource
    for ResultsState
{
    fn kept_in_results(&self) -> KeptInResults {
        Self::kept_in_results(self)
    }
}

#[cfg(test)]
mod tests;
