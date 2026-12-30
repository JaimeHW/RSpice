//! Retained table source/cache selection and shared cursor action ownership.

use super::{
    ResultIdentity, ResultsState, SheetContext, exact_result_artifact_text,
    frame_work::{self, DatasetWalk},
    waves::cached_models,
};
use crate::state::{AnalysisType, RunHistoryRevision, bus_notations};
#[cfg(test)]
use crate::workbench::documents::result_document::test_host::ResultsTestHost;
use crate::workbench::documents::result_document::{ResultsParts, ResultsReads};
use egui::Ui;
use rspice_results_ui::{presentation::well_hint, table as viewer};
use rspice_ui_kit::tokens::Tokens;
use rspice_ui_kit::widgets::{SegmentedWidth, segmented};
use std::cell::OnceCell;

#[derive(Debug)]
pub(super) struct ArtifactTextPlan {
    source: (RunHistoryRevision, u64),
    key: super::ResultArtifactPresentationKey,
    text: Result<String, String>,
    lines: Vec<(usize, usize)>,
}

fn artifact_text(
    state: &mut ResultsParts<'_>,
    key: &super::ResultArtifactPresentationKey,
) -> Option<std::sync::Arc<ArtifactTextPlan>> {
    let source = (
        state.model.simulation.retained.runs.revision(),
        state.model.simulation.view.data_version,
    );
    if let Some(plan) = state.results.plans.artifact.as_ref()
        && plan.source == source
        && &plan.key == key
    {
        return Some(std::sync::Arc::clone(plan));
    }
    let text = exact_result_artifact_text(key, &state.model.simulation.retained.runs);
    let lines = text
        .as_ref()
        .map_or_else(|_| Vec::new(), |text| record_spans(text));
    let built = std::sync::Arc::new(ArtifactTextPlan {
        source,
        key: key.clone(),
        text,
        lines,
    });
    state.results.plans.artifact = Some(std::sync::Arc::clone(&built));
    Some(built)
}

/// Where each record of `text` starts and ends.
fn record_spans(text: &str) -> Vec<(usize, usize)> {
    text.lines()
        .map(|line| {
            // `lines` yields slices of `text`, so their offsets are
            // exactly where each record starts and ends.
            let start = line.as_ptr() as usize - text.as_ptr() as usize;
            (start, start + line.len())
        })
        .collect()
}

/// Read the samples the table lists, which it takes from the plot's models,
/// for a page of a table no frame has drawn.
pub(super) fn prepare_print(state: &mut super::ResultsParts<'_>) {
    let complex_display = state
        .results_reads()
        .presentation_policy()
        .complex_number_display();
    let paper = super::waves::paper();
    super::waves::cached_models(
        &state.model.simulation,
        state.results,
        complex_display,
        &paper,
    );
}

