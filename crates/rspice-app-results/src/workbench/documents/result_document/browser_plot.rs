//! What plotting a data-browser quantity means: a waveform's tick is its
//! curve on the plot, an event net's or a bus's tick its lane. The browser
//! ticks rows and the strip takes rows dropped on it, so both reach the plot
//! through here.

use rspice_results::result_presentation::{
    ResultArtifactPresentationKey, SourceWaveformPresentationKey,
};
use rspice_results_ui::selection::ResultBrowserSelectionKey;
use rspice_results_ui::waves::{StripModel, StripTrace};
use rspice_vocabulary::source_revision::SourceRevision;

use super::{AnalysisPresentationKey, ResultsParts, WavePanePresentationKey, waveform_plotted};

/// Rows dragged out of the data browser: the quantities a drop on the plot
/// puts there, in the order the browser lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultQuantityDrag {
    pub keys: Vec<ResultBrowserSelectionKey>,
}

/// A dragged row's name: a waveform's own, an event net's or a bus's label.
pub(crate) fn drag_name(key: &ResultBrowserSelectionKey) -> &str {
    match key {
        ResultBrowserSelectionKey::Waveform(key) => key.source_name(),
        ResultBrowserSelectionKey::Artifact(key) => {
            let name = key.canonical_name();
            name.rsplit('/').next().unwrap_or(name)
        }
    }
}

/// The identity a declared bus's row carries, before its `name[msb:lsb]`
/// label: one per bus, so ticking one plots that bus alone.
pub(crate) const BUS_ROW_PREFIX: &str = "payload/transient-events/bus/";
/// The identity of the row of an event net the run keeps only as history,
/// before the `D(net)` or `E(net)` name its lane answers to.
pub(crate) const EVENT_NET_ROW_PREFIX: &str = "payload/transient-events/net/";

/// The strip models the result document last built, for a browser row that
/// takes its curve's colour from what the strip drew.
pub(crate) fn last_strip_models<'a>(state: &'a ResultsParts<'_>) -> Option<&'a [StripModel]> {
    state.results.models.last_built()
}

/// The colour the strip drew a waveform's curve in, so its browser row and the
/// Inspector's swatch read in the curve's hue: the strip gives curves their
/// palette places in the order they were plotted, not by column. Before the
/// strip has drawn the analysis, the colour the waveform stores, or the
/// palette place of its column.
pub(crate) fn plotted_signal_color(
    models: Option<&[StripModel]>,
    palette: &[egui::Color32],
    analysis: AnalysisPresentationKey,
    waveform_index: usize,
    stored: &str,
) -> egui::Color32 {
    // A signal of another run drawn by itself is a curve of the shown run's
    // strip, and so are those of every point of a sweep that strip draws.
    let drawn = |trace: &StripTrace, model: &StripModel| {
        let analysis_of = match &trace.picked {
            Some(picked) => picked.key.analysis(),
            None if trace.overlay => return false,
            None => trace
                .family_group_ordinal
                .and_then(|point| model.points.get(point))
                .copied()
                .unwrap_or(model.analysis_key),
        };
        analysis_of == analysis && trace.waveform_index == waveform_index
    };
    models
        .into_iter()
        .flatten()
        .find_map(|model| {
            let mut traces = model.traces.iter();
            let trace = traces.find(|trace| drawn(trace, model))?;
            Some(rspice_results_ui::waves::family_ink::row_ink(model, trace))
        })
        .unwrap_or_else(|| {
            rspice_results_ui::presentation::trace_color(
                stored,
                palette[waveform_index % palette.len()],
            )
        })
}

