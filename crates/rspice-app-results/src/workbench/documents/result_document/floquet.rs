//! Periodic stability: the Floquet spectrum of a PSS run, read from its
//! validated payload for the Floquet sheet.

use super::{ResultViewer, ResultsParts, ResultsReads, ViewerAvailability};
use crate::state::{AnalysisResult, AnalysisResultPayload};
use egui::Ui;
use rspice_results_ui::floquet as view;

/// The Floquet spectrum `analysis` holds, as the sheet reads it: a payload
/// that validates and has at least one mode.
fn data_of(analysis: &AnalysisResult) -> Option<view::FloquetData> {
    if !analysis.success {
        return None;
    }
    let payload = analysis.result_payload.as_ref()?;
    let AnalysisResultPayload::PssFloquet {
        period_s,
        multipliers,
        orbit_kind,
        trivial_multiplier_index,
        stability_verdict,
        ..
    } = payload
    else {
        return None;
    };
    if multipliers.is_empty() || payload.validate_for(analysis.analysis_type).is_err() {
        return None;
    }
    let (modes, vanished) = view::lasting_modes(
        multipliers
            .iter()
            .enumerate()
            .map(|(index, mode)| {
                let multiplier = (mode.multiplier.real, mode.multiplier.imaginary);
                view::FloquetMode {
                    multiplier,
                    exponent: view::exponent_of(multiplier, *period_s),
                    trivial: *trivial_multiplier_index == Some(index as u64),
                }
            })
            .collect(),
    );
    Some(view::FloquetData {
        label: analysis.label.clone(),
        kind: "PSS",
        modes,
        vanished,
        // A steady state is classified about the unit circle itself, within
        // the solver's numerical band.
        band: rspice_core::analysis::FLOQUET_UNIT_CIRCLE_BAND,
        verdict: *stability_verdict,
        orbit: *orbit_kind,
        period_s: *period_s,
    })
}

/// Whether `analysis` holds a spectrum the sheet can draw.
pub(super) fn analysis_is_renderable(analysis: &AnalysisResult) -> bool {
    data_of(analysis).is_some()
}

/// The analysis the sheet reads: the PSS shown, or with another kind shown
/// the run's first that holds a spectrum.
pub(super) fn data(state: ResultsReads<'_>) -> Option<view::FloquetData> {
    data_with_analysis(state).map(|(_, data)| data)
}

/// [`data`], with the analysis it was read from.
fn data_with_analysis(state: ResultsReads<'_>) -> Option<(&AnalysisResult, view::FloquetData)> {
    let simulation = &state.model.simulation;
    let run = simulation.active_run()?;
    let index = rspice_results::renderability::bound_analysis(
        simulation.view.active_analysis_idx,
        &run.analyses,
        |kind| kind == crate::state::AnalysisType::Pss,
        analysis_is_renderable,
    )?;
    let analysis = run.analyses.get(index)?;
    data_of(analysis).map(|data| (analysis, data))
}

/// The analysis whose multipliers the sheet draws.
pub(super) fn drawn(state: ResultsReads<'_>) -> Option<&AnalysisResult> {
    data_with_analysis(state).map(|(analysis, _)| analysis)
}

/// The sheet's tables in its words, for a printed page.
pub(super) fn printed(state: ResultsReads<'_>) -> rspice_results_ui::table::SheetPrint {
    use rspice_results_ui::table::SheetPrint;
    data_with_analysis(state).map_or_else(SheetPrint::default, |(analysis, data)| {
        SheetPrint::tables(
            Some(analysis.id),
            view::printed(
                &data,
                &state.model.preferences.quantity_presentation_policy(),
                state.shown_digits(),
            ),
        )
    })
}

pub(super) fn availability(state: ResultsReads<'_>) -> ViewerAvailability {
    if data(state).is_some() {
        return ViewerAvailability::available(
            "Floquet multipliers are available on the unit circle",
        );
    }
    if failed_pss(state) {
        ViewerAvailability::unavailable("The PSS failed, so it has no multipliers")
    } else {
        ViewerAvailability::unavailable("Requires a PSS analysis")
    }
}

/// Whether the shown analysis is a PSS that ran and failed: it has no
/// steady state to take multipliers of.
fn failed_pss(state: ResultsReads<'_>) -> bool {
    state
        .model
        .simulation
        .active_analysis()
        .is_some_and(|analysis| {
            analysis.analysis_type == crate::state::AnalysisType::Pss && !analysis.success
        })
}

