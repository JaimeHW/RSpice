//! Retained-history invalidation and source selection for waveform projections.
use super::{ComplexNumberDisplay, ResultsState, SimulationState, StripModel, Tokens};
use crate::product::DatasetId;
use crate::workbench::documents::result_document::{
    EvidenceReading, ExprSeries, PlacedCurve, StripChoice, evidence_reading_over,
};
use rspice_results::result_presentation::SourceWaveformPresentationKey;
use rspice_results_ui::derived::DerivedSeries;
use rspice_results_ui::waves::ProjectionOptions;
use rspice_results_ui::waves::cache::{
    ModelCacheInput, ModelsMaker, ModelsView, apply_waveform_visibility,
};
use std::sync::Arc;

pub(crate) fn cached_models(
    simulation: &SimulationState,
    results: &mut ResultsState,
    complex_display: ComplexNumberDisplay,
    t: &Tokens,
) -> Arc<Vec<StripModel>> {
    let built = results.models.generation();
    let models = built_models(simulation, results, complex_display, t);
    if results.models.generation() != built {
        for model in models.iter() {
            rspice_results_ui::waves::stack::forget_unreadable_window(&mut results.session, model);
        }
    }
    if place_pending_curve(results, &models) {
        return built_models(simulation, results, complex_display, t);
    }
    models
}

/// Put the curve a Command-click probe or the calculator plotted on the strip
/// that was asked for, once the models draw it. Whether the strips were
/// arranged anew.
fn place_pending_curve(results: &mut ResultsState, models: &[StripModel]) -> bool {
    use rspice_results_ui::waves::strip_layout::{self, Curve};
    let Some(asked) = results.placement_pending.as_ref() else {
        return false;
    };
    let drawn = |model: &StripModel| match &asked.curve {
        PlacedCurve::Signal(name) => model
            .traces
            .iter()
            .position(|trace| {
                !trace.overlay && !trace.is_expression() && trace.source_waveform_name == *name
            })
            .map(Curve::Trace),
        PlacedCurve::Expression(text) => model
            .expression_panes
            .iter()
            .find(|expression| expression.text == *text)
            .map(|expression| Curve::Expression(expression.slot)),
    };
    let Some((model, curve)) = models
        .iter()
        .filter(|model| model.analysis_key == asked.analysis)
        .find_map(|model| Some((model, drawn(model)?)))
    else {
        return false;
    };
    // A curve that is where it was asked for already stays there.
    let strips = match &asked.onto {
        StripChoice::Own => strip_layout::move_to_new_strip(model, curve),
        StripChoice::Pane(unit) => model
            .unit_panes()
            .iter()
            .position(|pane| pane.unit == unit)
            .ok_or_else(String::new)
            .and_then(|pane| strip_layout::move_to_strip(model, curve, pane)),
    };
    results.placement_pending = None;
    let Ok(strips) = strips else {
        return false;
    };
    results
        .session
        .strip_layouts
        .insert(model.analysis_key, strips);
    results.models.invalidate();
    true
}