/// Whether a row's tick is on. A waveform's tick is whether it is on the plot:
/// there is no second record of it that the legend or the Inspector could
/// disagree with.
pub(crate) fn result_quantity_ticked(
    state: &ResultsParts<'_>,
    key: &ResultBrowserSelectionKey,
) -> bool {
    if let ResultBrowserSelectionKey::Artifact(artifact) = key
        && let Some(nets) = event_row_nets(state, artifact)
    {
        return !nets.is_empty()
            && nets
                .iter()
                .all(|net| super::event_net_plotted(state, artifact.analysis(), net));
    }
    match key {
        ResultBrowserSelectionKey::Waveform(key) => result_signal_ticked(state, key),
        ResultBrowserSelectionKey::Artifact(_) => state
            .results
            .session
            .checked_result_quantities
            .contains(key),
    }
}

/// Show `key`'s signal alone on its analysis' plot, as a Probe-tool
/// double-click does: every other curve the plot draws of the analysis comes
/// off, its expressions are hidden, and the signal goes on. The strips the
/// reader arranged are kept, so a curve added back, or brought back by an
/// Undo of this one view edit, returns to the strip it was on.
pub fn plot_alone(state: &mut ResultsParts<'_>, key: &SourceWaveformPresentationKey) {
    let analysis = key.analysis();
    let mut others: Vec<ResultBrowserSelectionKey> = last_strip_models(state)
        .and_then(|models| models.iter().find(|model| model.analysis_key == analysis))
        .map(|model| {
            model
                .traces
                .iter()
                .filter(|trace| {
                    !trace.overlay
                        && !trace.is_expression()
                        && trace.source_waveform_name != key.source_name()
                })
                .map(|trace| {
                    ResultBrowserSelectionKey::Waveform(SourceWaveformPresentationKey::new(
                        analysis,
                        &trace.source_waveform_name,
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    others.dedup();
    set_result_quantities_ticked(state, others.iter(), false);
    let picked: Vec<SourceWaveformPresentationKey> = last_strip_models(state)
        .and_then(|models| models.iter().find(|model| model.analysis_key == analysis))
        .into_iter()
        .flat_map(|model| &model.traces)
        .filter_map(|trace| trace.picked.as_ref())
        .filter(|picked| picked.key.source_name() != key.source_name())
        .map(|picked| picked.key.clone())
        .collect();
    for other in &picked {
        let simulation = &mut state.model.simulation;
        simulation.plot_signal_of_another_run(other, false);
    }
    state
        .results
        .reconcile_expression_projection(&state.model.simulation);
    let shown = state
        .model
        .simulation
        .active_run()
        .and_then(|run| analysis.resolve(run))
        .map(|(index, _)| index);
    if let Some(index) = shown
        && let Some(expressions) = state.results.session.analysis_exprs.get_mut(&analysis)
        && expressions.iter().any(|expression| expression.visible)
    {
        for expression in expressions.iter_mut() {
            expression.visible = false;
        }
        state
            .results
            .session
            .sync_expression_projection(analysis, index);
    }
    set_result_quantity_ticked(
        state,
        &ResultBrowserSelectionKey::Waveform(key.clone()),
        true,
    );
    state.results.session.waveform_visibility.replot_first(key);
    state.results.models.invalidate();
}

/// Let each curve of `analysis` the plot draws without holding a palette
/// place, as one plotted before a restored session does, hold the place it
/// is drawn at, so a signal plotted next takes a colour none of them has.
fn adopt_drawn_places(state: &mut ResultsParts<'_>, analysis: AnalysisPresentationKey) {
    let held = state
        .results
        .session
        .waveform_visibility
        .plot_places(analysis);
    let drawn: Vec<(SourceWaveformPresentationKey, usize)> = last_strip_models(state)
        .and_then(|models| models.iter().find(|model| model.analysis_key == analysis))
        .map(|model| {
            model
                .traces
                .iter()
                .filter(|trace| {
                    !trace.overlay
                        && !trace.is_expression()
                        && !held.contains_key(trace.source_waveform_name.as_str())
                })
                .filter_map(|trace| {
                    let place = trace.palette_slot?.checked_sub(model.dataset_plotted)?;
                    Some((
                        SourceWaveformPresentationKey::new(analysis, &trace.source_waveform_name),
                        place,
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    for (key, place) in &drawn {
        state
            .results
            .session
            .waveform_visibility
            .adopt_plot_place(key, *place);
    }
}

/// Give `key`'s curve a strip of its own under the others once the plot
/// draws it, as a Command-click with the Probe tool asks.
pub fn plot_on_own_strip(state: &mut ResultsParts<'_>, key: SourceWaveformPresentationKey) {
    set_result_quantity_ticked(
        state,
        &ResultBrowserSelectionKey::Waveform(key.clone()),
        true,
    );
    state.results.placement_pending = Some(super::StripPlacement {
        analysis: key.analysis(),
        curve: super::PlacedCurve::Signal(key.source_name().to_owned()),
        onto: super::StripChoice::Own,
    });
    state.results.models.invalidate();
}

pub fn set_result_quantity_ticked(
    state: &mut ResultsParts<'_>,
    key: &ResultBrowserSelectionKey,
    ticked: bool,
) {
    // An event net's row plots its lane; a bus row plots the bus, its
    // members, which the strip then draws as one bus lane.
    if let ResultBrowserSelectionKey::Artifact(artifact) = key
        && let Some(nets) = event_row_nets(state, artifact)
    {
        for net in &nets {
            super::set_event_net_plotted(state, artifact.analysis(), net, ticked);
        }
        super::persistent_document::keep_event_ticks(state, artifact.analysis());
        if ticked && !nets.is_empty() {
            reveal_strip(state, artifact.analysis());
        }
        return;
    }
    match key {
        ResultBrowserSelectionKey::Waveform(key) => set_result_signal_plotted(state, key, ticked),
        ResultBrowserSelectionKey::Artifact(_) => {
            let checked = &mut state.results.session.checked_result_quantities;
            if ticked {
                checked.insert(key.clone());
            } else {
                checked.remove(key);
            }
        }
    }
}

/// Tick or untick every quantity of `keys`, as "Tick visible quantities", a
/// Shift range, "Plot all" and a saved set do: each signal is found in its
/// analysis's index of signals by name, where finding them one at a time
/// walked a million-column analysis once for each signal.
pub fn set_result_quantities_ticked<'k>(
    state: &mut ResultsParts<'_>,
    keys: impl IntoIterator<Item = &'k ResultBrowserSelectionKey>,
    ticked: bool,
) {
    let keys = keys.into_iter().collect::<Vec<_>>();
    if ticked && !state.results.set_aside.signals.is_empty() {
        let plotted: std::collections::HashSet<_> = keys
            .iter()
            .filter_map(|key| match key {
                ResultBrowserSelectionKey::Waveform(signal) => Some(signal),
                ResultBrowserSelectionKey::Artifact(_) => None,
            })
            .collect();
        let kept = &mut state.results.set_aside.signals;
        kept.retain(|(_, held)| !plotted.contains(held));
    }
    let found = find_signals(
        &state.model.simulation.retained.runs,
        (
            &state.results.session.signal_indices,
            &state.model.simulation.retained.runs.revision(),
        ),
        &keys,
    );
    let mut gesture = Gesture::default();
    for (key, found) in keys.into_iter().zip(found) {
        match (key, found) {
            (ResultBrowserSelectionKey::Waveform(signal), Some(at))
                if tick_quick_signal(state, signal, at, ticked, &mut gesture) => {}
            (ResultBrowserSelectionKey::Waveform(signal), Some(at)) => {
                set_found_signal_plotted(state, signal, at, ticked);
            }
            (ResultBrowserSelectionKey::Waveform(_), None) => {}
            (ResultBrowserSelectionKey::Artifact(_), _) => {
                set_result_quantity_ticked(state, key, ticked);
            }
        }
    }
    gesture.finish(state);
}

/// What ticking many signals of the quick view at once leaves to do once
/// for them all: the strips to bring back, the signals put on last for the
/// browser's Recent scope, and the cached series to build again once a hide
/// is forgotten. The strip models follow the ticks by the edits they
/// record, as they follow a single tick.
#[derive(Default)]
struct Gesture<'k> {
    revealed: Vec<AnalysisPresentationKey>,
    recent: Vec<&'k SourceWaveformPresentationKey>,
    forgot: bool,
    /// The analyses whose drawn curves hold their palette places.
    placed: Vec<AnalysisPresentationKey>,
}

impl Gesture<'_> {
    fn finish(self, state: &mut ResultsParts<'_>) {
        for analysis in self.revealed {
            reveal_strip(state, analysis);
        }
        for key in self.recent {
            state.results.session.note_recent_signal(key.clone());
        }
        if self.forgot {
            state.results.session.cache.invalidate();
        }
    }
}

/// How many signals the browser's Recent scope lists: of those a gesture
/// puts on, the last so many are noted.
const RECENT_SIGNALS: usize = 24;

/// [`set_found_signal_plotted`] for a signal of the shown run drawn from
/// the quick view's ticks, as one of many a gesture ticks: what is done once
/// for them all is left to `gesture`. `false`, doing nothing, for any other
/// signal.
fn tick_quick_signal<'k>(
    state: &mut ResultsParts<'_>,
    key: &'k SourceWaveformPresentationKey,
    (run_index, analysis_index, waveform_index): (usize, usize, usize),
    plotted: bool,
    gesture: &mut Gesture<'k>,
) -> bool {
    if state.model.simulation.active_run_index() != Some(run_index)
        || state
            .results
            .session
            .persistent_pane_context
            .is_some_and(|context| context.analysis == key.analysis())
    {
        return false;
    }
    let Some(dataset_default) = state.model.simulation.retained.runs[run_index]
        .analyses
        .get(analysis_index)
        .and_then(|analysis| analysis.waveforms.get(waveform_index))
        .map(|waveform| waveform.visible)
    else {
        return true;
    };
    if plotted && !dataset_default && !gesture.placed.contains(&key.analysis()) {
        gesture.placed.push(key.analysis());
        adopt_drawn_places(state, key.analysis());
    }
    let session = &mut state.results.session;
    if session.waveform_visibility(key, dataset_default) != plotted {
        // Put on, a signal the dataset hides is shown; taken off, one it
        // hides is unplotted, not hidden in its pane's legend, and one it
        // shows is hidden.
        let set = match (plotted, dataset_default) {
            (true, false) => Some(true),
            (false, true) => Some(false),
            _ => None,
        };
        session.waveform_visibility.set(key.clone(), set);
        gesture.forgot |= !plotted && !dataset_default;
        if plotted {
            if gesture.recent.len() == 2 * RECENT_SIGNALS {
                gesture.recent.drain(..RECENT_SIGNALS);
            }
            gesture.recent.push(key);
        }
    } else if !plotted && !dataset_default && session.waveform_visibility.get(key) == Some(&false) {
        session.waveform_visibility.set(key.clone(), None);
        gesture.forgot = true;
    }
    if plotted && gesture.revealed.last() != Some(&key.analysis()) {
        gesture.revealed.push(key.analysis());
    }
    true
}

/// Where each signal of `keys` is: its run, analysis and column, found as
/// [`SourceWaveformPresentationKey::resolve`] finds one (a name two columns
/// share finds neither), in each analysis's index, or one walk of an analysis
/// still being run.
fn find_signals(
    runs: &[crate::state::SimulationRun],
    (indices, revision): (
        &rspice_results_ui::signal_index::SignalIndices,
        &crate::state::RunHistoryRevision,
    ),
    keys: &[&ResultBrowserSelectionKey],
) -> Vec<Option<(usize, usize, usize)>> {
    use std::collections::HashMap;
    let mut found = vec![None; keys.len()];
    // Each analysis' signals, with where `keys` holds each: a gesture's keys
    // come mostly one analysis after another.
    let mut wanted: Vec<(AnalysisPresentationKey, Vec<(usize, &str)>)> = Vec::new();
    for (at, key) in keys.iter().enumerate() {
        if let ResultBrowserSelectionKey::Waveform(signal) = key {
            let analysis = signal.analysis();
            let name = (at, signal.source_name());
            match wanted.iter_mut().rev().find(|(held, _)| *held == analysis) {
                Some((_, names)) => names.push(name),
                None => wanted.push((analysis, vec![name])),
            }
        }
    }
    for (analysis_key, asked) in wanted {
        let Some((run_index, run)) = runs
            .iter()
            .enumerate()
            .find(|(_, run)| run.dataset_id == analysis_key.dataset_id())
        else {
            continue;
        };
        let Some((analysis_index, analysis)) = analysis_key.resolve(&run.data) else {
            continue;
        };
        if let Some(index) = indices.index(revision, analysis_key, &analysis.data) {
            let names: Vec<&str> = asked.iter().map(|&(_, name)| name).collect();
            let columns = index.columns(&analysis.data, &names);
            for (&(at, _), column) in asked.iter().zip(columns) {
                found[at] = column.map(|column| (run_index, analysis_index, column));
            }
            continue;
        }
        let mut names = HashMap::<&str, Vec<usize>>::with_capacity(asked.len());
        for (at, name) in asked {
            names.entry(name).or_default().push(at);
        }
        let mut columns = HashMap::<&str, Option<usize>>::with_capacity(names.len());
        for (column, waveform) in analysis.waveforms.iter().enumerate() {
            if names.contains_key(waveform.name.as_str()) {
                columns
                    .entry(waveform.name.as_str())
                    .and_modify(|at| *at = None)
                    .or_insert(Some(column));
            }
        }
        for (name, indices) in names {
            if let Some(Some(column)) = columns.get(name) {
                for index in indices {
                    found[index] = Some((run_index, analysis_index, *column));
                }
            }
        }
    }
    found
}

/// The event nets a row plots, by their `D()` or `E()` column names: an
/// event net's own, or a declared bus's members MSB first. `None` for a row
/// that names neither.
fn event_row_nets(
    state: &ResultsParts<'_>,
    artifact: &ResultArtifactPresentationKey,
) -> Option<Vec<String>> {
    let name = artifact.canonical_name();
    if let Some(net) = name.strip_prefix(EVENT_NET_ROW_PREFIX) {
        return Some(vec![net.to_owned()]);
    }
    let label = name.strip_prefix(BUS_ROW_PREFIX)?;
    let (_, _, analysis) = artifact.resolve(&state.model.simulation.retained.runs)?;
    let Some(crate::state::AnalysisResultPayload::TransientEvents { digital_buses, .. }) =
        analysis.result_payload.as_ref()
    else {
        return None;
    };
    let bus = digital_buses
        .iter()
        .find(|bus| format!("{}[{}:{}]", bus.name, bus.msb, bus.lsb) == label)?;
    Some(bus.members.iter().map(|net| format!("D({net})")).collect())
}

/// For each analysis of a run, in order, the analysis of the active run whose
/// strip draws its signals.
pub(super) type StripHosts = std::sync::Arc<[Option<usize>]>;

/// The analysis of the active run whose strip draws a signal of the analysis
/// at `(run, analysis)`, another run's. `None` when it has none of that kind.
/// Worked out once for each pair of runs, as each row of the browser asks.
fn strip_host(state: &ResultsParts<'_>, (run, analysis): (usize, usize)) -> Option<usize> {
    let simulation = &state.model.simulation;
    let shown = simulation.active_run()?;
    let other = simulation.retained.runs.get(run)?;
    let hosts = state.results.strip_hosts.get_or_insert_with(
        simulation,
        (shown.dataset_id, other.dataset_id),
        || rspice_results_ui::waves::strip_hosts(shown, other).into(),
    );
    hosts.get(analysis).copied().flatten()
}

/// The signals of other runs drawn by themselves on the active run's strips.
pub(crate) fn picked_signals(
    state: &crate::state::SimulationState,
) -> Vec<&SourceWaveformPresentationKey> {
    let signals = &state.view.overlaid_signals;
    let Some(shown) = state.active_run().filter(|_| !signals.is_empty()) else {
        return Vec::new();
    };
    let mut picked = Vec::new();
    for run in &state.retained.runs {
        let Some(of_run) = signals
            .of_run(run.dataset_id)
            .filter(|_| run.dataset_id != shown.dataset_id)
        else {
            continue;
        };
        let hosts = rspice_results_ui::waves::strip_hosts(shown, run);
        let drawn: Vec<_> = run
            .analyses
            .iter()
            .zip(hosts)
            .filter(|(_, host)| host.is_some())
            .map(|(analysis, _)| AnalysisPresentationKey::new(run.dataset_id, analysis))
            .collect();
        picked.extend(
            of_run
                .iter()
                .filter(|signal| drawn.contains(&signal.analysis())),
        );
    }
    picked
}

/// The active run's analysis and waveform that a signal of another run is
/// drawn over while its whole run is overlaid.
fn active_counterpart(
    state: &ResultsParts<'_>,
    key: &SourceWaveformPresentationKey,
) -> Option<(usize, usize, SourceWaveformPresentationKey, String, bool)> {
    let simulation = &state.model.simulation;
    let (run_index, analysis_index, _, waveform) = key.resolve(&simulation.retained.runs)?;
    let run = &simulation.retained.runs[run_index];
    let analysis = &run.analyses[analysis_index];
    let active = simulation.active_run()?;
    active
        .analyses
        .iter()
        .enumerate()
        .find_map(|(index, candidate)| {
            let matched = rspice_results::counterpart::counterpart(active, candidate, run).ok()?;
            if !std::ptr::eq(matched, analysis) {
                return None;
            }
            let (waveform_index, counterpart) = candidate
                .waveforms
                .iter()
                .enumerate()
                .find(|(_, counterpart)| counterpart.name == waveform.name)?;
            Some((
                index,
                waveform_index,
                SourceWaveformPresentationKey::new(
                    AnalysisPresentationKey::new(active.dataset_id, candidate),
                    counterpart.name.clone(),
                ),
                counterpart.name.clone(),
                counterpart.visible,
            ))
        })
}

/// A signal of the active run is ticked while it is on the plot; one of
/// another run while the strip draws it, by itself or with its whole run.
fn result_signal_ticked(state: &ResultsParts<'_>, key: &SourceWaveformPresentationKey) -> bool {
    let simulation = &state.model.simulation;
    let Some((run_index, analysis_index, _, waveform)) = key.resolve(&simulation.retained.runs)
    else {
        return false;
    };
    if simulation.active_run_index() == Some(run_index) {
        return waveform_plotted(
            state.model,
            state.results,
            key,
            &waveform.name,
            waveform.visible,
        );
    }
    simulation.view.overlaid_signals.contains(key)
        && strip_host(state, (run_index, analysis_index)).is_some()
        || simulation.is_dataset_overlaid(key.analysis().dataset_id())
            && active_counterpart(state, key).is_some_and(|(.., key, name, default)| {
                waveform_plotted(state.model, state.results, &key, &name, default)
            })
}

/// Why a signal of another run cannot go on the plot: the run shown has no
/// analysis of its kind, whose strip would draw it.
const NO_STRIP: &str =
    "The run shown has no analysis of this kind, so there is no plot to draw the signal on.";

/// Why ticking `key` would plot nothing, known before it is ticked.
pub(crate) fn overlay_refusal(
    state: &ResultsParts<'_>,
    key: &SourceWaveformPresentationKey,
) -> Option<&'static str> {
    let simulation = &state.model.simulation;
    let (run_index, analysis_index, ..) = key.resolve(&simulation.retained.runs)?;
    (simulation.active_run_index().is_some()
        && simulation.active_run_index() != Some(run_index)
        && strip_host(state, (run_index, analysis_index)).is_none())
    .then_some(NO_STRIP)
}

/// Put a signal on the plot or take it off, at once. A signal of another run
/// goes on by itself, over the active run's curve of its name when it has
/// one, and comes off by itself.
pub(crate) fn set_result_signal_plotted(
    state: &mut ResultsParts<'_>,
    key: &SourceWaveformPresentationKey,
    plotted: bool,
) {
    let Some((run_index, analysis_index, waveform_index, _)) =
        key.resolve(&state.model.simulation.retained.runs)
    else {
        return;
    };
    if plotted {
        let kept = &mut state.results.set_aside.signals;
        kept.retain(|(_, held)| held != key);
    }
    set_found_signal_plotted(
        state,
        key,
        (run_index, analysis_index, waveform_index),
        plotted,
    );
}

/// [`set_result_signal_plotted`] for a signal found at `(run, analysis,
/// column)` of the retained runs.
fn set_found_signal_plotted(
    state: &mut ResultsParts<'_>,
    key: &SourceWaveformPresentationKey,
    (run_index, analysis_index, waveform_index): (usize, usize, usize),
    plotted: bool,
) {
    if state.model.simulation.active_run_index() == Some(run_index) {
        let ticked = state.model.simulation.retained.runs[run_index]
            .analyses
            .get(analysis_index)
            .and_then(|analysis| analysis.waveforms.get(waveform_index))
            .is_some_and(|waveform| {
                waveform_plotted(
                    state.model,
                    state.results,
                    key,
                    &waveform.name,
                    waveform.visible,
                )
            });
        if ticked != plotted {
            super::toggle_visibility(state, analysis_index, waveform_index);
        }
        if plotted {
            reveal_strip(state, key.analysis());
        } else if let Some(waveform) = state.model.simulation.retained.runs[run_index]
            .analyses
            .get(analysis_index)
            .and_then(|analysis| analysis.waveforms.get(waveform_index))
        {
            // Taken off the plot here, a signal is unplotted, not hidden in
            // its pane's legend.
            let dataset_default = waveform.visible;
            state.results.forget_waveform_hide(key, dataset_default);
        }
        return;
    }
    if result_signal_ticked(state, key) == plotted {
        return;
    }
    if !plotted {
        take_off_another_run(state, key);
        return;
    }
    let Some(host) = strip_host(state, (run_index, analysis_index)) else {
        state.workbench.prompt_warning(NO_STRIP);
        return;
    };
    let simulation = &mut state.model.simulation;
    simulation.plot_signal_of_another_run(key, true);
    let strip = simulation.active_run().and_then(|run| {
        Some(AnalysisPresentationKey::new(
            run.dataset_id,
            run.analyses.get(host)?,
        ))
    });
    if let Some(strip) = strip {
        reveal_strip(state, strip);
    }
}

/// Take `key`, a signal of another run, off the plot. A run overlaid whole
/// leaves its other curves there, each now drawn by itself.
pub(super) fn take_off_another_run(
    state: &mut ResultsParts<'_>,
    key: &SourceWaveformPresentationKey,
) {
    let dataset = key.analysis().dataset_id();
    if state.model.simulation.is_dataset_overlaid(dataset) {
        let drawn = crate::workbench::commands::result_navigation::ticked_result_quantities(
            state.model,
            state.results,
        );
        let simulation = &mut state.model.simulation;
        for signal in drawn {
            if let ResultBrowserSelectionKey::Waveform(signal) = signal
                && signal.analysis().dataset_id() == dataset
            {
                simulation.plot_signal_of_another_run(&signal, true);
            }
        }
        simulation.toggle_dataset_overlay(dataset);
    }
    state
        .model
        .simulation
        .plot_signal_of_another_run(key, false);
}

/// The signals that Show only this or Hide all of a pane's trace list took
/// off the plot, each with that pane, whose Show all puts them back. A signal
/// is on the plot or it is not, and one that is not has no row in the list to
/// show it from again. One the reader plots meanwhile is no longer kept, and
/// any other change of the signals of other runs is the reader's own choice
/// of them, which forgets those kept.
#[derive(Debug, Clone, Default)]
pub(crate) struct SetAside {
    signals: Vec<(WavePanePresentationKey, SourceWaveformPresentationKey)>,
    /// The signals of other runs plotted by themselves, as they were left.
    left: SourceRevision,
}

impl SetAside {
    /// Whether the signal `held` for the pane `on` still waits for its Show
    /// all while the signals of other runs plotted by themselves are at `now`.
    fn waits(
        &self,
        (on, held): &(WavePanePresentationKey, SourceWaveformPresentationKey),
        now: &SourceRevision,
    ) -> bool {
        self.left == *now || on.analysis.dataset_id() == held.analysis().dataset_id()
    }

    /// Keep only those that still wait, `now` being where they are left.
    fn leave_at(&mut self, now: SourceRevision) {
        let mut signals = std::mem::take(&mut self.signals);
        signals.retain(|kept| self.waits(kept, &now));
        self.signals = signals;
        self.left = now;
    }
}

/// Take the signals `keys` off the plot until [`put_back`] on `pane`.
pub(super) fn set_aside(
    state: &mut ResultsParts<'_>,
    pane: &WavePanePresentationKey,
    mut keys: Vec<SourceWaveformPresentationKey>,
) {
    // The parts of a complex signal and the members of a family are curves
    // of one signal.
    let mut seen = std::collections::HashSet::new();
    keys.retain(|key| seen.insert(key.clone()));
    let revision = state.model.simulation.view.overlaid_signals.revision();
    state.results.set_aside.leave_at(revision);
    let rows: Vec<_> = keys
        .iter()
        .cloned()
        .map(ResultBrowserSelectionKey::Waveform)
        .collect();
    set_result_quantities_ticked(state, &rows, false);
    let kept = &mut state.results.set_aside;
    kept.signals
        .extend(keys.into_iter().map(|key| (pane.clone(), key)));
    kept.left = state.model.simulation.view.overlaid_signals.revision();
}

/// The signals [`put_back`] plots again for `pane`.
pub(super) fn signals_set_aside<'a>(
    state: &'a ResultsParts<'_>,
    pane: &'a WavePanePresentationKey,
) -> impl Iterator<Item = &'a SourceWaveformPresentationKey> {
    let kept = &state.results.set_aside;
    let simulation = &state.model.simulation;
    let now = simulation.view.overlaid_signals.revision();
    kept.signals
        .iter()
        .filter(move |held| held.0 == *pane && kept.waits(held, &now))
        .map(|(_, key)| key)
        .filter(|key| {
            let dataset = key.analysis().dataset_id();
            simulation.retained.run_by_dataset_id(dataset).is_some()
        })
}

/// Plot the signals [`set_aside`] took off for `pane` again.
pub(super) fn put_back(state: &mut ResultsParts<'_>, pane: &WavePanePresentationKey) {
    let rows: Vec<_> = signals_set_aside(state, pane)
        .cloned()
        .map(ResultBrowserSelectionKey::Waveform)
        .collect();
    let revision = state.model.simulation.view.overlaid_signals.revision();
    state.results.set_aside.leave_at(revision);
    set_result_quantities_ticked(state, &rows, true);
    let kept = &mut state.results.set_aside;
    kept.signals.retain(|(on, _)| on != pane);
    kept.left = state.model.simulation.view.overlaid_signals.revision();
}

/// A strip closed or crowded out by another's maximizing comes back for a
/// curve just put on it.
fn reveal_strip(state: &mut ResultsParts<'_>, analysis: AnalysisPresentationKey) {
    let session = &mut state.results.session;
    session.hidden_strips.remove(&analysis);
    if session
        .maximized_strip
        .is_some_and(|maximized| maximized != analysis)
    {
        session.maximized_strip = None;
    }
}
