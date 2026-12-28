//! Event source validation, history cache lifetime and selection recovery.

use super::{AnalysisPresentationKey, ResultIdentity, ResultsParts, ResultsReads};
use crate::state::{AnalysisResult, AnalysisResultPayload, RunHistoryRevision};
#[cfg(test)]
use crate::state::{AnalysisType, RetainedTrace};
#[cfg(test)]
use crate::workbench::documents::result_document::test_host::ResultsTestHost;
use egui::Ui;
use rspice_results::events::projection::EventOrder;
#[cfg(test)]
use rspice_results::events::projection::{
    BusRadix, EventRow, EventSelectionSource, event_row_at_name, event_row_from_entry,
};
use rspice_results::result_presentation::ResultViewer;
use rspice_results_ui::events::{
    self as viewer, DigitalEventSelection, EventAbsence, EventOrigin, SelectionAbsence,
    event_row_for_selection,
};
use rspice_ui_kit::tokens::Tokens;
use std::sync::Arc;
#[cfg(test)]
use viewer::EventRowSelection;
#[cfg(test)]
mod source_tests;
fn active_event_origin(state: ResultsReads<'_>) -> EventOrigin<'_> {
    if let Some(source) = state
        .model
        .simulation
        .active_analysis()
        .and_then(|analysis| analysis.import_source.as_ref())
    {
        EventOrigin::Imported(source)
    } else if state
        .model
        .simulation
        .active_analysis()
        .and_then(AnalysisResult::provenance)
        .is_some()
        && state
            .model
            .simulation
            .active_run()
            .is_some_and(|run| run.prepared_receipt().is_some())
    {
        EventOrigin::Native
    } else {
        EventOrigin::Unrecorded
    }
}
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EventOrderCache {
    pub analysis: AnalysisPresentationKey,
    source: (RunHistoryRevision, u64),
    expanded: std::collections::BTreeSet<String>,
    order: Arc<EventOrder>,
}
fn event_order(state: &mut ResultsParts<'_>) -> Option<Arc<EventOrder>> {
    let run = state.model.simulation.active_run()?;
    let analysis = state.model.simulation.active_analysis()?;
    let key = AnalysisPresentationKey::new(run.dataset_id, analysis);
    let source = (
        state.model.simulation.retained.runs.revision(),
        state.model.simulation.view.data_version,
    );
    let expanded = &state.results.session.expanded_event_buses;
    if let Some(cache) = &state.results.event_order_cache
        && cache.analysis == key
        && cache.source == source
        && &cache.expanded == expanded
    {
        return Some(Arc::clone(&cache.order));
    }
    if !analysis_is_renderable(analysis)
        || !super::retained_evidence_is_valid(state.results_reads(), key)
    {
        return None;
    }
    let order = Arc::new(build_event_order(analysis, expanded));
    state.results.event_order_cache = Some(EventOrderCache {
        analysis: key,
        source,
        expanded: expanded.clone(),
        order: Arc::clone(&order),
    });
    Some(order)
}
pub(super) fn analysis_is_renderable(analysis: &AnalysisResult) -> bool {
    rspice_results::renderability::event_history_is_renderable(
        analysis,
        super::frame_work::note_scan,
    )
}
pub(super) fn active_analysis_is_renderable(state: ResultsReads<'_>) -> bool {
    let Some(run) = state.model.simulation.active_run() else {
        return false;
    };
    let Some(analysis) = state.model.simulation.active_analysis() else {
        return false;
    };
    (analysis.data.checks.has_messages()
        || super::analysis_answers_structural_gate(
            state,
            run.dataset_id,
            analysis,
            super::StructuralGate::EventHistory,
        ))
        && super::analysis_evidence_is_valid(state, run.dataset_id, analysis)
}

/// Whether the active analysis kept events, rather than only its checks'
/// messages.
fn active_analysis_kept_events(state: ResultsReads<'_>) -> bool {
    state.model.simulation.active_run().is_some_and(|run| {
        state
            .model
            .simulation
            .active_analysis()
            .is_some_and(|analysis| {
                super::analysis_answers_structural_gate(
                    state,
                    run.dataset_id,
                    analysis,
                    super::StructuralGate::EventHistory,
                )
            })
    })
}
fn build_event_order(
    analysis: &AnalysisResult,
    expanded: &std::collections::BTreeSet<String>,
) -> EventOrder {
    super::frame_work::note(super::frame_work::DatasetWalk::EventOrder);
    rspice_results::events::projection::build_event_order(analysis, expanded, || {
        super::frame_work::note(super::frame_work::DatasetWalk::EventProjectionScan);
    })
}
#[cfg(test)]
fn event_rows(analysis: &AnalysisResult) -> Vec<EventRow<'_>> {
    build_event_order(analysis, &std::collections::BTreeSet::new())
        .rows()
        .iter()
        .copied()
        .enumerate()
        .filter_map(|(index, entry)| {
            event_row_from_entry(analysis, &[], BusRadix::Binary, entry, index + 1)
        })
        .collect()
}
pub fn show(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    let Some((analysis_key, structurally_renderable)) =
        state.model.simulation.active_run().and_then(|run| {
            state.model.simulation.active_analysis().map(|analysis| {
                (
                    AnalysisPresentationKey::new(run.dataset_id, analysis),
                    super::analysis_answers_structural_gate(
                        state.results_reads(),
                        run.dataset_id,
                        analysis,
                        super::StructuralGate::EventHistory,
                    ),
                )
            })
        })
    else {
        viewer::show_absent(ui, EventAbsence::NoDataset);
        return;
    };
    let messages_only = !structurally_renderable
        && state
            .model
            .simulation
            .active_analysis()
            .is_some_and(|analysis| analysis.data.checks.has_messages());
    if !structurally_renderable && !messages_only {
        viewer::show_absent(ui, EventAbsence::NoEvents);
        return;
    }
    if !super::retained_evidence_is_valid(state.results_reads(), analysis_key) {
        viewer::show_absent(ui, EventAbsence::InvalidEvidence);
        return;
    }
    let numbers = event_numbers(state);
    let result = ResultIdentity::new(analysis_key, state.results.samples_generation);
    let response = if messages_only {
        // A run that kept no events and whose checks reported messages is
        // its Messages list alone.
        let analysis = state
            .model
            .simulation
            .active_analysis()
            .expect("active analysis resolved above");
        let axis = viewer::waveform_axis(&analysis.data).unwrap_or_default();
        let messages = viewer::held_event_messages(ui.ctx(), result, &analysis.data.checks, axis);
        viewer::show_message_list(
            ui,
            &messages,
            &state.results.session.event_filter,
            numbers,
            result,
        )
    } else {
        let Some(cache) = event_order(state) else {
            return;
        };
        let analysis = state
            .model
            .simulation
            .active_analysis()
            .expect("active analysis resolved above");
        let messages = viewer::held_event_messages(
            ui.ctx(),
            result,
            &analysis.data.checks,
            viewer::event_axis(&analysis.data, &cache),
        );
        viewer::show(
            ui,
            &viewer::EventView {
                result,
                analysis: &analysis.data,
                order: &cache,
                origin: active_event_origin(state.results_reads()),
                radix: state.results.session.event_bus_radix,
                expanded: &state.results.session.expanded_event_buses,
                selected: state.results.session.selected_digital_event.as_ref(),
                numbers,
                filter: &state.results.session.event_filter,
                messages: &messages,
            },
        )
    };
    let viewer::EventResponse {
        requested,
        toggled_bus,
        place_cursor,
        show_in_waves,
    } = response;
    let tokens = Tokens::get(ui.ctx());
    if let Some(time) = place_cursor {
        jump_to_time(state, &tokens, time, false);
    }
    if let Some(time) = show_in_waves {
        jump_to_time(state, &tokens, time, true);
    }
    if let Some(selection) = requested {
        state.results.session.selected_digital_event = Some(selection);
    }
    if let Some(bus) = toggled_bus
        && !state.results.session.expanded_event_buses.remove(&bus)
    {
        state.results.session.expanded_event_buses.insert(bus);
    }
}