fn built_models(
    simulation: &SimulationState,
    results: &mut ResultsState,
    complex_display: ComplexNumberDisplay,
    t: &Tokens,
) -> Arc<Vec<StripModel>> {
    results.synchronize_wave_caches(simulation);
    results.reconcile_expression_projection(simulation);
    withhold_unsound(simulation, results);
    let failed = |analysis: super::AnalysisPresentationKey, text: &str| {
        results
            .analysis_expr_cache
            .get(&(analysis, text.to_owned()))
            .is_some_and(|cached| cached.series.is_err())
    };
    let expressions = {
        let mut routed: Vec<_> = results
            .session
            .analysis_exprs
            .iter()
            .flat_map(|(analysis, exprs)| {
                exprs.iter().map(|expr| {
                    (
                        analysis.order_key(),
                        expr.text.as_str(),
                        expr.visible,
                        results
                            .session
                            .expression_units
                            .get(&(*analysis, expr.text.clone())),
                        failed(*analysis, &expr.text),
                    )
                })
            })
            .collect();
        routed.sort();
        // The `digital()` ones are logic lanes, coloured by their place.
        let logic = logic_lanes_fingerprint(results);
        rspice_results_ui::waves::stable_hash(&(routed, logic))
    };
    let failed_texts: std::collections::HashSet<_> = results
        .analysis_expr_cache
        .iter()
        .filter(|(_, cached)| cached.series.is_err())
        .map(|(key, _)| key.clone())
        .collect();
    let session = &mut results.session;
    let strips = &session.strip_layouts;
    let whole = simulation.overlaid_dataset_ids();
    let overlaid = rspice_results_ui::waves::Overlaid {
        whole: &whole,
        signals: &simulation.view.overlaid_signals,
    };
    let revision = simulation.retained.runs.revision();
    results.models.get_or_build(
        ModelCacheInput {
            view: ModelsView::drawn(session),
            shown_run: simulation.view.shown.run(),
            overlaid,
            viewer: session.viewer,
            projection: ProjectionOptions {
                phase_continuous: session.presented_phase_continuous(),
                complex_display,
                ac: session.ac_display,
                selection: session.sample_selection.as_ref(),
                hidden_family_traces: &session.hidden_family_traces,
                waveform_visibility: &session.waveform_visibility,
                signals: Some(rspice_results_ui::waves::SignalLookup {
                    indices: &session.signal_indices,
                    revision: &revision,
                }),
            },
            waveform_visibility: &session.waveform_visibility,
            waveform_colors: &session.waveform_colors,
            waveform_looks: &session.waveform_looks,
            expressions,
            x_scales: &session.x_scales,
            strips,
            derived: &mut session.derived,
        },
        t,
        &mut results.plans.envelopes,
        ModelsMaker {
            build: |derived: &mut DerivedSeries,
                    projection: ProjectionOptions<'_>,
                    visibility: &rspice_results_ui::session::VisibilityOverrides| {
            // Whether each analysis is complete, from the memo of its
            // evidence: the validator reads every column of the run.
            let runs = sound_runs(simulation, &results.withheld.analyses);
            let display_runs: Vec<&crate::state::SimulationRun> =
                runs.iter().map(AsRef::as_ref).collect();
            let validity = &results.retained_evidence_validity;
            let checks = &results.evidence_checks;
            let mut built = rspice_results_ui::waves::build_models_over(
                &display_runs,
                Some(overlaid),
                derived,
                t,
                projection,
                |index| {
                    let run = display_runs[0];
                    crate::workbench::documents::result_document::remembered_incomplete_reason(
                        validity,
                        checks,
                        simulation,
                        run.dataset_id,
                        &run.analyses[index],
                    )
                },
            );
            // The forms the reader's strips show a signal in, for every
            // member and overlay run the stack draws.
            rspice_results_ui::waves::project_strips(
                &mut built,
                derived,
                &display_runs,
                strips,
                projection.selection,
            );
            // A running transient's strip frames its run from start to stop while it runs.
            if let Some(run) = simulation.active_run() {
                for model in &mut built {
                    if run
                        .analyses
                        .get(model.analysis_index)
                        .is_some_and(|analysis| analysis.is_live_partial())
                    {
                        model.live_frame = simulation.execution.live_window;
                    }
                }
            }
            apply_waveform_visibility(
                &mut built,
                simulation.active_run().map(AsRef::as_ref),
                visibility,
                &session.waveform_colors,
                projection.hidden_family_traces,
                &t.color.traces,
            );
            rspice_results_ui::waves::cache::apply_waveform_looks(
                &mut built,
                &session.waveform_looks,
            );
            add_logic_lanes(
                &mut built,
                &session.analysis_exprs,
                &results.analysis_expr_cache,
                t,
            );
            super::expressions::route_expressions(
                &mut built,
                simulation,
                &session.analysis_exprs,
                &session.expression_units,
                |analysis, text| failed_texts.contains(&(analysis, text.to_owned())),
            );
            rspice_results_ui::waves::family_ink::ink_families(&mut built, t.color.canvas_bg);
            built
        },
            retick: |derived: &mut DerivedSeries,
                     models: &mut [StripModel],
                     edited: &[&SourceWaveformPresentationKey],
                     projection: ProjectionOptions<'_>| {
                // A strip that draws the reader's expressions routes them by
                // its curves' units, and is built afresh.
                if edited.iter().any(|key| {
                    session
                        .analysis_exprs
                        .get(&key.analysis())
                        .is_some_and(|exprs| !exprs.is_empty())
                }) {
                    return None;
                }
                rspice_results_ui::waves::retick(
                    models,
                    edited,
                    derived,
                    &rspice_results_ui::waves::Retick {
                        run: simulation.active_run()?.as_ref(),
                        options: projection,
                        colors: &session.waveform_colors,
                        looks: &session.waveform_looks,
                        palette: &t.color.traces,
                        ticks: &session.waveform_visibility,
                    },
                )
            },
        },
    )
}

/// The analyses of the runs the stack draws whose saved results it may not
/// draw: those that failed their check, and those still being checked that
/// were never found sound.
#[derive(Debug, Clone, Default)]
pub(in crate::workbench::documents::result_document) struct Withheld {
    analyses: Vec<super::AnalysisPresentationKey>,
    /// What they were worked out from: the retained runs, the checks that had
    /// ended and the runs drawn.
    from: Option<(crate::state::RunHistoryRevision, u64, Vec<DatasetId>)>,
}