/// The table the sheet shows, in its words, for a printed page: the
/// evidence the reader selected, the points of the sweep, the operating
/// point, or the samples the controls select, chosen among as [`show`]
/// chooses. Nothing where the sheet shows no table.
pub(super) fn printed(state: ResultsReads<'_>) -> viewer::SheetPrint {
    let simulation = &state.model.simulation;
    if let Some(key) = state.results.session.selected_result_artifact.as_ref() {
        let source = (
            simulation.retained.runs.revision(),
            simulation.view.data_version,
        );
        let text = match state.results.plans.artifact.as_ref() {
            Some(plan) if plan.source == source && &plan.key == key => plan.text.clone(),
            _ => exact_result_artifact_text(key, &simulation.retained.runs),
        };
        return text.map_or_else(
            |_| viewer::SheetPrint::default(),
            |text| {
                viewer::SheetPrint::table(
                    None,
                    key.canonical_name().to_owned(),
                    viewer::printed_artifact(&text, &record_spans(&text)),
                )
            },
        );
    }
    if let Some(points) = super::sweep::printed_points(state) {
        return points;
    }
    if let Some((title, table)) = super::optimization::printed_table(state) {
        let analysis = simulation.active_analysis().map(|analysis| analysis.id);
        return viewer::SheetPrint::table(analysis, title, table);
    }
    if let Some(analysis) = simulation.active_analysis()
        && analysis.analysis_type == AnalysisType::DcOp
        && let Some(table) = viewer::printed_operating_point(&analysis.data)
    {
        return viewer::SheetPrint::table(Some(analysis.id), "Operating point".to_owned(), table);
    }
    let (Some(models), Some(analysis)) = (
        state.results.models.last_built(),
        super::shown_analysis(simulation),
    ) else {
        return viewer::SheetPrint::default();
    };
    let Some((key, samples)) = selected_samples(models, simulation) else {
        return viewer::SheetPrint::default();
    };
    let presentation = state.presentation_policy();
    let session = &state.results.session;
    // Chosen columns belong to the analysis they were chosen in, as on the
    // sheet; another analysis prints its own signals.
    let fresh = viewer::TableView::default();
    let view = if session.table.analysis == Some(key) {
        &session.table
    } else {
        &fresh
    };
    let on_strip = session.cursor_strip == Some(samples.model().analysis_index());
    let notations = OnceCell::new();
    viewer::printed_samples(
        viewer::SampleTable {
            samples,
            result: ResultIdentity::new(key, state.results.samples_generation),
            cursor_a: on_strip.then_some(session.cursors.a).flatten(),
            cursor_b: on_strip.then_some(session.cursors.b).flatten(),
            significant_digits: usize::from(presentation.displayed_significant_digits().get()),
            quantity_policy: state.model.preferences.quantity_presentation_policy(),
        },
        view,
        |name| {
            notations
                .get_or_init(|| bus_notations(&state.model.workspace, &state.model.schematic))
                .display(name)
        },
        || frame_work::note(DatasetWalk::TableCursorScan),
    )
    .map_or_else(viewer::SheetPrint::default, |(title, table)| {
        viewer::SheetPrint::table(Some(analysis.id), title, table)
    })
}

/// Whether the sheet shows a table to print, without reading its words:
/// what [`printed`] would find.
pub(super) fn is_printable(
    results: &ResultsState,
    simulation: &crate::state::SimulationState,
) -> bool {
    if let Some(key) = results.session.selected_result_artifact.as_ref() {
        return results
            .plans
            .artifact
            .as_ref()
            .is_some_and(|plan| &plan.key == key && plan.text.is_ok());
    }
    if lists_an_operating_point(simulation)
        || super::optimization::lists_candidates(results, simulation)
        || (results.session.table.points && super::sweep::shown_is_sweep(simulation))
    {
        return true;
    }
    results
        .models
        .last_built()
        .and_then(|models| selected_samples(models, simulation))
        .is_some_and(|(_, samples)| viewer::shows_samples(samples))
}

fn show_operating_point_table(ui: &mut Ui, state: &mut ResultsParts<'_>) -> bool {
    let Some(analysis) = state.model.simulation.active_analysis() else {
        return false;
    };
    if analysis.analysis_type != AnalysisType::DcOp {
        return false;
    }
    if !viewer::has_operating_point_rows(&analysis.data) {
        return false;
    }
    let quantity_policy = state.model.preferences.quantity_presentation_policy();
    let Some(result) = super::shown_result(state.results_reads()) else {
        return false;
    };
    viewer::show_operating_point_table(ui, &analysis.data, result, &quantity_policy);
    true
}

fn show_selected_result_artifact_table(ui: &mut Ui, state: &mut ResultsParts<'_>) -> bool {
    let Some(key) = state.results.session.selected_result_artifact.clone() else {
        return false;
    };
    let Some(plan) = artifact_text(state, &key) else {
        return false;
    };
    let result = ResultIdentity::new(key.analysis(), state.results.samples_generation);
    viewer::show_artifact(ui, key.canonical_name(), &plan.text, &plan.lines, result);
    true
}

fn place_table_cursor(results: &mut ResultsState, analysis_index: usize, x: f64) {
    if !results.session.cursor_tool.is_armed() {
        results.session.toggle_cursor_tool();
    }
    if results.session.cursor_strip != Some(analysis_index) {
        results.session.clear_cursors();
    }
    let placing_a = results.session.cursor_a_is_next();
    results.session.cursor_strip = Some(analysis_index);
    results.session.cursors.place(x);
    if placing_a {
        // A table row has no unique trace anchor; retaining the plot's
        // previous anchor would make marker placement claim the wrong
        // waveform identity.
        results.session.cursor_a_anchor = None;
    }
}