/// The events the sheet lists, or the messages while it lists those, in its
/// words, for a printed page: what the search and the window keep.
pub(super) fn printed(
    state: ResultsReads<'_>,
) -> Vec<(String, rspice_results_ui::printed::PrintedTable)> {
    let simulation = &state.model.simulation;
    let Some((run, analysis)) = simulation.active_run().zip(simulation.active_analysis()) else {
        return Vec::new();
    };
    let key = AnalysisPresentationKey::new(run.dataset_id, analysis);
    let session = &state.results.session;
    let expanded = &session.expanded_event_buses;
    let order = active_analysis_kept_events(state).then(|| {
        let cache = state.results.event_order_cache.as_ref();
        cache
            .filter(|cache| cache.analysis == key && &cache.expanded == expanded)
            .map_or_else(
                || Arc::new(build_event_order(analysis, expanded)),
                |cache| Arc::clone(&cache.order),
            )
    });
    let axis = match &order {
        Some(order) => viewer::event_axis(&analysis.data, order),
        None => viewer::waveform_axis(&analysis.data).unwrap_or_default(),
    };
    viewer::printed(
        &analysis.data,
        order.as_deref(),
        &viewer::event_messages(&analysis.data.checks, axis),
        session.event_bus_radix,
        viewer::EventNumbers {
            significant_digits: state.shown_digits(),
            quantity_policy: state.model.preferences.quantity_presentation_policy(),
        },
        &session.event_filter,
    )
}