/// Bring [`Withheld`] in step with the checks, and have the strips built anew
/// when it changed. Asked once per change, and on each frame a check runs.
fn withhold_unsound(simulation: &SimulationState, results: &mut ResultsState) {
    let runs = simulation.display_runs();
    let from = |results: &ResultsState| {
        Some((
            simulation.retained.runs.revision(),
            results.evidence_checks.ended(),
            runs.iter().map(|run| run.dataset_id).collect(),
        ))
    };
    if results.withheld.from == from(results) && !results.evidence_checks.under_way() {
        return;
    }
    let analyses: Vec<_> = runs
        .iter()
        .flat_map(|run| {
            run.analyses
                .iter()
                .map(|analysis| super::AnalysisPresentationKey::new(run.dataset_id, analysis))
        })
        .filter(|key| evidence_reading_over(results, simulation, *key) != EvidenceReading::Sound)
        .collect();
    if results.withheld.analyses != analyses {
        results.models.invalidate();
    }
    let from = from(results);
    results.withheld = Withheld { analyses, from };
}

/// The runs the stack draws, each analysis named by `withheld` without its
/// waveforms, as one that failed keeps none: its strip, its curve among its
/// family's and its curves over another run are left out.
fn sound_runs<'a>(
    simulation: &'a SimulationState,
    withheld: &[super::AnalysisPresentationKey],
) -> Vec<std::borrow::Cow<'a, crate::state::SimulationRun>> {
    simulation
        .display_runs()
        .into_iter()
        .map(|run| {
            let named = |analysis: &crate::state::AnalysisResult| {
                withheld.contains(&super::AnalysisPresentationKey::new(
                    run.dataset_id,
                    analysis,
                ))
            };
            if !run.analyses.iter().any(named) {
                return std::borrow::Cow::Borrowed(run);
            }
            let mut sound = run.clone();
            for analysis in sound.analyses.iter_mut().filter(|analysis| named(analysis)) {
                analysis.waveforms.clear();
            }
            std::borrow::Cow::Owned(sound)
        })
        .collect()
}

/// The `digital()` expressions of every strip, with their visibility and what
/// each last evaluated to.
fn logic_lanes_fingerprint(results: &ResultsState) -> u64 {
    results
        .session
        .analysis_exprs
        .iter()
        .flat_map(|(analysis, exprs)| {
            exprs
                .iter()
                .enumerate()
                .filter(|(_, expr)| super::expressions::draws_as_logic(&expr.text))
                .map(move |(slot, expr)| {
                    let evaluated = results
                        .analysis_expr_cache
                        .get(&(*analysis, expr.text.clone()))
                        .map(|cached| cached.version);
                    rspice_results_ui::waves::stable_hash(&(
                        analysis,
                        slot,
                        &expr.text,
                        expr.visible,
                        evaluated,
                    ))
                })
        })
        .fold(0, |fingerprint, entry| fingerprint ^ entry)
}

/// Each strip's `digital()` expressions as logic lanes of its event history,
/// so they are rows of its lane stack like any `D()` net: read at the cursor,
/// stepped along, grouped into a bus and ordered. Each is taken from
/// `evaluated`, where its strip had it evaluated: one still being evaluated
/// draws the lane it drew last, and one that failed draws none, its strip
/// reporting why.
fn add_logic_lanes(
    models: &mut [StripModel],
    exprs: &std::collections::HashMap<
        super::AnalysisPresentationKey,
        Vec<rspice_results::result_presentation::ExprTrace>,
    >,
    evaluated: &std::collections::HashMap<(super::AnalysisPresentationKey, String), ExprSeries>,
    t: &Tokens,
) {
    use rspice_results_ui::waves::logic::{EventLanes, LogicLane};
    use rspice_results_ui::waves::{LaneTrace, LaneTraceKind};

    for model in models.iter_mut() {
        let Some(list) = exprs.get(&model.analysis_key) else {
            continue;
        };
        let mut lanes: Option<EventLanes> = None;
        for (slot, expr) in list.iter().enumerate() {
            if !super::expressions::draws_as_logic(&expr.text) {
                continue;
            }
            let Some(output) = evaluated
                .get(&(model.analysis_key, expr.text.clone()))
                .and_then(|cached| cached.series.as_ref().ok()?.first())
            else {
                continue;
            };
            let x = output.waveform.data.x.clone();
            // The gutter has room for a short name; the expression's own
            // text stays the row's identity.
            let label = rspice_results_ui::waves::logic::convert::digital_label(&expr.text);
            // An evaluated expression's samples, held in memory.
            let lane = LogicLane::from_levels(
                label.clone(),
                x.in_memory().unwrap_or_default(),
                output.waveform.data.y.in_memory().unwrap_or_default(),
            );
            lanes
                .get_or_insert_with(|| model.event_lanes.as_deref().cloned().unwrap_or_default())
                .add_logic(lane);
            model.lane_traces.push(LaneTrace {
                waveform_index: None,
                source_waveform_name: expr.text.clone(),
                net: label,
                kind: LaneTraceKind::Logic,
                unit: None,
                color: super::expressions::expr_color(
                    t,
                    super::expressions::expr_palette_slot(model, slot),
                ),
                x,
                visible: expr.visible,
            });
        }
        if let Some(lanes) = lanes {
            model.event_lanes = Some(Arc::new(lanes));
        }
    }
}