fn digits(state: ResultsReads<'_>) -> usize {
    usize::from(
        state
            .presentation_policy()
            .displayed_significant_digits()
            .get(),
    )
}

pub fn show(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    let data = data(state.results_reads());
    let result = super::shown_result(state.results_reads());
    let quantity_policy = state.model.preferences.quantity_presentation_policy();
    let digits = digits(state.results_reads());
    let viewer = ResultViewer::Floquet;
    let results = &mut state.results;
    let mut plot_view = results.session.plot_view(viewer, 0);
    let mut pin = results.session.rf_pin.get(&viewer).copied();
    let Some(response) = view::show(
        ui,
        result.zip(data.as_ref()),
        &mut plot_view,
        &mut pin,
        &mut results.session.cache,
        &quantity_policy,
        digits,
    ) else {
        return;
    };
    super::record_drawn_axes(results, viewer, &response.plot);
    if response.plot.view.any() {
        *results.session.plot_view_mut(viewer, 0) = plot_view;
    }
    if response.pin_changed {
        match pin {
            Some(hit) => {
                results.session.rf_pin.insert(viewer, hit);
            }
            None => {
                results.session.rf_pin.remove(&viewer);
            }
        }
    }
}

pub fn right_panel(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    let reads = state.results_reads();
    // A failed PSS's Failed card says why it has no multipliers; the panel
    // does not say it again.
    let empty = (!failed_pss(reads)).then_some("Multipliers appear once a PSS run finishes.");
    view::right_panel(ui, data(reads).as_ref(), digits(reads), empty);
}

#[cfg(test)]
mod tests {
    use super::super::test_fixtures::pss_floquet_analysis;
    use super::super::test_host::ResultsTestHost;
    use super::*;
    use crate::state::{FloquetStabilityVerdictEvidence, SimulationRun, SimulationRunLifecycle};

    fn host_with(analysis: AnalysisResult) -> ResultsTestHost {
        let mut run = SimulationRun::new(1);
        run.add_analysis(analysis);
        run.lifecycle = SimulationRunLifecycle::Completed;
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        state
    }

    /// A steady state's multipliers reach the sheet with the verdict its
    /// payload holds, and the outside multiplier is the one counted unstable.
    #[test]
    fn a_steady_state_draws_its_multipliers_with_the_verdict_its_payload_holds() {
        let analysis = pss_floquet_analysis();
        let Some(AnalysisResultPayload::PssFloquet {
            stability_verdict,
            multipliers,
            ..
        }) = analysis.result_payload.clone()
        else {
            unreachable!("the fixture is a steady state with its multipliers");
        };
        assert_eq!(stability_verdict, FloquetStabilityVerdictEvidence::Unstable);
        let mut state = host_with(analysis);
        state.quick_frame();

        assert!(availability(state.results_reads()).available);
        let data = data(state.results_reads()).expect("the run's spectrum");
        assert_eq!(data.verdict, stability_verdict);
        assert_eq!(view::verdict_text(&data), "Unstable");
        assert_eq!(data.unstable_count(), 1);
        assert_eq!(data.min_margin_db(), Some(-20.0 * 1.25_f64.log10()));
        assert_eq!(data.modes.len(), multipliers.len());
        // The phase of the outside multiplier is the half-period flip.
        let flip = data.modes[0];
        assert_eq!(flip.magnitude(), 1.25);
        assert_eq!(flip.angle_rad(), std::f64::consts::PI);

        state.results.results.session.viewer = ResultViewer::Floquet;
        state.quick_frame();
    }

    /// A run whose spectrum contradicts its verdict draws nothing: the sheet
    /// shows only what validates.
    #[test]
    fn a_spectrum_that_contradicts_its_verdict_is_not_drawn() {
        let mut analysis = pss_floquet_analysis();
        if let Some(AnalysisResultPayload::PssFloquet {
            stability_verdict, ..
        }) = analysis.result_payload.as_mut()
        {
            *stability_verdict = FloquetStabilityVerdictEvidence::Stable;
        }
        let state = host_with(analysis);
        assert!(data(state.results_reads()).is_none());
        assert!(!availability(state.results_reads()).available);
    }
}