/// Put the stepping cursor on `time` on the active analysis' waveform
/// strip, scrolled into view, and turn to the Waves sheet when `show_waves`
/// asks and Waves plots the analysis. One it does not plot keeps the cursor
/// on its own strip, and the sheet stays.
pub(super) fn jump_to_time(
    state: &mut ResultsParts<'_>,
    tokens: &Tokens,
    time: f64,
    show_waves: bool,
) {
    let Some((key, index)) = state.model.simulation.active_run().and_then(|run| {
        let index = state.model.simulation.view.active_analysis_idx?;
        Some((
            AnalysisPresentationKey::new(run.dataset_id, run.analyses.get(index)?),
            index,
        ))
    }) else {
        return;
    };
    let waves_plots_it =
        super::viewer_availability(state.results_reads(), ResultViewer::Waves).available;
    let presentation = state.results_reads().presentation_policy();
    let models = super::waves::cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        tokens,
    );
    let session = &mut state.results.session;
    match models.iter().find(|model| model.analysis_key == key) {
        Some(model) => {
            rspice_results_ui::waves::navigation::place_stepping_cursor(session, model, time);
            if show_waves && waves_plots_it {
                session.viewer = ResultViewer::Waves;
            }
        }
        None => {
            let id = session.stepping_cursor;
            if session.cursor_strip != Some(index) {
                session.clear_cursors();
                session.cursor_strip = Some(index);
                session.stepping_cursor = id;
            }
            session.arm_cursor_tool();
            session.cursors.set(id, time);
        }
    }
}

