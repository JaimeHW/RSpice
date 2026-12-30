//! Active pole-zero source qualification and shared plot-view action ownership.

use crate::results::visualization_document::SheetSettingValue;
use crate::state::{AnalysisResultPayload, AnalysisType};
#[cfg(test)]
use crate::workbench::documents::result_document::test_host::ResultsTestHost;
use crate::workbench::documents::result_document::{ResultsParts, ResultsReads};
use egui::Ui;
use rspice_results::pole_zero::data::{ComplexRoot, PoleZeroData};
use rspice_results_ui::pole_zero as view;

pub(super) fn active_data(state: ResultsReads<'_>) -> Option<PoleZeroData> {
    let analysis = state.model.simulation.active_analysis()?;
    if !analysis.success || analysis.analysis_type != AnalysisType::PoleZero {
        return None;
    }
    let payload = analysis.result_payload.as_ref()?;
    let AnalysisResultPayload::PoleZero {
        poles,
        zeros,
        pole_evidence,
        zero_evidence,
        gain,
    } = payload
    else {
        return None;
    };
    if payload.validate_for(analysis.analysis_type).is_err() {
        return None;
    }

    let mut data = PoleZeroData::new(&analysis.label);
    data.gain = *gain;
    data.pole_evidence = pole_evidence.clone();
    data.zero_evidence = zero_evidence.clone();
    data.roots.extend(
        poles
            .iter()
            .map(|root| ComplexRoot::pole(root.real, root.imaginary)),
    );
    data.roots.extend(
        zeros
            .iter()
            .map(|root| ComplexRoot::zero(root.real, root.imaginary)),
    );
    Some(data)
}