/// The analysis the data browser shows and its samples, which are the ones the
/// table lists.
fn selected_samples<'m>(
    models: &'m [rspice_results_ui::waves::StripModel],
    simulation: &crate::state::SimulationState,
) -> Option<(super::AnalysisPresentationKey, viewer::PointSamples<'m>)> {
    let analysis = super::shown_analysis(simulation)?;
    let key = super::AnalysisPresentationKey::new(simulation.active_run()?.dataset_id, analysis);
    Some((key, viewer::PointSamples::of(models, key)?))
}

pub fn show(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    if show_selected_result_artifact_table(ui, state) {
        return;
    }
    if super::sweep::show_points(ui, &mut SheetContext::of(state)) {
        return;
    }
    if super::optimization::show_table(ui, state) {
        return;
    }
    if show_operating_point_table(ui, state) {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let presentation = state.results_reads().presentation_policy();
    let quantity_policy = state.model.preferences.quantity_presentation_policy();
    let significant_digits = usize::from(presentation.displayed_significant_digits().get());
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        &t,
    );
    if models.is_empty() {
        well_hint(ui, "No results yet — run a simulation");
        return;
    }

    let Some((key, samples)) = selected_samples(&models, &state.model.simulation) else {
        well_hint(ui, "The selected analysis has no signals to tabulate");
        return;
    };
    // Chosen columns belong to the analysis they were chosen in; another
    // analysis starts from its own signals.
    let strip = samples.model().analysis_index();
    let view = &mut state.results.session.table;
    if view.analysis != Some(key) {
        view.columns.clear();
        view.analysis = Some(key);
    }
    let view = &state.results.session.table;

    // Around-cursor mode follows cursor A only when it belongs to this
    // strip; a cursor on another one is not a window into this one.
    let cursor = (state.results.session.cursor_strip == Some(strip))
        .then_some(state.results.session.cursors.a)
        .flatten();
    let cursor_b = (state.results.session.cursor_strip == Some(strip))
        .then_some(state.results.session.cursors.b)
        .flatten();
    let notations = OnceCell::new();
    let Some(response) = viewer::show_samples(
        ui,
        viewer::SampleTable {
            samples,
            result: ResultIdentity::new(key, state.results.samples_generation),
            cursor_a: cursor,
            cursor_b,
            significant_digits,
            quantity_policy,
        },
        view,
        |name| {
            notations
                .get_or_init(|| bus_notations(&state.model.workspace, &state.model.schematic))
                .display(name)
        },
        || frame_work::note(DatasetWalk::TableCursorScan),
    ) else {
        return;
    };
    if let Some(sample) = response.clicked_sample {
        place_table_cursor(state.results, strip, sample);
    }
    state.results.session.table_status = Some(response.status);
}

/// Whether the table is of an operating point's values, which stand along no
/// axis.
pub(super) fn lists_an_operating_point(simulation: &crate::state::SimulationState) -> bool {
    simulation.active_analysis().is_some_and(|analysis| {
        analysis.analysis_type == AnalysisType::DcOp
            && viewer::has_operating_point_rows(&analysis.data)
    })
}

/// The choice between what the shown analysis holds itself and the points of
/// the sweep it is one of; `false` where it is of no sweep, or its samples
/// are the points already.
pub(super) fn choice(ui: &mut Ui, state: &mut ResultsParts<'_>) -> bool {
    if state.results.session.selected_result_artifact.is_some() {
        return false;
    }
    if !super::sweep::offers_points(&mut SheetContext::of(state)) {
        return super::optimization::table_choice(ui, state);
    }
    let own = if lists_an_operating_point(&state.model.simulation) {
        "Operating point"
    } else {
        "Samples"
    };
    let points = &mut state.results.session.table.points;
    let mut chosen = usize::from(*points);
    if segmented(
        ui,
        "rspice.results.table-lists",
        &[own, "Points"],
        &mut chosen,
        SegmentedWidth::Natural,
    ) {
        *points = chosen == 1;
    }
    true
}