/// The Events sheet's bar: the list, the search and the window, the radix
/// when the run declares a bus, and the way to Verify's Checks view.
pub(super) fn domain_bar(ui: &mut Ui, state: &mut ResultsParts<'_>) -> bool {
    let Some(analysis) = state.model.simulation.active_analysis() else {
        return false;
    };
    let declares_bus = analysis.result_payload.as_ref().is_some_and(|payload| {
        matches!(
            payload,
            AnalysisResultPayload::TransientEvents { digital_buses, .. }
                if !digital_buses.is_empty()
        )
    });
    let events = active_analysis_kept_events(state.results_reads());
    let axis = state
        .results
        .event_order_cache
        .as_ref()
        .filter(|cache| {
            state.model.simulation.active_run().is_some_and(|run| {
                cache.analysis == AnalysisPresentationKey::new(run.dataset_id, analysis)
            })
        })
        .map(|cache| viewer::event_axis(&analysis.data, &cache.order))
        .or_else(|| (!events).then(|| viewer::waveform_axis(&analysis.data).unwrap_or_default()));
    let messages =
        axis.zip(super::shown_result(state.results_reads()))
            .map_or(0, |(axis, result)| {
                viewer::held_event_messages(ui.ctx(), result, &analysis.data.checks, axis).len()
            });
    let session = &mut state.results.session;
    let bar = viewer::domain_bar(
        ui,
        viewer::EventBar {
            radix: declares_bus.then_some(&mut session.event_bus_radix),
            filter: &mut session.event_filter,
            messages,
            events,
        },
    );
    if bar.open_checks {
        state
            .workbench
            .outbox
            .push(crate::workbench::framework::requests::OpenInVerify {
                page: crate::state::VerificationPage::Checks,
                specification: None,
                check: None,
            });
    }
    true
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EventSelectionBlock {
    reason: SelectionAbsence,
    /// Whether the selection itself is unrecoverable and should be dropped.
    /// A dataset that is merely not open right now is not: it can come back,
    /// and dropping the selection would lose the reader's place for a
    /// condition that is about the workspace rather than about the evidence.
    stale: bool,
}
fn event_selection_block(
    state: &mut ResultsParts<'_>,
    selection: &DigitalEventSelection,
) -> Option<EventSelectionBlock> {
    let block = |reason, stale| Some(EventSelectionBlock { reason, stale });
    let Some(run) = state.model.simulation.active_run() else {
        return block(SelectionAbsence::NoDataset, false);
    };
    let Some((analysis_index, _)) = selection.analysis.resolve(run) else {
        if state
            .model
            .simulation
            .retained
            .runs
            .iter()
            .any(|run| selection.analysis.resolve(run).is_some())
        {
            return block(SelectionAbsence::OtherDataset, false);
        }
        return block(SelectionAbsence::UnretainedAnalysis, true);
    };
    if state.model.simulation.view.active_analysis_idx != Some(analysis_index) {
        return block(SelectionAbsence::OtherAnalysis, false);
    }
    let Some(order) = event_order(state) else {
        return block(SelectionAbsence::InvalidEvidence, false);
    };
    let analysis = state.model.simulation.active_analysis()?;
    if event_row_for_selection(
        analysis,
        order.buses(),
        state.results.session.event_bus_radix,
        selection,
    )
    .is_none()
    {
        return block(SelectionAbsence::UnretainedRow, true);
    }
    None
}
/// The reader's significant digits and copied-value format, for every number
/// the event sheet and its inspector state.
fn event_numbers(state: &ResultsParts<'_>) -> viewer::EventNumbers {
    viewer::EventNumbers {
        significant_digits: usize::from(
            state
                .results_reads()
                .presentation_policy()
                .displayed_significant_digits()
                .get(),
        ),
        quantity_policy: state.model.preferences.quantity_presentation_policy(),
    }
}

pub fn right_panel(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    let Some(selection) = state.results.session.selected_digital_event.clone() else {
        viewer::selection_absent(ui, SelectionAbsence::Unselected);
        return;
    };
    if let Some(block) = event_selection_block(state, &selection) {
        if block.stale {
            state.results.session.selected_digital_event = None;
        }
        viewer::selection_absent(ui, block.reason);
        return;
    }
    let radix = state.results.session.event_bus_radix;
    let numbers = event_numbers(state);
    let Some(order) = event_order(state) else {
        return;
    };
    let buses = order.buses();
    let Some(event) = state
        .model
        .simulation
        .active_run()
        .and_then(|run| selection.analysis.resolve(run))
        .and_then(|(_, analysis)| event_row_for_selection(analysis, buses, radix, &selection))
    else {
        // Unreachable: the block above resolved this exact row over the same
        // unchanged state. Stated rather than asserted, because a panel that
        // says nothing is the defect this function is fixing.
        viewer::selection_absent(ui, SelectionAbsence::UnretainedRow);
        return;
    };

    let plot = viewer::right_panel(
        ui,
        &event,
        &selection,
        buses,
        radix,
        active_event_origin(state.results_reads()),
        numbers,
    );
    if !plot {
        return;
    }
    // The columns that draw the event's signal: a bus's members, a digital
    // net's `D()`, a real net's `E()`.
    let columns: Vec<String> = match event.value() {
        rspice_results::events::projection::EventValue::Bus(_) => buses
            .iter()
            .find(|bus| bus.name() == selection.trace_name)
            .map(|bus| {
                bus.members()
                    .iter()
                    .map(|net| format!("D({net})"))
                    .collect()
            })
            .unwrap_or_default(),
        rspice_results::events::projection::EventValue::Digital { .. } => {
            vec![format!("D({})", event.signal_name())]
        }
        rspice_results::events::projection::EventValue::Real(_) => {
            vec![format!("E({})", event.signal_name())]
        }
    };
    let time = event.time_s();
    super::waves::plot_event_lanes(state, selection.analysis, &columns, time);
}
#[cfg(test)]
mod tests {
    use super::*;
    use viewer::test_support::committed_events;
    #[test]
    fn current_impulses_offer_an_exact_event_sheet_without_digital_nodes() {
        let mut history = crate::state::current_impulse_history_fixture();
        let mut second = history.traces[0].clone();
        second.owner = rspice_core::CurrentImpulseOwner::DeviceLead {
            device_name: "Q1".into(),
            parameter: "ic".into(),
        };
        second.points[0].time = 0.2;
        history.traces.push(second);
        let analysis = AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_result_payload(
            AnalysisResultPayload::TransientEvents {
                voltage_impulses: None,
                digital_traces: vec![],
                real_traces: vec![],
                digital_buses: vec![],
                current_impulses: Some(history),
                hdl_sources: Vec::new(),
            },
        );
        assert!(analysis_is_renderable(&analysis));
        let order = build_event_order(&analysis, &Default::default());
        assert!(order.exact());
        assert_eq!(order.current_names(), ["I(V1)", "@Q1[ic]"]);
        assert_eq!(order.current_rows(), [(1, 0), (0, 0)]);
        assert!(order.rows().is_empty());
    }
    #[test]
    fn a_running_analysis_offers_the_events_it_has_already_committed() {
        let running = AnalysisResult::live_transient_partial(1, AnalysisType::Transient, "TRAN")
            .with_result_payload(committed_events(&[(0.0, 0), (1.0e-9, 1)]));
        assert!(
            running.is_live_partial(),
            "the fixture must be the provisional result the controller publishes"
        );
        assert!(
            analysis_is_renderable(&running),
            "a run still accepting points has committed events worth showing"
        );

        let failed = AnalysisResult::failed(1, AnalysisType::Transient, "TRAN", "converge")
            .with_result_payload(committed_events(&[(0.0, 0), (1.0e-9, 1)]));
        assert!(
            !analysis_is_renderable(&failed),
            "only a live partial joins successful results; a failure stays out"
        );
    }
    #[test]
    fn an_unresolvable_event_selection_is_explained_rather_than_drawn_empty() {
        use crate::state::SimulationRun;

        let analysis =
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
                RetainedTrace::new("D(clk)", vec![0.0, 1.0, 2.0], vec![0.0, 0.0, 1.0], "#fff"),
            ]);
        let other = AnalysisResult::new(2, AnalysisType::Transient, "TRAN2").with_waveforms(vec![
            RetainedTrace::new("D(clk)", vec![0.0, 1.0, 2.0], vec![0.0, 0.0, 1.0], "#fff"),
        ]);
        let mut run = SimulationRun::new(1);
        run.add_analysis(analysis.clone());
        run.add_analysis(other);
        let dataset_id = run.dataset_id;

        let mut state = ResultsTestHost::default();

        // No dataset at all: explained, and the selection is kept because the
        // dataset can come back.
        let selection = event_rows(&analysis)[1]
            .selection(AnalysisPresentationKey::new(dataset_id, &analysis), &[])
            .unwrap();
        assert_eq!(
            event_selection_block(&mut state.results_parts(), &selection),
            Some(EventSelectionBlock {
                reason: SelectionAbsence::NoDataset,
                stale: false,
            })
        );

        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        assert!(state.model.simulation.select_analysis(0));

        // The row resolves: nothing blocks the inspector.
        assert_eq!(
            event_selection_block(&mut state.results_parts(), &selection),
            None
        );

        // A selection naming an analysis this dataset never retained.
        let mut unretained = selection.clone();
        unretained.analysis = AnalysisPresentationKey::new(
            dataset_id,
            &AnalysisResult::new(99, AnalysisType::Transient, "GONE"),
        );
        assert_eq!(
            event_selection_block(&mut state.results_parts(), &unretained),
            Some(EventSelectionBlock {
                reason: SelectionAbsence::UnretainedAnalysis,
                stale: true,
            })
        );

        // A selection whose trace no longer carries that sample index.
        let mut past_the_end = selection.clone();
        past_the_end.point_index = 97;
        assert_eq!(
            event_selection_block(&mut state.results_parts(), &past_the_end),
            Some(EventSelectionBlock {
                reason: SelectionAbsence::UnretainedRow,
                stale: true,
            })
        );

        // A selection on a retained analysis that is not the active one.
        assert!(state.model.simulation.select_analysis(1));
        assert_eq!(
            event_selection_block(&mut state.results_parts(), &selection),
            Some(EventSelectionBlock {
                reason: SelectionAbsence::OtherAnalysis,
                stale: false,
            })
        );
    }
}
#[cfg(test)]
mod availability_tests {
    use super::*;
    use crate::state::SimulationRun;