pub fn show(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    let data = active_data(state.results_reads());
    let quantity_policy = state.model.preferences.quantity_presentation_policy();
    let presentation = state.results_reads().presentation_policy();
    let digits = usize::from(presentation.displayed_significant_digits().get());
    let viewer = super::ResultViewer::PoleZero;
    let logarithmic = super::sheet_settings::logarithmic_plane(state.results_reads());
    let result = super::shown_result(state.results_reads());
    let results = &mut state.results;
    let mut plot_view = results.session.plot_view(viewer, 0);
    let mut pin = results.session.rf_pin.get(&viewer).copied();
    if let Some(response) = view::show(
        ui,
        result.zip(data.as_ref()),
        &mut plot_view,
        &mut pin,
        &mut results.session.cache,
        &quantity_policy,
        digits,
        logarithmic,
    ) {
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
}

/// The sheet's tables in its words, for a printed page.
pub(super) fn printed(
    state: ResultsReads<'_>,
) -> Vec<(String, rspice_results_ui::printed::PrintedTable)> {
    active_data(state).map_or_else(Vec::new, |data| {
        view::printed(
            &data,
            &state.model.preferences.quantity_presentation_policy(),
            state.shown_digits(),
        )
    })
}

/// The spans of σ and of jω in rad/s the plane last drew, on either plane:
/// on the logarithmic one, the signed |s| its edges stand at.
pub(super) fn drawn_span(state: ResultsReads<'_>) -> Option<((f64, f64), (f64, f64))> {
    let (sigma, omega) = state
        .results
        .session
        .drawn_axes
        .get(&super::ResultViewer::PoleZero)
        .copied()?;
    let data = active_data(state)?;
    let logarithmic = super::sheet_settings::logarithmic_plane(state);
    let values = |range| view::plane_values(&data, logarithmic, range);
    Some((values(sigma), values(omega)))
}

/// An interval of the plane's map along either axis as the range field
/// reads it, in rad/s on either plane.
pub(super) fn axis_values(state: ResultsReads<'_>, range: (f64, f64)) -> (f64, f64) {
    let logarithmic = super::sheet_settings::logarithmic_plane(state);
    active_data(state).map_or(range, |data| view::plane_values(&data, logarithmic, range))
}

/// The interval of the plane's map an interval typed in rad/s along either
/// axis stands at: [`axis_values`] read back.
pub(super) fn axis_coordinates(state: ResultsReads<'_>, range: (f64, f64)) -> (f64, f64) {
    let logarithmic = super::sheet_settings::logarithmic_plane(state);
    active_data(state).map_or(range, |data| {
        view::plane_coordinates(&data, logarithmic, range)
    })
}

/// The sheet's bar: the plane on linear or logarithmic axes. The choice is
/// the view's; the zoom, made on the other plane's axes, is let go.
pub(super) fn domain_bar(ui: &mut Ui, state: &mut ResultsParts<'_>) -> bool {
    let viewer = super::ResultViewer::PoleZero;
    let logarithmic = super::sheet_settings::logarithmic_plane(state.results_reads());
    if let Some(logarithmic) = view::domain_bar(ui, logarithmic) {
        super::sheet_settings::keep(
            state,
            viewer,
            Some(SheetSettingValue::PoleZero { logarithmic }),
        );
        state.results.session.reset_plot_view(viewer, 0);
    }
    true
}

pub fn right_panel(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    let data = active_data(state.results_reads());
    let quantity_policy = state.model.preferences.quantity_presentation_policy();
    let presentation = state.results_reads().presentation_policy();
    let digits = usize::from(presentation.displayed_significant_digits().get());
    view::right_panel(ui, data.as_ref(), &quantity_policy, digits);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{
        AnalysisResult, AnalysisResultPayload, AnalysisType, ComplexResultValue, SimulationRun,
    };

    fn qualified_evidence(root_count: u64) -> crate::state::PoleZeroRootSetEvidence {
        let certificate = crate::state::PoleZeroSpectrumCertificate {
            asymptotically_stable: None,
            problem_order: root_count,
            infinite_count: 0,
            max_backward_error: 1.0e-14,
            qualification_tolerance:
                crate::state::PoleZeroSpectrumCertificate::canonical_qualification_tolerance(
                    root_count,
                )
                .unwrap(),
        };
        if root_count == 0 {
            crate::state::PoleZeroRootSetEvidence::QualifiedEmpty { certificate }
        } else {
            crate::state::PoleZeroRootSetEvidence::Qualified { certificate }
        }
    }

    #[test]
    fn retained_payload_is_the_only_pole_zero_viewer_authority() {
        let mut state = ResultsTestHost::default();
        let mut run = SimulationRun::new(1);
        run.add_analysis(AnalysisResult::new(7, AnalysisType::PoleZero, "PZ 7"));
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        assert!(active_data(state.results_reads()).is_none());

        state.model.simulation.retained.runs[0].analyses[0] =
            AnalysisResult::new(7, AnalysisType::PoleZero, "PZ 7").with_result_payload(
                AnalysisResultPayload::PoleZero {
                    poles: vec![
                        ComplexResultValue {
                            real: -10.0,
                            imaginary: 20.0,
                        },
                        ComplexResultValue {
                            real: -10.0,
                            imaginary: -20.0,
                        },
                    ],
                    zeros: vec![ComplexResultValue {
                        real: -3.0,
                        imaginary: 0.0,
                    }],
                    pole_evidence: qualified_evidence(2),
                    zero_evidence: qualified_evidence(1),
                    gain: Some(4.25),
                },
            );

        let data = active_data(state.results_reads()).expect("retained PZ payload");
        assert_eq!(data.name, "PZ 7");
        assert_eq!(data.gain, Some(4.25));
        assert_eq!(data.roots.len(), 3);
        assert!(data.roots[0].is_pole());
        assert_eq!((data.roots[0].real, data.roots[0].imag), (-10.0, 20.0));
        assert!(data.roots[1].is_pole());
        assert_eq!((data.roots[1].real, data.roots[1].imag), (-10.0, -20.0));
        assert_eq!(
            data.roots[2].root_type,
            rspice_results::pole_zero::data::RootType::Zero
        );
        assert_eq!((data.roots[2].real, data.roots[2].imag), (-3.0, 0.0));
    }

    /// The range fields read, and are typed, the logarithmic plane in rad/s
    /// as its ticks read it, while the plane keeps its view in its map's
    /// own coordinates.
    #[test]
    fn the_logarithmic_plane_is_ranged_in_rad_per_second() {
        use crate::workbench::documents::result_document::{
            ActivePaneFacts, PaneAxis, ResultViewer, active_axis_range, set_active_axis_range,
        };
        let root = |real: f64| ComplexResultValue {
            real,
            imaginary: 0.0,
        };
        let mut state = ResultsTestHost::default();
        state.model.simulation.start_run().add_analysis(
            AnalysisResult::new(1, AnalysisType::PoleZero, "PZ").with_result_payload(
                AnalysisResultPayload::PoleZero {
                    poles: vec![root(-8.0e3)],
                    zeros: vec![root(-4.0e3)],
                    pole_evidence: qualified_evidence(1),
                    zero_evidence: qualified_evidence(1),
                    gain: None,
                },
            ),
        );
        state.model.simulation.view.active_analysis_idx = Some(0);
        state.results.results.session.viewer = ResultViewer::PoleZero;
        super::super::sheet_settings::keep(
            &mut state.results_parts(),
            ResultViewer::PoleZero,
            Some(SheetSettingValue::PoleZero { logarithmic: true }),
        );
        let facts = ActivePaneFacts {
            unit: None,
            x_unit: None,
            analysis: None,
            scale: None,
            over_decades: (false, false),
            limit_mask: "off",
            x_extent: None,
            y_extent: None,
            xy: None,
        };
        let tokens = crate::ui::tokens::Tokens::default();
        // The smallest root, 4k, sets the floor at the decade 1k: 100k is
        // the map's third decade.
        assert!(set_active_axis_range(
            &tokens,
            &mut state.results_parts(),
            PaneAxis::X,
            Some((-1.0e5, 1.0e5)),
        ));
        let held = state
            .results
            .results
            .session
            .plot_view(ResultViewer::PoleZero, 0)
            .x
            .expect("the typed range holds the axis");
        assert!(
            (held.0 + 3.0).abs() < 1.0e-9 && (held.1 - 3.0).abs() < 1.0e-9,
            "{held:?}"
        );
        let (low, high) = active_axis_range(state.results_reads(), &facts, PaneAxis::X)
            .expect("the field reads the held range");
        assert!(
            (low + 1.0e5).abs() < 1.0e-6 && (high - 1.0e5).abs() < 1.0e-6,
            "{low} … {high}"
        );
    }
}