pub fn inline_actions(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    let t = Tokens::get(ui.ctx());
    if super::sweep::points_bar(ui, &mut SheetContext::of(state)) {
        return;
    }
    if super::optimization::active_metadata_is_valid(state.results_reads()) {
        return;
    }
    if lists_an_operating_point(&state.model.simulation) {
        viewer::operating_point_status(ui);
        return;
    }
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        &t,
    );
    let notations = OnceCell::new();
    viewer::inline_actions(
        ui,
        viewer::TableControls {
            samples: selected_samples(&models, &state.model.simulation).map(|(_, samples)| samples),
            cursor_strip: state.results.session.cursor_strip,
            cursor_a: state.results.session.cursors.a,
            status: state.results.session.table_status.as_deref(),
            quantities: state.model.preferences.quantity_presentation_policy(),
        },
        &mut state.results.session.table,
        |name| {
            notations
                .get_or_init(|| bus_notations(&state.model.workspace, &state.model.schematic))
                .display(name)
        },
    );
}

#[cfg(test)]
mod tests {
    use super::super::AnalysisPresentationKey;
    use super::*;
    use crate::state::{AnalysisResult, AnalysisResultPayload};
    use rspice_ui_kit::raster::HeadlessContext as _;
    #[test]
    fn retained_view_source_artifact_tracks_restoration_errors_and_repair() {
        use super::super::ResultArtifactPresentationKey;

        use crate::state::{SimulationRunLifecycle, SimulationRunProvenance};

        let mut state = ResultsTestHost::default();
        let run = state.model.simulation.start_run();
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_result_payload(
                AnalysisResultPayload::ScalarMeasurements {
                    values: std::collections::BTreeMap::from([(
                        "settling_time".to_owned(),
                        1.0 / 3.0,
                    )]),
                },
            ),
        );
        let key = ResultArtifactPresentationKey::new(
            AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0]),
            "payload/scalar-measurements",
        );
        run.restore_provenance(SimulationRunProvenance::LegacyUnattributed)
            .unwrap();
        run.mark_running().unwrap();
        run.finish_lifecycle(SimulationRunLifecycle::Completed)
            .unwrap();
        state.model.simulation.complete_run();
        let original = artifact_text(&mut state.results_parts(), &key).unwrap();
        assert!(
            original
                .text
                .as_ref()
                .unwrap()
                .contains("0.3333333333333333")
        );
        let version = state.model.simulation.view.data_version;
        let mut replacement = state.model.simulation.clone();
        replacement.retained.runs[0].analyses[0].result_payload =
            Some(AnalysisResultPayload::ScalarMeasurements {
                values: std::collections::BTreeMap::from([
                    ("settling_time".to_owned(), 0.125),
                    ("peak".to_owned(), 42.0),
                ]),
            });
        state.model.simulation = crate::io::simulation_state_from_results(
            crate::io::capture_simulation_results(&replacement),
        )
        .unwrap();
        // The version alone does not tell the restored results from the first.
        state.model.simulation.view.data_version = version;
        let restored = artifact_text(&mut state.results_parts(), &key).unwrap();
        assert_eq!(
            restored.text,
            exact_result_artifact_text(&key, &state.model.simulation.retained.runs)
        );
        assert_ne!(restored.text, original.text);
        let text = restored.text.as_ref().unwrap();
        assert!(text.contains("0.125") && text.contains("42.0"));
        assert_eq!(
            restored
                .lines
                .iter()
                .map(|(start, end)| &text[*start..*end])
                .collect::<Vec<_>>(),
            text.lines().collect::<Vec<_>>()
        );
        let payload = state.model.simulation.retained.runs[0].analyses[0]
            .result_payload
            .take();
        let missing = artifact_text(&mut state.results_parts(), &key).unwrap();
        assert!(missing.text.is_err());
        assert!(missing.lines.is_empty());
        state.model.simulation.retained.runs[0].analyses[0].result_payload = payload;
        let repaired = artifact_text(&mut state.results_parts(), &key).unwrap();
        assert_eq!(repaired.text, restored.text);
        assert!(std::sync::Arc::ptr_eq(
            &repaired,
            &artifact_text(&mut state.results_parts(), &key).unwrap()
        ));
        assert_eq!(state.model.simulation.view.data_version, version);
    }

    #[test]
    fn row_activation_places_a_and_b_at_exact_samples() {
        let mut state = ResultsTestHost::default();
        place_table_cursor(&mut state.results.results, 3, 1.25e-6);
        assert_eq!(state.results.results.session.cursor_strip, Some(3));
        assert_eq!(state.results.results.session.cursors.a, Some(1.25e-6));
        assert_eq!(state.results.results.session.cursors.b, None);

        place_table_cursor(&mut state.results.results, 3, 8.5e-6);
        assert_eq!(state.results.results.session.cursors.a, Some(1.25e-6));
        assert_eq!(state.results.results.session.cursors.b, Some(8.5e-6));

        // A third activation deletes nothing: both cursors stay.
        place_table_cursor(&mut state.results.results, 3, 4.0e-6);
        assert_eq!(state.results.results.session.cursors.a, Some(1.25e-6));
        assert_eq!(state.results.results.session.cursors.b, Some(8.5e-6));
    }

    /// The data browser picks the analysis the table shows; columns chosen
    /// in one analysis are not carried into the next.
    #[test]
    fn the_table_shows_the_analysis_the_data_browser_picked() {
        use crate::state::{RetainedTrace, SimulationRun};
        let tran = |id, name: &str, signal: &str| {
            AnalysisResult::new(id, AnalysisType::Transient, name).with_waveforms(vec![
                RetainedTrace::new(signal, vec![0.0, 1.0], vec![1.0, 2.0], "#ffbd2e"),
            ])
        };
        let mut run = SimulationRun::new(1);
        run.add_analysis(tran(1, "TRAN A", "V(a)"));
        run.add_analysis(tran(2, "TRAN B", "V(b)"));
        let keys =
            [0, 1].map(|index| AnalysisPresentationKey::new(run.dataset_id, &run.analyses[index]));
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        let draw = |state: &mut ResultsTestHost| {
            state.quick_frame();
            let _ = ctx.run_headless(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| show(ui, &mut state.results_parts()));
            });
        };

        assert!(state.model.simulation.select_analysis(1));
        draw(&mut state);
        assert_eq!(state.results.results.session.table.analysis, Some(keys[1]));

        state.results.results.session.table.columns = vec![super::super::TracePresentationKey {
            source_name: "V(b)".to_owned(),
            kind: 0,
            family_group: 0,
        }];
        assert!(state.model.simulation.select_analysis(0));
        draw(&mut state);
        assert_eq!(state.results.results.session.table.analysis, Some(keys[0]));
        assert!(state.results.results.session.table.columns.is_empty());
    }

    #[test]
    fn row_activation_rearms_and_rebinds_the_cursor_without_stale_b() {
        let mut state = ResultsTestHost::default();
        state.results.results.session.toggle_cursor_tool();
        assert!(!state.results.results.session.cursor_tool.is_armed());

        place_table_cursor(&mut state.results.results, 1, 1.0);
        place_table_cursor(&mut state.results.results, 1, 2.0);
        place_table_cursor(&mut state.results.results, 2, 9.0);

        assert!(state.results.results.session.cursor_tool.is_armed());
        assert_eq!(state.results.results.session.cursor_strip, Some(2));
        assert_eq!(state.results.results.session.cursors.a, Some(9.0));
        assert_eq!(state.results.results.session.cursors.b, None);
    }

    /// The run the engine solves of `deck`, plotting `signal` alone, with
    /// nothing drawn yet.
    fn solved(deck: &str, signal: &str) -> ResultsTestHost {
        let mut run =
            rspice_app_runs::simulation::controller::test_execution::run_manual_batch(deck);
        for analysis in &mut run.analyses {
            for waveform in &mut analysis.waveforms {
                waveform.visible = waveform.name.eq_ignore_ascii_case(signal);
            }
        }
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        state
    }

    /// The table with the run's analysis `index` picked in the data browser:
    /// its heads and rows, as a page prints them, under what its status says.
    fn listed(
        state: &mut ResultsTestHost,
        index: usize,
    ) -> (String, Vec<String>, Vec<Vec<String>>) {
        assert!(state.model.simulation.select_analysis(index));
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        state.quick_frame();
        state.results.results.session.viewer = super::super::ResultViewer::Table;
        let _ = ctx.run_headless(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| show(ui, &mut state.results_parts()));
        });
        assert!(is_printable(
            &state.results.results,
            &state.model.simulation
        ));
        let mut print = printed(state.results_reads());
        assert_eq!(print.tables.len(), 1, "analysis {index}");
        let (heads, rows) = print.tables.remove(0).1;
        let status = state.results.results.session.table_status.clone();
        (status.expect("the table's status"), heads, rows)
    }

    /// The analyses of kind `kind` the run shown holds.
    fn of_kind(state: &ResultsTestHost, kind: AnalysisType) -> Vec<usize> {
        let run = state.model.simulation.active_run().expect("the run");
        (0..run.analyses.len())
            .filter(|&index| run.analyses[index].analysis_type == kind)
            .collect()
    }

    fn value(cell: &str) -> f64 {
        rspice_vocabulary::quantity::parse_engineering_value(cell)
            .unwrap_or_else(|error| panic!("{cell:?} is a value: {error:?}"))
    }

    /// Each point of a stepped transient takes its own time steps. An RC of
    /// 1 µF charged to 1 V through 1k, 2k and 4k stands at 1 - e^(-t / RC) at
    /// whatever time a row states, so a row that paired one point's voltage
    /// with another's time would be far off it.
    #[test]
    fn each_point_of_a_stepped_transient_is_listed_at_its_own_times() {
        let mut state = solved(
            "* stepped rc\n.param r=1k\nV1 in 0 PWL(0 0 1u 1)\nR1 in out {r}\nC1 out 0 1u\n\
             .options reltol=1e-5\n.tran 10u 5m\n.step param r list 1k 2k 4k\n.end\n",
            "out",
        );
        let points = of_kind(&state, AnalysisType::Transient);
        assert_eq!(points.len(), 3);
        for (point, r) in points.into_iter().zip([1e3, 2e3, 4e3]) {
            let samples = {
                let run = state.model.simulation.active_run().expect("the run");
                run.analyses[point].waveforms[0].x.len()
            };
            state.results.results.session.cursors.a = Some(2.0e-3);
            state.results.results.session.cursor_strip = Some(0);
            let (status, heads, rows) = listed(&mut state, point);
            assert!(
                status.ends_with("points at other times left out"),
                "{status}"
            );
            assert_eq!(heads.len(), 3, "the point's own voltage alone: {heads:?}");
            assert!(heads[2].contains(&format!("r={}k", r / 1e3)), "{heads:?}");
            assert_eq!(rows.len(), samples, "every sample of the point");
            let times: Vec<f64> = rows.iter().map(|row| value(&row[1])).collect();
            for (row, &t) in rows.iter().zip(&times).filter(|(_, t)| **t > 1.0e-6) {
                // Four digits of the time move the voltage by 2e-4 at most,
                // and its own four digits by 5e-4.
                let charged = 1.0 - (-(t - 0.5e-6) / (r * 1.0e-6)).exp();
                assert!((value(&row[2]) - charged).abs() < 1e-3, "r={r}: {row:?}");
            }
            // The A mark stands on the point's own sample nearest 2 ms.
            let nearest = times
                .iter()
                .map(|t| (t - 2.0e-3).abs())
                .fold(f64::INFINITY, f64::min);
            let marked = rows
                .iter()
                .position(|row| row[0].starts_with('A'))
                .expect("a row under the A mark");
            assert!((times[marked] - 2.0e-3).abs() <= nearest + 1.0e-6);
        }
    }

    /// The points of a stepped frequency sweep are solved at the same
    /// frequencies, so they stand beside the one picked, which leads.
    #[test]
    fn the_points_of_a_stepped_frequency_sweep_stand_beside_the_one_picked() {
        let mut state = solved(
            "* stepped rc\n.param r=1k\nV1 in 0 DC 0 AC 1\nR1 in out {r}\nC1 out 0 1u\n\
             .ac dec 5 1 10k\n.step param r list 1k 2k 4k\n.end\n",
            "|V(out)|",
        );
        let points = of_kind(&state, AnalysisType::Ac);
        assert_eq!(points.len(), 3);
        for (point, first) in points.into_iter().zip(["r=1k", "r=2k", "r=4k"]) {
            let (status, heads, rows) = listed(&mut state, point);
            assert!(!status.contains("left out"), "{status}");
            assert!(
                heads[2].contains(first),
                "the picked point leads: {heads:?}"
            );
            for r in [1e3_f64, 2e3, 4e3] {
                let label = format!("r={}k", r / 1e3);
                let column = heads
                    .iter()
                    .position(|head| head.contains(&label))
                    .unwrap_or_else(|| panic!("a column for {label}: {heads:?}"));
                for row in &rows {
                    let wrc = std::f64::consts::TAU * value(&row[1]) * r * 1.0e-6;
                    let decibels = -10.0 * (1.0 + wrc * wrc).log10();
                    // Four digits of a level down to -48 dB, and of the
                    // frequency, whose level falls 20 dB a decade.
                    let read: f64 = row[column]
                        .trim_end_matches("dB")
                        .trim()
                        .replace('\u{2212}', "-")
                        .parse()
                        .unwrap_or_else(|_| panic!("a level: {row:?}"));
                    assert!((read - decibels).abs() < 1.0e-2, "{label}: {row:?}");
                }
            }
        }
    }

    /// Press `name` in the choice over the table; whether it is offered.
    fn choose(state: &mut ResultsTestHost, name: &str) -> bool {
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut frame = |events| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let output = ctx.run_headless(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.horizontal(|ui| choice(ui, &mut state.results_parts()));
                });
            });
            let update = output.platform_output.accesskit_update.expect("a tree");
            update
                .nodes
                .iter()
                .find(|(_, node)| node.label() == Some(name))
                .and_then(|(_, node)| node.bounds())
        };
        frame(Vec::new());
        let Some(bounds) = frame(Vec::new()) else {
            return false;
        };
        let at = egui::pos2(
            ((bounds.x0 + bounds.x1) / 2.0) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        );
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(vec![egui::Event::PointerMoved(at)]);
        frame(vec![button(true)]);
        frame(vec![button(false)]);
        true
    }

    /// A stepped transient is listed by its samples until the reader picks
    /// the points, and then by a row for each: the value it was stepped to
    /// and the gain measured there, 1k / (r + 1k). A DC sweep's samples are
    /// its points, so there is nothing to pick between.
    #[test]
    fn the_table_lists_a_sweep_by_its_samples_or_by_its_points() {
        let mut state = solved(
            "* stepped divider\n.param r=1k\nV1 in 0 DC 1\nR1 in out {r}\nR2 out 0 1k\n\
             .tran 1u 10u\n.step param r list 1k 2k 4k\n\
             .meas tran gain find V(out) at=5u\n.end\n",
            "out",
        );
        let point = of_kind(&state, AnalysisType::Transient)[1];
        let samples = listed(&mut state, point);
        assert!(samples.2.len() > 3, "{samples:?}");

        assert!(choose(&mut state, "Points"));
        let (heads, rows) = printed(state.results_reads()).tables.remove(0).1;
        assert_eq!(heads, ["r", "gain"]);
        assert_eq!(rows.len(), 3);
        for (row, r) in rows.iter().zip([1e3_f64, 2e3, 4e3]) {
            assert_eq!(value(&row[0]), r);
            assert!((value(&row[1]) - 1e3 / (r + 1e3)).abs() < 1e-4, "{row:?}");
        }

        assert!(choose(&mut state, "Samples"));
        assert_eq!(listed(&mut state, point), samples);

        let mut sweep = solved(
            "* divider\nV1 in 0 DC 1\nR1 in out 1k\nR2 out 0 1k\n.dc V1 0 5 1\n.end\n",
            "V(out)",
        );
        let point = of_kind(&sweep, AnalysisType::DcSweep)[0];
        listed(&mut sweep, point);
        assert!(!choose(&mut sweep, "Points"));
    }
}