    /// Availability fails closed on evidence nobody has validated yet.
    ///
    /// The gate read the workspace validity memo and treated a miss as a
    /// pass, so an analysis whose retained evidence has never been checked —
    /// which is every analysis on the frame it first appears — was offered
    /// regardless of what validation would have said. Its siblings (SOA,
    /// Smith, Optimization) resolve the memo instead of peeking at it, and
    /// therefore close.
    #[test]
    fn never_validated_evidence_is_not_offered_as_an_events_sheet() {
        let payload = AnalysisResultPayload::TransientEvents {
            voltage_impulses: None,
            current_impulses: None,
            digital_traces: vec![crate::state::DigitalEventTraceEvidence {
                node_name: "clk".to_owned(),
                points: vec![crate::state::DigitalEventPointEvidence {
                    time_s: 0.25,
                    value_code: 0,
                }]
                .into(),
            }],
            real_traces: Vec::new(),
            digital_buses: Vec::new(),
            hdl_sources: Vec::new(),
        };
        // A waveform with more coordinates than values is exactly what
        // `validate_retained_evidence` exists to refuse.
        let mut corrupt = RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![0.0, 1.0], "#fff");
        corrupt.y = vec![0.0].into();
        let analysis = AnalysisResult::new(1, AnalysisType::Transient, "TRAN")
            .with_waveforms(vec![corrupt])
            .with_result_payload(payload);
        assert!(
            analysis.validate_retained_evidence().is_err(),
            "the fixture has to be invalid for the gate to have anything to refuse"
        );
        assert!(
            analysis_is_renderable(&analysis),
            "the fixture has to be renderable so only validity can close the gate"
        );

        let mut run = SimulationRun::new(1);
        run.add_analysis(analysis);
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        assert!(
            !active_analysis_is_renderable(state.results_reads()),
            "an unvalidated, invalid analysis was offered its sheet"
        );
    }
}
