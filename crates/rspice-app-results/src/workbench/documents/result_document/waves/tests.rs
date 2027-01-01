//! Tests for trace pairing, complex display, and cursor copy.
//!
//! Overlays must pair results by exact source instance rather than by name,
//! complex values must display under their declared component or phase
//! policy, and a copied cursor value must carry its explicit numeric policy.

use super::*;
use rspice_ui_kit::raster::HeadlessContext as _;

mod branches;
mod conversion;
mod cursors;
mod degenerate;
mod expression_alone;
mod expression_cache;
mod expression_scope;
mod expression_units;
mod extent;
mod frame_cost;
mod honest_axes;
mod interaction;
mod lanes;
mod log_x;
mod marker_curves;
mod markers;
mod measurements;
mod pane_axes;
mod pane_legend;
mod run_difference;
mod source_cache;
mod stored_run;
mod strip_chrome;
mod strips;
mod xy;

/// Have the page take the retained runs as sound, as it takes one read from a
/// file: the check of a run held in memory refuses samples the plots have to
/// stand.
fn vouch_for_runs(state: &mut ResultsTestHost) {
    let simulation = &state.model.simulation;
    let source = simulation.retained.runs.revision();
    for run in simulation.retained.runs.iter() {
        for analysis in &run.analyses {
            let key = AnalysisPresentationKey::new(run.dataset_id, analysis);
            state.results.results.retained_evidence_validity.insert(
                simulation,
                &source,
                key,
                Ok(()),
            );
        }
    }
}

#[test]
fn the_cursors_section_reads_nothing_until_a_cursor_stands_on_a_strip() {
    let mut state = ResultsTestHost::default();
    assert!(
        state.results.results.session.cursor_tool.is_armed(),
        "armed by default"
    );
    assert!(!state.results.results.session.cursor_readout_active());
    assert!(!cursors_section_reads(&mut state));

    // An empty run has no strip for the cursor to stand on: the section says
    // how to place one rather than drawing a table of blank rows.
    state.results.results.session.cursors.place(1.0e-3);
    assert!(state.results.results.session.cursor_readout_active());
    assert!(!cursors_section_reads(&mut state));
}

#[test]
fn disarming_the_cursor_tool_clears_the_pair_and_hides_the_strip() {
    let mut state = ResultsTestHost::default();
    state.results.results.session.cursors.place(1.0);
    state.results.results.session.cursors.place(2.0);
    state.results.results.session.cursor_strip = Some(0);

    state.results.results.session.toggle_cursor_tool();

    assert!(!state.results.results.session.cursor_tool.is_armed());
    assert!(!state.results.results.session.cursors.any());
    assert_eq!(state.results.results.session.cursor_strip, None);
    assert!(!cursors_section_reads(&mut state));

    state.results.results.session.toggle_cursor_tool();
    assert!(state.results.results.session.cursor_tool.is_armed());
    assert!(
        !state.results.results.session.cursors.any(),
        "re-arming must not resurrect cleared cursors"
    );
}

use crate::product::{AnalysisInstanceId, ContentDigest, ObjectRevision};
use crate::results::visualization_document::{
    FamilyAggregationMethod, FamilyAggregationPolicy, FamilyComparisonOperator, FamilyDimension,
    FamilyEncodingMap, FamilyFilterExpression, FamilyPredicate, FamilyPresentationPolicy,
    FamilyXDimension, FamilyXOrdering, MissingPointPolicy, TypedValue, ValueType,
};
use crate::state::{
    AnalysisResult, AnalysisResultFamilyMetadata, AnalysisResultProvenance, RetainedTrace,
    SimulationRun,
};
use crate::workbench::ChoicePreference;
use rspice_results::family_projection::FamilyManifest;

fn family_policy() -> FamilyPresentationPolicy {
    let process = FamilyDimension::new("process", ValueType::Text).unwrap();
    FamilyPresentationPolicy {
        x_dimension: FamilyXDimension {
            dimension: FamilyDimension::new("RGAIN", ValueType::Real).unwrap(),
            ordering: FamilyXOrdering::Source,
        },
        family_dimensions: vec![process.clone()],
        facet_layout: None,
        aggregation: FamilyAggregationPolicy {
            method: FamilyAggregationMethod::None,
            over_dimensions: Vec::new(),
        },
        filter: None,
        missing_points: MissingPointPolicy::ExcludeWithOmissionRecord,
        encodings: vec![
            FamilyEncodingMap::Color {
                dimension: process.clone(),
            },
            FamilyEncodingMap::Dash {
                dimension: process.clone(),
            },
            FamilyEncodingMap::Marker { dimension: process },
        ],
    }
}

fn family_analysis(values: Vec<f64>) -> AnalysisResult {
    AnalysisResult::new(41, AnalysisType::Corner, "PVT")
        .with_waveforms(vec![RetainedTrace::new(
            "V(out)",
            vec![101.0, 102.0, 103.0, 104.0, 105.0, 106.0],
            values,
            "#fff",
        )])
        .with_family_metadata(AnalysisResultFamilyMetadata::Corner {
            member_measurements: Vec::new(),
            x_values: vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0],
            x_label: "RGAIN".to_owned(),
            x_unit: "kOhm".to_owned(),
            temperatures_c: vec![27.0; 6],
            corner_labels: vec![
                "SS".to_owned(),
                "SS".to_owned(),
                "TT".to_owned(),
                "TT".to_owned(),
                "FF".to_owned(),
                "FF".to_owned(),
            ],
            failed_corners: 0,
        })
}

/// A one-analysis transient run with a single ramp on `V(out)`.
fn marker_fixture() -> ResultsTestHost {
    let mut state = ResultsTestHost::default();
    state.model.simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "Tran").with_waveforms(vec![
            RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![0.0, 5.0], "#fff"),
        ]),
    );
    state
}

#[test]
fn retained_and_live_expressions_align_real_analysis_waveforms() {
    use crate::analysis::calculator::{CalcValue, SimulationContext, evaluator, parser};

    let mut state = ResultsTestHost::default();
    let first = vec![0.0, 1.0, 3.0];
    let second = vec![0.0, 2.0, 3.0];
    state.model.simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "Tran").with_waveforms(vec![
            RetainedTrace::new("V(a)", first.clone(), first, "#fff"),
            RetainedTrace::new("V(b)", second.clone(), second, "#0af"),
        ]),
    );
    state.model.simulation.complete_run();
    let before = state
        .model
        .simulation
        .active_analysis()
        .unwrap()
        .waveforms
        .clone();

    let outputs = evaluate_expression(&state.model.simulation, 0, "V(a)-V(b)", None).unwrap();
    let series = &outputs[0].waveform;
    assert_eq!(
        series.x.read_whole().unwrap().as_ref(),
        &[0.0, 1.0, 2.0, 3.0]
    );
    assert_eq!(series.y.read_whole().unwrap().as_ref(), &[0.0; 4]);
    let expression = parser::try_parse("min(V(a)-V(b))").unwrap();
    assert_eq!(
        evaluator::evaluate(
            &expression,
            &SimulationContext::new(&state.model.simulation)
        )
        .unwrap(),
        CalcValue::Real(calculator::RealValue::Scalar(0.0))
    );
    assert_eq!(
        state.model.simulation.active_analysis().unwrap().waveforms,
        before
    );
}

#[test]
fn a_value_is_named_by_its_own_unit_not_the_strips() {
    let mut state = ResultsTestHost::default();
    state.model.simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "Tran").with_waveforms(vec![
            RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![0.0, 5.0], "#fff"),
            RetainedTrace::new("I(VDD)", vec![0.0, 1.0], vec![0.0, 1.5e-3], "#fff"),
        ]),
    );
    let presentation = state.model.preferences.result_presentation_policy();
    let quantity_policy = state.model.preferences.quantity_presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        &mut state.results.results,
        presentation.complex_number_display(),
        &Tokens::default(),
    );
    let model = &models[0];
    // Two units on one strip: the strip's own y_unit can only be right for
    // one of them, so a readout that used it mislabelled the other.
    assert_eq!(model.unit_panes().len(), 2);
    let volts = model.format_trace_value(&model.traces[0], 5.0, 6, quantity_policy);
    let amps = model.format_trace_value(&model.traces[1], 1.5e-3, 6, quantity_policy);
    assert!(
        volts.ends_with(" V"),
        "a node voltage reads in volts: {volts}"
    );
    assert!(
        amps.ends_with(" mA"),
        "a supply current reads in amps: {amps}"
    );
}

/// A value reads the same in a readout and in a table cell, each at the
/// reader's digits with its zeros kept, so readings stacked in a column end
/// at one decimal place (`1.500 V` above `1.144 V`).
///
/// The Table viewer once spelled the same value a second way.
#[test]
fn a_readout_and_a_table_cell_spell_a_value_alike() {
    let mut state = ResultsTestHost::default();
    state.model.simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "Tran").with_waveforms(vec![
            RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![0.0, 1.5], "#fff"),
        ]),
    );
    let presentation = state.model.preferences.result_presentation_policy();
    let quantity_policy = state.model.preferences.quantity_presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        &mut state.results.results,
        presentation.complex_number_display(),
        &Tokens::default(),
    );
    let model = &models[0];
    let digits = 4;

    assert_eq!(
        model.format_trace_value(&model.traces[0], 1.5, digits, quantity_policy),
        "1.500 V",
        "the legend chip, the cursor columns and the measurement rows"
    );
    assert_eq!(
        model.format_x(1.0e-3, digits, quantity_policy),
        "1.000 ms",
        "and the X column beside them"
    );
    assert_eq!(
        rspice_results_ui::waves::cursor_values::x_separation(
            model,
            0.0,
            1.0e-3,
            digits,
            quantity_policy
        ),
        "1.000 ms  (1.000 kHz)",
        "and the separation cell"
    );
    assert_eq!(
        model
            .format_sample(0, 1, digits, quantity_policy)
            .as_deref(),
        Some("1.500 V"),
        "and a table cell"
    );
    assert_eq!(
        model.format_x(1.0, digits, quantity_policy),
        "1.000 s",
        "and the table's own X column"
    );
}

/// A reading is what the simulator returned, cleared of the arithmetic
/// only: a 1 V sine reads 0 V at its zero crossing, not "122.4647 aV", and
/// two equal 354 µA readings differ by nothing, while a supply that peaks at
/// 10 mA reads its 500 nA sleep current, and what that changes by, at a
/// cursor, in the legend and as a measurement.
#[test]
fn a_reading_is_cleared_of_the_arithmetic_and_of_nothing_a_run_states() {
    use rspice_app_state::workbench::preferences::ScalarPreference;
    let mut state = ResultsTestHost::default();
    let time: Vec<f64> = (0..=8).map(|index| f64::from(index) * 0.125e-3).collect();
    let sine: Vec<f64> = time
        .iter()
        .map(|t| (std::f64::consts::TAU * 1.0e3 * t).sin())
        .collect();
    // A supply current flat at 354 µA but for the rounding of its samples.
    let current: Vec<f64> = time
        .iter()
        .enumerate()
        .map(|(index, _)| 354.0e-6 + if index % 2 == 0 { 0.0 } else { 1.25e-18 })
        .collect();
    // Peaks of 10 mA, then asleep at half a microampere.
    let asleep = vec![
        10.0e-3, 9.0e-3, 10.0e-3, 500.0e-9, 500.0e-9, 510.0e-9, 510.0e-9, 520.0e-9, 520.0e-9,
    ];
    state.model.simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "Tran").with_waveforms(vec![
            RetainedTrace::new("V(out)", time.clone(), sine, "#fff"),
            RetainedTrace::new("I(VDD)", time.clone(), current, "#fff"),
            RetainedTrace::new("I(VBAT)", time, asleep, "#fff"),
        ]),
    );
    state
        .model
        .preferences
        .set_scalar(ScalarPreference::DisplayedSignificantDigits, 4)
        .expect("four digits");
    let presentation = state.model.preferences.result_presentation_policy();
    let quantity_policy = state.model.preferences.quantity_presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        &mut state.results.results,
        presentation.complex_number_display(),
        &Tokens::default(),
    );
    let extent = |trace: &rspice_results_ui::waves::StripTrace| {
        let y = trace.held()?.1;
        let low = y.iter().copied().fold(f64::INFINITY, f64::min);
        let high = y.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        Some((low, high))
    };
    // A on the sine's zero crossing at half a period, B a sample later.
    let rows = rspice_results_ui::waves::readout::readout_rows_within(
        &models[0],
        CursorPair {
            a: Some(0.5e-3),
            b: Some(0.625e-3),
        },
        (presentation.readout(), quantity_policy),
        &rspice_results_ui::waves::as_returned,
        &extent,
    );
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].a, "0 V", "the zero crossing reads zero");
    assert_eq!(rows[1].a, "354.0 µA");
    assert_eq!(rows[1].b, "354.0 µA");
    assert_eq!(rows[1].delta, "0 A", "equal readings differ by nothing");
    assert_eq!(rows[1].slope, "0 A/s", "and have no slope");

    assert_eq!(rows[2].a, "500.0 nA");
    assert_eq!(rows[2].b, "510.0 nA");
    assert_eq!(rows[2].delta, "10.00 nA");
    assert_eq!(rows[2].slope, "80.00 µA/s");

    let linear = rspice_ui_kit::plot::SampleInterpolation::Linear;
    let model = &models[0];
    let legend = |trace: usize| {
        let trace = &model.traces[trace];
        let value = model.trace_value(trace, 0.5e-3, linear);
        model.format_trace_value(trace, value, 4, quantity_policy)
    };
    assert_eq!(legend(0), rows[0].a);
    assert_eq!(legend(2), rows[2].a);

    let measured = readout::measurement_values(
        &mut state.results.results.session.derived,
        model,
        None,
        4,
        quantity_policy,
        &rspice_results_ui::waves::as_returned,
    );
    let least = measured.iter().find(|row| row.label == "I(VBAT) min");
    assert_eq!(least.expect("its least value").value, "500.0 nA");
}

#[test]
fn a_slope_is_named_by_its_own_unit_not_the_strips() {
    let mut state = ResultsTestHost::default();
    state.model.simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "Tran").with_waveforms(vec![
            RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![0.0, 5.0], "#fff"),
            RetainedTrace::new("I(VDD)", vec![0.0, 1.0], vec![0.0, 1.5e-3], "#fff"),
        ]),
    );
    let presentation = state.model.preferences.result_presentation_policy();
    let quantity_policy = state.model.preferences.quantity_presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        &mut state.results.results,
        presentation.complex_number_display(),
        &Tokens::default(),
    );

    let cursors = CursorPair {
        a: Some(0.0),
        b: Some(1.0),
    };
    let slopes: Vec<String> = readout_rows(
        &models[0],
        cursors,
        presentation.readout(),
        quantity_policy,
        &rspice_results_ui::waves::as_returned,
    )
    .into_iter()
    .map(|row| row.slope)
    .collect();

    // The SLOPE column had its own copy of the unit mapping, keyed on the
    // strip, so the current on a mixed sheet reported volts per second. A
    // slope carries its SI prefix in front of the unit.
    assert_eq!(slopes.len(), 2);
    assert!(
        slopes[0].ends_with("V/s"),
        "a node voltage's slope reads in volts per second: {}",
        slopes[0]
    );
    assert!(
        slopes[1].ends_with("A/s"),
        "a supply current's slope reads in amps per second: {}",
        slopes[1]
    );
}

#[test]
fn a_copied_value_is_named_by_its_own_unit_not_the_strips() {
    let mut state = ResultsTestHost::default();
    state.model.simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "Tran").with_waveforms(vec![
            RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![0.0, 5.0], "#fff"),
            RetainedTrace::new("I(VDD)", vec![0.0, 1.0], vec![0.0, 1.5e-3], "#fff"),
        ]),
    );
    state.results.results.session.cursor_strip = Some(0);
    state.results.results.session.cursors.a = Some(1.0);

    let copied = copy_cursor_text(&mut state.results_parts()).expect("active cursor has copy data");

    // The clipboard carried the third copy of the unit mapping, keyed on the
    // strip, so a current pasted as millivolts.
    let current = copied
        .lines()
        .find(|line| line.starts_with("I(VDD)"))
        .expect("the copied readout lists the supply current");
    assert!(
        current.ends_with(" mA"),
        "a supply current copies in amps: {current}"
    );
}

#[test]
fn a_copied_noise_density_never_takes_a_second_prefix() {
    let mut state = ResultsTestHost::default();
    // 4e-12 V²/Hz projects to 2000 nV/√Hz — past the point where an SI copy
    // would reach for "k" and paste "2 knV/√Hz".
    state.model.simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Noise, "Noise").with_waveforms(vec![
            RetainedTrace::new("onoise", vec![1.0, 10.0], vec![4.0e-12, 4.0e-12], "#fff"),
        ]),
    );
    state.results.results.session.cursor_strip = Some(0);
    state.results.results.session.cursors.a = Some(10.0);

    let copied = copy_cursor_text(&mut state.results_parts()).expect("active cursor has copy data");

    let noise = copied
        .lines()
        .find(|line| line.starts_with("onoise"))
        .expect("the copied readout lists the output noise");
    assert!(
        noise.ends_with(" nV/√Hz"),
        "an already-prefixed unit copies unprefixed: {noise}"
    );
}

/// A pane whose only signal the reader hid takes no row, and showing the
/// signal again brings the pane back.
#[test]
fn a_pane_whose_signal_the_reader_hid_returns_when_it_is_shown() {
    let mut state = marker_fixture();
    let panes = |state: &mut ResultsTestHost| -> Vec<(String, usize)> {
        let presentation = state.model.preferences.result_presentation_policy();
        let models = cached_models(
            &state.model.simulation,
            &mut state.results.results,
            presentation.complex_number_display(),
            &Tokens::default(),
        );
        models[0]
            .unit_panes()
            .iter()
            .map(|pane| (pane.unit.to_owned(), pane.traces.len()))
            .collect()
    };
    toggle_visibility(&mut state.results_parts(), 0, 0);
    assert!(
        panes(&mut state).is_empty(),
        "the hidden signal's pane takes no row"
    );
    toggle_visibility(&mut state.results_parts(), 0, 0);
    assert_eq!(panes(&mut state), [("V".to_owned(), 1)]);
}

#[test]
fn quick_view_visibility_never_mutates_retained_or_live_waveforms() {
    let mut state = marker_fixture();
    let retained_default = state.model.simulation.retained.runs[0].analyses[0].waveforms[0].visible;
    let live_default = state
        .model
        .simulation
        .view
        .waveforms
        .first()
        .map(|waveform| waveform.visible);

    toggle_visibility(&mut state.results_parts(), 0, 0);

    assert_eq!(
        state.model.simulation.retained.runs[0].analyses[0].waveforms[0].visible, retained_default,
        "quick-view presentation must not rewrite the retained dataset"
    );
    assert_eq!(
        state
            .model
            .simulation
            .view
            .waveforms
            .first()
            .map(|waveform| waveform.visible),
        live_default,
        "quick-view presentation must not rewrite the legacy live projection"
    );
    let presentation = state.model.preferences.result_presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        &mut state.results.results,
        presentation.complex_number_display(),
        &Tokens::default(),
    );
    assert!(
        !models[0]
            .traces
            .iter()
            .any(|trace| !trace.overlay && trace.waveform_index == 0 && trace.visible),
        "the hidden source is drawn"
    );

    toggle_visibility(&mut state.results_parts(), 0, 0);
    assert!(state.results.results.session.waveform_visibility.is_empty());
    assert_eq!(
        state.model.simulation.retained.runs[0].analyses[0].waveforms[0].visible,
        retained_default
    );
}

#[test]
fn shared_x_frame_exposes_current_and_full_ranges_to_accessibility() {
    let mut state = marker_fixture();
    state.results.results.session.cursor_strip = Some(0);
    state.results.results.session.cursors.a = Some(0.25);
    state.results.results.session.cursors.b = Some(0.75);
    let presentation = state.model.preferences.result_presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        &mut state.results.results,
        presentation.complex_number_display(),
        &Tokens::default(),
    );
    let model = &models[0];
    set_shared_x_view(
        &mut state.results.results.session,
        model.analysis_key,
        Some((0.25, 0.75)),
    );
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let output = ctx.run_headless(Default::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            show(ui, &mut state.results_parts());
        });
    });
    let nodes = output
        .platform_output
        .accesskit_update
        .expect("AccessKit tree")
        .nodes;
    assert!(nodes.iter().any(|(_, node)| {
        node.role() == egui::accesskit::Role::GraphicsDocument
            && node.label().is_some_and(|label| {
                label.contains("Shared ")
                    && label.contains("Current range")
                    && label.contains("Full retained range")
                    && label.contains("Cursor A")
                    && label.contains("cursor B")
            })
    }));
}

#[test]
fn each_cursor_trace_reports_its_own_linear_slope() {
    let mut state = marker_fixture();
    let presentation = state.model.preferences.result_presentation_policy();
    let quantity_policy = state.model.preferences.quantity_presentation_policy();
    let complex_display = presentation.complex_number_display();
    let models = cached_models(
        &state.model.simulation,
        &mut state.results.results,
        complex_display,
        &Tokens::default(),
    );

    let cursors = CursorPair {
        a: Some(0.0),
        b: Some(1.0),
    };
    let slopes: Vec<String> = readout_rows(
        &models[0],
        cursors,
        presentation.readout(),
        quantity_policy,
        &rspice_results_ui::waves::as_returned,
    )
    .into_iter()
    .map(|row| row.slope)
    .collect();

    assert_eq!(slopes.len(), 1);
    assert!(
        slopes[0].contains("5") && slopes[0].contains("V/s"),
        "unexpected slope readout: {}",
        slopes[0]
    );
}

fn marker_identity(state: &ResultsTestHost) -> (AnalysisPresentationKey, WaveformPresentationKey) {
    let run = state
        .model
        .simulation
        .active_run()
        .expect("active marker run");
    let analysis = AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0]);
    let waveform = WaveformPresentationKey {
        analysis,
        trace: TracePresentationKey {
            source_name: "V(out)".to_owned(),
            kind: TraceKind::Value as u8,
            family_group: 0,
        },
    };
    (analysis, waveform)
}

#[test]
fn a_marker_never_migrates_to_a_different_dataset_after_a_re_run() {
    let waveforms = || {
        vec![RetainedTrace::new(
            "V(out)",
            vec![0.0, 1.0],
            vec![0.0, 5.0],
            "#fff",
        )]
    };
    let mut simulation = SimulationState::default();
    simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "Tran").with_waveforms(waveforms()),
    );
    let mut derived = DerivedSeries::default();
    let first = build_models(
        &simulation,
        &mut derived,
        &Tokens::default(),
        false,
        ComplexNumberDisplay::MagnitudePhaseDegrees,
        Default::default(),
        None,
        &Default::default(),
    );
    let anchor = anchor_key(&first[0], &first[0].traces[0]);

    simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "Tran").with_waveforms(waveforms()),
    );
    let mut derived = DerivedSeries::default();
    let second = build_models(
        &simulation,
        &mut derived,
        &Tokens::default(),
        false,
        ComplexNumberDisplay::MagnitudePhaseDegrees,
        Default::default(),
        None,
        &Default::default(),
    );
    let migrated = second[0]
        .traces
        .iter()
        .find(|trace| !trace.overlay && anchor_key(&second[0], trace) == anchor);
    assert!(
        migrated.is_none(),
        "a marker owned by the prior immutable dataset must not relabel itself as the new run"
    );
}

#[test]
fn markers_alone_give_the_cursors_section_something_to_read() {
    let mut state = marker_fixture();
    let (analysis, _) = marker_identity(&state);
    state.quick_frame();
    assert!(!cursors_section_reads(&mut state));

    state.place_marker("V(out)", 0.5).expect("a marker");
    assert!(cursors_section_reads(&mut state), "a marker alone is read");

    // A closed strip takes its markers off screen with it.
    state.results.results.session.hidden_strips.insert(analysis);
    assert!(!cursors_section_reads(&mut state));
}

#[test]
fn markers_outlive_the_tool_that_placed_them() {
    let mut state = marker_fixture();
    assert!(
        !state.results.results.session.marker_tool.is_armed(),
        "annotating is deliberate — the tool is off until asked for"
    );
    state.quick_frame();
    state.results.results.session.toggle_marker_tool();
    let marker = state.place_marker("V(out)", 0.5).expect("a marker");
    state.results.results.session.toggle_marker_tool();

    assert!(!state.results.results.session.marker_tool.is_armed());
    assert_eq!(state.results.results.session.document_markers.len(), 1);

    // Cursors are a readout and clear; markers are content and do not.
    state.results.results.session.clear_cursors();
    state.quick_frame();
    let markers = &state.results.results.session.document_markers;
    assert_eq!(markers.len(), 1);
    assert_eq!(markers[0].retained_id, marker.marker_id);
}

#[test]
fn removing_a_marker_takes_its_open_edit_with_it() {
    let mut state = marker_fixture();
    state.quick_frame();
    let first = state.place_marker("V(out)", 0.5).expect("a marker");
    marker_dialog::open(&mut state.results_parts(), first);
    assert!(state.results.results.session.marker_edit.is_some());

    super::super::remove_marker(&mut state.results_parts(), first);

    assert!(state.results.results.session.document_markers.is_empty());
    assert!(
        state.results.results.session.marker_edit.is_none(),
        "an edit of a marker that no longer exists has nothing to apply to"
    );

    // Ids are not recycled: M1 must not come back meaning something else.
    let second = state.place_marker("V(out)", 0.9).expect("another marker");
    assert_ne!(first, second);
}

/// Placing a marker opens its purpose dialog seeded from the marker itself,
/// so the label and kind are chosen once rather than cycled into place.
#[test]
fn opening_a_marker_edit_seeds_the_draft_from_the_marker() {
    let mut state = marker_fixture();
    state.quick_frame();
    let marker = state.place_marker("V(out)", 0.5).expect("a marker");
    state.mark(marker, "overshoot", MarkerKind::Peak(Default::default()));

    marker_dialog::open(&mut state.results_parts(), marker);

    let draft = state
        .results
        .results
        .session
        .marker_edit
        .clone()
        .expect("draft opened");
    assert_eq!(draft.selector, marker);
    assert_eq!(draft.note, "overshoot");
    assert_eq!(draft.kind, MarkerKind::Peak(Default::default()));
}

#[test]
fn only_a_spec_marker_declines_to_report_a_trace_value() {
    assert!(MarkerKind::Note.rides_a_trace());
    assert!(MarkerKind::Peak(Default::default()).rides_a_trace());
    assert!(
        !MarkerKind::Spec.rides_a_trace(),
        "a spec constrains the axis position, not one curve"
    );

    // Every kind the dialog offers says what choosing it asserts, and the
    // renderer draws all of them: the dialog can never offer a marker the
    // canvas could not produce.
    for kind in MarkerKind::ALL {
        assert!(
            kind.dialog_label()
                .starts_with(&kind.label()[..1].to_uppercase()),
            "{} must name itself in the dialog",
            kind.label()
        );
    }
}

#[test]
fn decibel_projection_preserves_exact_zero_as_negative_infinity() {
    let mut derived = DerivedSeries::default();
    let values = derived.db(0xD1570, &vec![1.0, 0.1, 0.0].into());

    assert_eq!(values.sample(0), Some(0.0));
    assert_eq!(values.sample(1), Some(-20.0));
    assert_eq!(values.sample(2), Some(f64::NEG_INFINITY));
}

#[test]
fn mixed_units_on_one_analysis_become_separate_panes() {
    let mut simulation = SimulationState::default();
    simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "Tran").with_waveforms(vec![
            RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![0.0, 5.0], "#fff"),
            RetainedTrace::new("I(R1)", vec![0.0, 1.0], vec![0.0, 1.0e-3], "#fff"),
            RetainedTrace::new("V(in)", vec![0.0, 1.0], vec![0.0, 1.0], "#fff"),
        ]),
    );
    let mut derived = DerivedSeries::default();
    let models = build_models(
        &simulation,
        &mut derived,
        &Tokens::default(),
        false,
        ComplexNumberDisplay::MagnitudePhaseDegrees,
        Default::default(),
        None,
        &Default::default(),
    );

    let panes = models[0].unit_panes();
    assert_eq!(panes.len(), 2, "volts and amps cannot share an axis");
    assert_eq!(panes[0].unit, "V");
    assert_eq!(
        panes[0].traces.len(),
        2,
        "both voltages belong to the volt pane"
    );
    assert_eq!(panes[1].unit, "A");
    assert_eq!(panes[1].traces.len(), 1);
}

/// A current the dataset does not plot, and nobody has, opens no pane: the
/// strip is its volts alone until the current is plotted. A pane the reader
/// emptied stays (see `hidden_unit_signals_keep_a_pane_available_for_reactivation`).
#[test]
fn a_trace_hidden_only_by_default_opens_no_pane() {
    let mut simulation = SimulationState::default();
    simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "Tran").with_waveforms(vec![
            RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![0.0, 5.0], "#fff"),
            RetainedTrace::new("I(R1)", vec![0.0, 1.0], vec![0.0, 1.0e-3], "#fff"),
        ]),
    );
    if let Some(run) = simulation.active_run_mut()
        && let Some(analysis) = run.analyses.get_mut(0)
        && let Some(current) = analysis.waveforms.get_mut(1)
    {
        current.visible = false;
    }
    let mut derived = DerivedSeries::default();
    let models = build_models(
        &simulation,
        &mut derived,
        &Tokens::default(),
        false,
        ComplexNumberDisplay::MagnitudePhaseDegrees,
        Default::default(),
        None,
        &Default::default(),
    );

    let panes = models[0].unit_panes();
    assert_eq!(panes.len(), 1, "no pane for a current nobody plotted");
    assert_eq!(panes[0].unit, "V");
}

#[test]
fn noise_analyses_project_psd_into_an_nv_sqrt_hz_pane() {
    let mut simulation = SimulationState::default();
    simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Noise, "NOISE").with_waveforms(vec![
            RetainedTrace::new("onoise", vec![1.0, 10.0], vec![1.0e-18, 4.0e-18], "#fff"),
        ]),
    );
    let mut derived = DerivedSeries::default();
    let models = build_models(
        &simulation,
        &mut derived,
        &Tokens::default(),
        false,
        ComplexNumberDisplay::MagnitudePhaseDegrees,
        Default::default(),
        None,
        &Default::default(),
    );

    let panes = models[0].unit_panes();
    assert_eq!(panes.len(), 1);
    assert_eq!(panes[0].unit, "nV/√Hz");
    // 1e-18 V²/Hz → 1 nV/√Hz; 4e-18 → 2 nV/√Hz. The projection is the
    // exact amplitude-density conversion, not a relabeled PSD.
    let trace = &models[0].traces[0];
    assert!((trace.y.read_whole().unwrap()[0] - 1.0).abs() < 1e-9);
    assert!((trace.y.read_whole().unwrap()[1] - 2.0).abs() < 1e-9);
}

#[test]
fn noise_input_units_use_current_density_without_a_second_si_prefix() {
    let mut simulation = SimulationState::default();
    simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Noise, "NOISE").with_waveforms(vec![
            RetainedTrace::new("inoise", vec![1.0, 10.0], vec![1e-18, 4e-18], "#fff")
                .with_unit("A²/Hz"),
        ]),
    );
    let mut derived = DerivedSeries::default();
    let models = build_models(
        &simulation,
        &mut derived,
        &Tokens::default(),
        false,
        ComplexNumberDisplay::MagnitudePhaseDegrees,
        Default::default(),
        None,
        &Default::default(),
    );
    assert_eq!(models[0].unit_panes()[0].unit, "nA/√Hz");
    assert!((models[0].traces[0].y.read_whole().unwrap()[1] - 2.0).abs() < 1e-12);
    assert_eq!(
        rspice_results::number_format::fmt_si_significant(2000.0, "nA/√Hz", 4),
        "2000 nA/√Hz"
    );
}

#[test]
fn phase_panes_order_after_quantity_panes_regardless_of_waveform_order() {
    let mut simulation = SimulationState::default();
    simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Ac, "AC").with_waveforms(vec![
            RetainedTrace::new("phase(V(out))", vec![1.0, 10.0], vec![0.0, -45.0], "#fff"),
            RetainedTrace::new("|V(out)|", vec![1.0, 10.0], vec![1.0, 0.5], "#fff"),
        ]),
    );
    let mut derived = DerivedSeries::default();
    let models = build_models(
        &simulation,
        &mut derived,
        &Tokens::default(),
        false,
        ComplexNumberDisplay::MagnitudePhaseDegrees,
        Default::default(),
        None,
        &Default::default(),
    );

    let panes = models[0].unit_panes();
    assert_eq!(panes.len(), 2);
    assert_eq!(
        panes[0].unit, "dB",
        "magnitude is the primary pane even when the dataset lists phase first"
    );
    assert_eq!(panes[1].unit, "°");
}

#[test]
fn hbnoise_figure_keeps_decibels_in_a_separate_pane_from_density() {
    let mut simulation = SimulationState::default();
    simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Hbnoise, "HBNOISE").with_waveforms(vec![
            RetainedTrace::new("onoise", vec![1e3, 1e4], vec![1e-18, 4e-18], "#fff"),
            RetainedTrace::new("Noise figure (SSB)", vec![1e3, 1e4], vec![0.0, 3.0], "#fff")
                .with_unit("dB"),
        ]),
    );
    let mut derived = DerivedSeries::default();
    let models = build_models(
        &simulation,
        &mut derived,
        &Tokens::default(),
        false,
        ComplexNumberDisplay::MagnitudePhaseDegrees,
        Default::default(),
        None,
        &Default::default(),
    );
    assert_eq!(models.len(), 1);
    assert!(matches!(models[0].traces[0].kind, TraceKind::NoiseDensity));
    assert_eq!(
        models[0].traces[0].y.read_whole().unwrap().as_ref(),
        &[1.0, 2.0]
    );
    assert!(matches!(models[0].traces[1].kind, TraceKind::Value));
    assert_eq!(models[0].traces[1].unit.as_deref(), Some("dB"));
    assert_eq!(
        models[0].traces[1].y.read_whole().unwrap().as_ref(),
        &[0.0, 3.0]
    );
    assert_eq!(models[0].unit_panes().len(), 2);
}

#[test]
fn family_selection_projects_exact_source_rows_without_mutating_the_run() {
    let mut simulation = SimulationState::default();
    simulation.start_run().add_analysis(
        AnalysisResult::new(41, AnalysisType::Corner, "PVT").with_waveforms(vec![
            RetainedTrace::new(
                "V(out)",
                vec![1.0, 2.0, 3.0, 4.0],
                vec![10.0, 20.0, 30.0, 40.0],
                "#fff",
            ),
        ]),
    );
    let run = simulation.active_run().expect("active run");
    let selection = SourceSampleSelection::new(run.dataset_id, 41, vec![1, 3])
        .expect("ordered exact selection");
    let mut derived = DerivedSeries::default();

    let models = build_models(
        &simulation,
        &mut derived,
        &Tokens::default(),
        false,
        ComplexNumberDisplay::MagnitudePhaseDegrees,
        Default::default(),
        Some(&selection),
        &Default::default(),
    );

    assert_eq!(
        models[0].traces[0].x.read_whole().unwrap().as_ref(),
        &[2.0, 4.0]
    );
    assert_eq!(
        models[0].traces[0].y.read_whole().unwrap().as_ref(),
        &[20.0, 40.0]
    );
    let original = &simulation.active_run().unwrap().analyses[0].waveforms[0];
    assert_eq!(
        original.x.read_whole().unwrap().as_ref(),
        &[1.0, 2.0, 3.0, 4.0]
    );
    assert_eq!(
        original.y.read_whole().unwrap().as_ref(),
        &[10.0, 20.0, 30.0, 40.0]
    );
}

#[test]
fn family_policy_expands_stable_styles_and_preserves_overlay_sources() {
    let mut active = SimulationRun::new(2);
    active.add_analysis(family_analysis(vec![10.0, 20.0, 30.0, 40.0, 50.0, 60.0]));
    let active_dataset = active.dataset_id;
    let manifest = FamilyManifest::from_metadata(
        active.analyses[0].analysis_type,
        active.analyses[0].family_metadata.as_ref(),
    )
    .unwrap()
    .unwrap();
    let selection = SourceSampleSelection::new(active_dataset, 41, vec![0, 1, 2, 3, 4, 5])
        .unwrap()
        .with_family_presentation(&manifest, &family_policy())
        .unwrap();

    let mut overlay = SimulationRun::new(1);
    overlay.add_analysis(family_analysis(vec![11.0, 21.0, 31.0, 41.0, 51.0, 61.0]));
    let overlay_dataset = overlay.dataset_id;
    let mut simulation = SimulationState {
        retained: crate::state::RetainedSimulationState {
            runs: vec![active, overlay].into(),
            ..Default::default()
        },
        view: crate::state::SimulationViewState {
            active_analysis_idx: Some(0),
            overlay_dataset_ids: vec![overlay_dataset],
            ..Default::default()
        },
        ..SimulationState::default()
    };
    simulation.place_shown_run(Some(0));
    let mut derived = DerivedSeries::default();

    let models = build_models(
        &simulation,
        &mut derived,
        &Tokens::default(),
        false,
        ComplexNumberDisplay::MagnitudePhaseDegrees,
        Default::default(),
        Some(&selection),
        &Default::default(),
    );

    let model = &models[0];
    assert_eq!(model.signal_trace_count, 3);
    assert_eq!(
        model.traces.len(),
        6,
        "overlay signal must project through every exact family group"
    );
    assert_eq!(model.x_label, "RGAIN");
    assert_eq!(model.x_unit, "kOhm");
    assert_eq!(model.x_scale, XScale::Linear);
    // A policy colours its groups in the theme's trace hues, the one palette
    // every curve is coloured from.
    let hues = Tokens::default().color.traces;
    assert!(
        model
            .traces
            .iter()
            .filter(|trace| !trace.overlay)
            .all(|trace| hues.contains(&trace.color)),
        "a family group draws outside the trace palette"
    );
    let ss = model
        .traces
        .iter()
        .find(|trace| !trace.overlay && trace.name.contains("SS"))
        .unwrap();
    let tt = model
        .traces
        .iter()
        .find(|trace| !trace.overlay && trace.name.contains("TT"))
        .unwrap();
    let tt_visibility_key = tt.family_visibility_key.unwrap();
    assert_eq!(ss.x.read_whole().unwrap().as_ref(), &[1.0, 2.0]);
    assert_eq!(ss.y.read_whole().unwrap().as_ref(), &[10.0, 20.0]);
    assert_eq!(tt.x.read_whole().unwrap().as_ref(), &[3.0, 4.0]);
    assert_eq!(tt.y.read_whole().unwrap().as_ref(), &[30.0, 40.0]);
    assert_ne!(ss.color, tt.color);
    assert_ne!(
        ss.family_style.unwrap().marker_ordinal,
        tt.family_style.unwrap().marker_ordinal
    );
    let styled = apply_family_trace_style(
        Trace::new(
            ss.x.in_memory().unwrap(),
            ss.y.in_memory().unwrap(),
            ss.color,
        ),
        ss.family_style,
    );
    assert_eq!(styled.dash_style, ss.family_style.unwrap().dash_ordinal);
    assert_eq!(styled.marker_style, ss.family_style.unwrap().marker_ordinal);
    assert!(styled.show_single_point);
    assert!(model.traces.last().unwrap().overlay);
    assert_eq!(
        model
            .traces
            .last()
            .unwrap()
            .x
            .read_whole()
            .unwrap()
            .as_ref(),
        &[3.0, 4.0]
    );

    let source = &simulation.retained.runs[0].analyses[0].waveforms[0];
    assert_eq!(
        source.x.read_whole().unwrap().as_ref(),
        &[101.0, 102.0, 103.0, 104.0, 105.0, 106.0]
    );
    assert_eq!(
        source.y.read_whole().unwrap().as_ref(),
        &[10.0, 20.0, 30.0, 40.0, 50.0, 60.0]
    );

    let mut copied = String::new();
    append_copied_cursor(
        &mut copied,
        "A",
        3.0,
        model,
        SampleInterpolation::Linear,
        crate::quantity::QuantityPresentationPolicy::default(),
    );
    assert!(copied.contains("A RGAIN ="));
    assert!(copied.contains("kOhm"));
    let domain = model.cursor_domain();
    let mut incompatible_unit = domain.clone();
    incompatible_unit.x_unit = "Ohm".to_owned();
    assert_ne!(domain, incompatible_unit);
    let mut incompatible_label = domain.clone();
    incompatible_label.x_label = "Resistance".to_owned();
    assert_ne!(domain, incompatible_label);

    let mut results = ResultsState::default();
    results.set_sample_selection(Some(selection.clone()));
    results.toggle_family_trace_visibility(tt_visibility_key);
    let toggled = build_models(
        &simulation,
        &mut results.session.derived,
        &Tokens::default(),
        false,
        ComplexNumberDisplay::MagnitudePhaseDegrees,
        Default::default(),
        Some(&selection),
        &results.session.hidden_family_traces,
    );
    let toggled_model = &toggled[0];
    assert!(
        toggled_model
            .traces
            .iter()
            .find(|trace| !trace.overlay && trace.name.contains("SS"))
            .unwrap()
            .visible
    );
    assert!(
        !toggled_model
            .traces
            .iter()
            .find(|trace| !trace.overlay && trace.name.contains("TT"))
            .unwrap()
            .visible
    );
    for overlay in toggled_model.traces.iter().filter(|trace| trace.overlay) {
        let active = toggled_model
            .traces
            .iter()
            .find(|trace| {
                !trace.overlay
                    && trace.presentation_key == overlay.presentation_key
                    && trace.kind == overlay.kind
            })
            .unwrap();
        assert_eq!(overlay.visible, active.visible);
    }
    assert!(
        toggled_model
            .traces
            .iter()
            .any(|trace| trace.overlay && trace.visible)
    );
    assert!(simulation.retained.runs[0].analyses[0].waveforms[0].visible);
    results.set_sample_selection(None);
    assert!(results.session.hidden_family_traces.is_empty());
}

#[test]
fn incompatible_family_overlay_is_visibly_rejected_without_drawing_native_x() {
    let mut active = SimulationRun::new(2);
    active.add_analysis(family_analysis(vec![10.0, 20.0, 30.0, 40.0, 50.0, 60.0]));
    let manifest = FamilyManifest::from_metadata(
        active.analyses[0].analysis_type,
        active.analyses[0].family_metadata.as_ref(),
    )
    .unwrap()
    .unwrap();
    let selection = SourceSampleSelection::new(active.dataset_id, 41, vec![0, 1, 2, 3, 4, 5])
        .unwrap()
        .with_family_presentation(&manifest, &family_policy())
        .unwrap();

    let mut incompatible = family_analysis(vec![11.0, 21.0, 31.0, 41.0, 51.0, 61.0]);
    let Some(AnalysisResultFamilyMetadata::Corner { x_unit, .. }) =
        incompatible.family_metadata.as_mut()
    else {
        panic!("corner metadata");
    };
    *x_unit = "Ohm".to_owned();
    let mut overlay = SimulationRun::new(1);
    overlay.add_analysis(incompatible);
    let overlay_dataset = overlay.dataset_id;
    let mut simulation = SimulationState {
        retained: crate::state::RetainedSimulationState {
            runs: vec![active, overlay].into(),
            ..Default::default()
        },
        view: crate::state::SimulationViewState {
            overlay_dataset_ids: vec![overlay_dataset],
            ..Default::default()
        },
        ..SimulationState::default()
    };
    simulation.place_shown_run(Some(0));

    let models = build_models(
        &simulation,
        &mut DerivedSeries::default(),
        &Tokens::default(),
        false,
        ComplexNumberDisplay::MagnitudePhaseDegrees,
        Default::default(),
        Some(&selection),
        &Default::default(),
    );
    assert_eq!(models[0].traces.len(), models[0].signal_trace_count);
    assert!(models[0].subtitle.contains("incompatible overlay hidden"));
    assert!(models[0].traces.iter().all(|trace| !trace.overlay));
}

#[test]
fn filtered_overlay_uses_typed_ast_and_ignores_excluded_duplicate_x_rows() {
    let mut active = SimulationRun::new(2);
    active.add_analysis(family_analysis(vec![10.0, 20.0, 30.0, 40.0, 50.0, 60.0]));
    let manifest = FamilyManifest::from_metadata(
        active.analyses[0].analysis_type,
        active.analyses[0].family_metadata.as_ref(),
    )
    .unwrap()
    .unwrap();
    let process = FamilyDimension::new("process", ValueType::Text).unwrap();
    let mut policy = family_policy();
    policy.filter = Some(FamilyFilterExpression {
        // Deliberately contradictory UI source: the typed AST is the
        // persisted execution contract.
        source: "process = SS".to_owned(),
        predicate: FamilyPredicate::Compare {
            dimension: process,
            operator: FamilyComparisonOperator::Equal,
            value: TypedValue::Text("TT".to_owned()),
        },
    });
    let indices = manifest
        .matching_source_indices_for_filter(policy.filter.as_ref())
        .unwrap();
    assert_eq!(indices, [2, 3]);
    let selection = SourceSampleSelection::new(active.dataset_id, 41, indices)
        .unwrap()
        .with_family_presentation(&manifest, &policy)
        .unwrap();

    let mut overlay_analysis = family_analysis(vec![11.0, 21.0, 31.0, 41.0, 51.0, 61.0]);
    let Some(AnalysisResultFamilyMetadata::Corner { x_values, .. }) =
        overlay_analysis.family_metadata.as_mut()
    else {
        panic!("corner metadata");
    };
    // Excluded SS rows are non-monotonic. Re-evaluating all overlay rows
    // would reject this otherwise compatible filtered TT projection.
    x_values[0] = 1.0;
    x_values[1] = 1.0;
    let mut overlay = SimulationRun::new(1);
    overlay.add_analysis(overlay_analysis);
    let overlay_dataset = overlay.dataset_id;
    let mut simulation = SimulationState {
        retained: crate::state::RetainedSimulationState {
            runs: vec![active, overlay].into(),
            ..Default::default()
        },
        view: crate::state::SimulationViewState {
            overlay_dataset_ids: vec![overlay_dataset],
            ..Default::default()
        },
        ..SimulationState::default()
    };
    simulation.place_shown_run(Some(0));

    let models = build_models(
        &simulation,
        &mut DerivedSeries::default(),
        &Tokens::default(),
        false,
        ComplexNumberDisplay::MagnitudePhaseDegrees,
        Default::default(),
        Some(&selection),
        &Default::default(),
    );
    assert_eq!(models[0].signal_trace_count, 1);
    assert_eq!(models[0].traces.len(), 2);
    let overlay = models[0].traces.iter().find(|trace| trace.overlay).unwrap();
    assert_eq!(overlay.x.read_whole().unwrap().as_ref(), &[3.0, 4.0]);
    assert_eq!(overlay.y.read_whole().unwrap().as_ref(), &[31.0, 41.0]);
}

fn ac_result(source_id: AnalysisInstanceId, values: [f64; 2], snapshot_byte: u8) -> AnalysisResult {
    AnalysisResult::new(1, AnalysisType::Ac, "AC")
        .with_waveforms(vec![RetainedTrace::new(
            "V(out)",
            vec![1.0, 10.0],
            values.to_vec(),
            "#fff",
        )])
        .with_provenance(
            AnalysisResultProvenance::new(
                source_id,
                ObjectRevision::INITIAL,
                ContentDigest::from_bytes([snapshot_byte; 32]),
                Vec::new(),
            )
            .expect("valid AC provenance"),
        )
}

#[test]
fn overlays_pair_two_same_kind_results_by_exact_source_instance() {
    let first_id = AnalysisInstanceId::new();
    let second_id = AnalysisInstanceId::new();

    let mut active = SimulationRun::new(2);
    active.add_analysis(ac_result(first_id, [1.0, 2.0], 0x11));
    active.add_analysis(ac_result(second_id, [3.0, 4.0], 0x11));

    let mut overlay = SimulationRun::new(1);
    // Reverse the same-kind result order: kind/label matching would alias
    // the first overlay result onto both active strips.
    overlay.add_analysis(ac_result(second_id, [201.0, 202.0], 0x22));
    overlay.add_analysis(ac_result(first_id, [101.0, 102.0], 0x22));
    let overlay_dataset_id = overlay.dataset_id;

    let mut simulation = SimulationState {
        retained: crate::state::RetainedSimulationState {
            runs: vec![active, overlay].into(),
            ..Default::default()
        },
        view: crate::state::SimulationViewState {
            overlay_dataset_ids: vec![overlay_dataset_id],
            ..Default::default()
        },
        ..SimulationState::default()
    };
    simulation.place_shown_run(Some(0));
    assert!(simulation.select_analysis(0));
    let mut derived = DerivedSeries::default();

    let models = build_models(
        &simulation,
        &mut derived,
        &Tokens::default(),
        false,
        ComplexNumberDisplay::MagnitudePhaseDegrees,
        Default::default(),
        None,
        &Default::default(),
    );

    assert_eq!(models.len(), 2);
    assert_eq!(models[0].signal_trace_count, 1);
    assert_eq!(models[0].traces.len(), 2);
    assert!(models[0].traces[1].overlay);
    assert_eq!(
        models[0].traces[1].y.read_whole().unwrap().as_ref(),
        &[101.0, 102.0]
    );
    assert_eq!(models[1].signal_trace_count, 1);
    assert_eq!(models[1].traces.len(), 2);
    assert!(models[1].traces[1].overlay);
    assert_eq!(
        models[1].traces[1].y.read_whole().unwrap().as_ref(),
        &[201.0, 202.0]
    );
}

#[test]
fn complex_display_policy_uses_original_components_or_radian_phase() {
    let magnitude = RetainedTrace::new("|V(out)|", vec![1.0, 10.0], vec![1.0, 10.0], "#fff")
        .with_complex_components("V(out)", vec![0.8, 6.0], vec![0.6, 8.0]);
    let phase = RetainedTrace::new("phase(V(out))", vec![1.0, 10.0], vec![180.0, 90.0], "#aaa");
    let mut simulation = SimulationState::default();
    simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Ac, "AC").with_waveforms(vec![magnitude, phase]),
    );

    let mut derived = DerivedSeries::default();
    let cartesian = build_models(
        &simulation,
        &mut derived,
        &Tokens::default(),
        false,
        ComplexNumberDisplay::RealImaginary,
        Default::default(),
        None,
        &Default::default(),
    );
    assert_eq!(cartesian[0].signal_trace_count, 2);
    assert_eq!(cartesian[0].y_unit, "");
    assert_eq!(cartesian[0].traces[0].name, "re(V(out))");
    assert_eq!(
        cartesian[0].traces[0].y.read_whole().unwrap().as_ref(),
        &[0.8, 6.0]
    );
    assert_eq!(cartesian[0].traces[1].name, "im(V(out))");
    assert_eq!(
        cartesian[0].traces[1].y.read_whole().unwrap().as_ref(),
        &[0.6, 8.0]
    );
}

/// Results ▸ Waveform defaults: an AC magnitude is drawn in decibels over a
/// decade axis unless the reader chose the linear quantity or a linear
/// frequency axis, and each choice changes only what it names.
#[test]
fn ac_magnitude_and_frequency_axis_follow_the_reader_choice() {
    let magnitude = RetainedTrace::new("|V(out)|", vec![1.0, 10.0], vec![1.0, 10.0], "#fff");
    let mut simulation = SimulationState::default();
    simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Ac, "AC").with_waveforms(vec![magnitude]),
    );
    let project = |ac| {
        build_models(
            &simulation,
            &mut DerivedSeries::default(),
            &Tokens::default(),
            false,
            ComplexNumberDisplay::MagnitudePhaseDegrees,
            ac,
            None,
            &Default::default(),
        )
    };
    let shipped = project(rspice_results_ui::waves::AcDisplay::default());
    assert_eq!(shipped[0].x_scale, XScale::Log10);
    assert_eq!(
        shipped[0].traces[0].y.read_whole().unwrap().as_ref(),
        &[0.0, 20.0]
    );

    let linear = project(rspice_results_ui::waves::AcDisplay {
        linear_magnitude: true,
        linear_frequency: true,
    });
    assert_eq!(linear[0].x_scale, XScale::Linear);
    assert_eq!(
        linear[0].traces[0].y.read_whole().unwrap().as_ref(),
        &[1.0, 10.0]
    );
}

/// A drawing saves its outputs as `V(out)`, and a frequency run gives such an
/// output, and a ratio of two, a magnitude as it gives `|V(out)|` one: each
/// follows the choice of decibels, plotted by the run or ticked. A power has
/// no such level.
#[test]
fn a_saved_output_of_a_frequency_run_follows_the_magnitude_choice() {
    let output = |name: &str, unit: &str, visible: bool| {
        let mut trace = RetainedTrace::new(name, vec![1.0, 10.0], vec![1.0, 10.0], "#fff")
            .with_unit(unit)
            .with_complex_components(name, vec![0.0, 6.0], vec![1.0, 8.0]);
        trace.visible = visible;
        trace
    };
    let mut simulation = SimulationState::default();
    simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Ac, "AC").with_waveforms(vec![
            output("V(out)", "V", true),
            output("gain", "1", true),
            output("power", "W", true),
            output("I(R1)", "A", false),
        ]),
    );
    let run = &simulation.retained.runs[0];
    let analysis = AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0]);
    let ticks = std::collections::HashMap::from([(
        SourceWaveformPresentationKey::new(analysis, "I(R1)"),
        true,
    )]);
    let drawn = |linear_magnitude| {
        let models = build_shown_models(
            &simulation,
            &mut DerivedSeries::default(),
            &Tokens::default(),
            rspice_results_ui::waves::ProjectionOptions {
                phase_continuous: false,
                complex_display: ComplexNumberDisplay::MagnitudePhaseDegrees,
                ac: rspice_results_ui::waves::AcDisplay {
                    linear_magnitude,
                    linear_frequency: false,
                },
                selection: None,
                hidden_family_traces: &Default::default(),
                waveform_visibility: &ticks,
                signals: None,
            },
        );
        models[0]
            .traces
            .iter()
            .map(|trace| {
                let y = trace.y.read_whole().unwrap().to_vec();
                (trace.source_waveform_name.clone(), y)
            })
            .collect::<Vec<_>>()
    };
    let read = |values: [[f64; 2]; 4]| {
        ["V(out)", "gain", "power", "I(R1)"]
            .into_iter()
            .zip(values)
            .map(|(name, y)| (name.to_owned(), y.to_vec()))
            .collect::<Vec<_>>()
    };
    let (level, value) = ([0.0, 20.0], [1.0, 10.0]);
    assert_eq!(drawn(false), read([level, level, value, level]));
    assert_eq!(drawn(true), read([value; 4]));
}

/// The retired radians index reads back as magnitude and phase; the phase
/// pane then follows the angle unit under Units.
#[test]
fn the_retired_radians_index_reads_back_as_magnitude_and_phase() {
    assert_eq!(
        ComplexNumberDisplay::from_index(2),
        Ok(ComplexNumberDisplay::MagnitudePhaseDegrees)
    );
}

#[test]
fn cursor_copy_uses_explicit_scientific_si_policy() {
    let mut state = ResultsTestHost::default();
    state.model.simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Noise, "Noise").with_waveforms(vec![
            RetainedTrace::new("onoise", vec![1.0, 10.0], vec![2.0e-18, 4.0e-18], "#fff"),
        ]),
    );
    state.results.results.session.cursor_strip = Some(0);
    state.results.results.session.cursors.a = Some(10.0);
    state
        .model
        .preferences
        .set_choice(ChoicePreference::CopiedValueFormat, 1)
        .unwrap();

    let copied = copy_cursor_text(&mut state.results_parts()).expect("active cursor has copy data");

    assert!(copied.contains("A f = 1.00000000000000000e1 Hz"));
    // 4e-18 V²/Hz at the cursor → 2 nV/√Hz through the amplitude-density
    // projection the pane displays.
    assert!(copied.contains("onoise = 2."));
    assert!(copied.contains("e0 nV/√Hz"));
}

/// The bar's inline readout stands in for the box on the plot: it is silent
/// while the box, drawn, shows the same three numbers.
#[test]
fn inline_readout_speaks_only_while_the_box_is_away() {
    let t = Tokens::default();
    let mut state = ResultsTestHost::default();
    let run = state.model.simulation.start_run();
    run.lifecycle = rspice_results::run::SimulationRunLifecycle::Completed;
    run.add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
            RetainedTrace::new("V(out)", vec![0.0, 1.0e-3], vec![0.0, 1.0], "#fff"),
        ]),
    );
    state.results.results.session.cursor_strip = Some(0);
    if !state.results.results.session.cursor_tool.is_armed() {
        state.results.results.session.toggle_cursor_tool();
    }
    state.results.results.session.cursors.a = Some(0.0);
    state.results.results.session.cursors.b = Some(1.0e-3);

    let ctx = lanes::theme_context();
    state.quick_frame();
    cursors::whole_frame(&ctx, &mut state.results_parts(), Vec::new());
    assert_eq!(
        inline_cursor_readout(&mut state.results_parts(), &t),
        None,
        "the box says it"
    );

    let session = &mut state.results.results.session;
    let document = rspice_results_ui::waves::cursor_box::document_drawn(session);
    session.cursor_box.set_open(document, false);
    cursors::whole_frame(&ctx, &mut state.results_parts(), Vec::new());
    let readout = inline_cursor_readout(&mut state.results_parts(), &t)
        .expect("the bar reads the cursors while the box is closed");
    assert!(readout.starts_with("A "), "{readout}");
    assert!(readout.contains(" · B "), "{readout}");
    assert!(readout.contains(" \u{0394} "), "{readout}");

    // Cursor B unplaced: report A alone rather than an empty delta.
    state.results.results.session.cursors.b = None;
    let single = inline_cursor_readout(&mut state.results_parts(), &t)
        .expect("cursor A alone still reads out");
    assert!(!single.contains('\u{0394}'), "{single}");
}

/// The QA scenario: a four-analysis run whose noise strip is not index 0,
/// viewed through the Noise sheet. The inline readout must find the strip its
/// cursor was placed on through the viewer-scoped model cache.
#[test]
fn inline_readout_finds_a_noise_strip_behind_earlier_analyses() {
    let t = Tokens::default();
    let mut state = ResultsTestHost::default();
    let run = state.model.simulation.start_run();
    run.add_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
            RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![0.0, 1.0], "#fff"),
        ]),
    );
    run.add_analysis(AnalysisResult::new(2, AnalysisType::DcOp, "OP"));
    run.add_analysis(
        AnalysisResult::new(3, AnalysisType::Ac, "AC").with_waveforms(vec![RetainedTrace::new(
            "V(in)",
            vec![1.0, 10.0],
            vec![1.0, 0.5],
            "#0af",
        )]),
    );
    run.add_analysis(
        AnalysisResult::new(4, AnalysisType::Noise, "Noise").with_waveforms(vec![
            RetainedTrace::new("onoise", vec![1.0e3, 1.0e4], vec![1.0e-18, 4.0e-18], "#f80"),
        ]),
    );
    state.results.results.session.viewer = super::super::ResultViewer::NoiseContrib;
    if !state.results.results.session.cursor_tool.is_armed() {
        state.results.results.session.toggle_cursor_tool();
    }
    state.results.results.session.cursor_strip = Some(3);
    state.results.results.session.cursors.a = Some(1.0e3);
    state.results.results.session.cursors.b = Some(1.0e4);

    let readout = inline_cursor_readout(&mut state.results_parts(), &t)
        .expect("the noise strip at index 3 owns the cursor readout");
    assert!(readout.contains('\u{0394}'), "{readout}");
}

#[test]
fn bode_models_include_pac_pxf_and_stb() {
    let mut state = ResultsTestHost::default();
    let run = state.model.simulation.start_run();
    for (id, analysis_type, signal) in [
        (1, AnalysisType::Pac, "V(pac)"),
        (2, AnalysisType::Pxf, "H(pxf)"),
    ] {
        run.add_analysis(
            AnalysisResult::new(id, analysis_type, analysis_type.short_label()).with_waveforms(
                vec![
                    RetainedTrace::new(
                        format!("|{signal}|"),
                        vec![1.0, 10.0],
                        vec![10.0, 1.0],
                        "#0af",
                    ),
                    RetainedTrace::new(
                        format!("phase({signal})"),
                        vec![1.0, 10.0],
                        vec![-90.0, -135.0],
                        "#fa0",
                    ),
                ],
            ),
        );
    }
    run.add_analysis(
        AnalysisResult::new(3, AnalysisType::Stb, "STB").with_waveforms(vec![
            RetainedTrace::new("Loop Gain", vec![1.0, 10.0], vec![40.0, 0.0], "#0af")
                .with_unit("dB"),
            RetainedTrace::new("Loop Phase", vec![1.0, 10.0], vec![-90.0, -135.0], "#fa0")
                .with_unit("°"),
            RetainedTrace::new("|Nyquist L(jw)|", vec![1.0, 10.0], vec![1.0, 0.5], "#fff"),
        ]),
    );
    state.results.results.session.viewer = super::super::ResultViewer::Bode;
    let presentation = state.model.preferences.result_presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        &mut state.results.results,
        presentation.complex_number_display(),
        &Tokens::default(),
    );

    assert_eq!(
        models
            .iter()
            .map(StripModel::analysis_type)
            .collect::<Vec<_>>(),
        vec![AnalysisType::Pac, AnalysisType::Pxf, AnalysisType::Stb]
    );
    let stb = models.last().expect("STB model");
    assert!(stb.traces.iter().any(|trace| {
        trace.source_waveform_name == "Loop Gain" && trace.kind == TraceKind::Value
    }));
    assert!(
        stb.traces
            .iter()
            .all(|trace| { trace.source_waveform_name != "|Nyquist L(jw)|" })
    );
}

#[test]
fn waves_models_include_pss_and_envelope_complex_data() {
    let mut state = ResultsTestHost::default();
    let run = state.model.simulation.start_run();
    run.add_analysis(
        AnalysisResult::new(1, AnalysisType::Pss, "PSS").with_waveforms(vec![RetainedTrace::new(
            "V(pss)",
            vec![0.0, 1.0],
            vec![0.0, 1.0],
            "#0af",
        )]),
    );
    run.add_analysis(
        AnalysisResult::new(2, AnalysisType::Envelope, "ENV").with_waveforms(vec![
            RetainedTrace::new("|V(env)|", vec![0.0, 1.0], vec![1.0, 2.0], "#fa0")
                .with_complex_components("V(env)", vec![1.0, 0.0], vec![0.0, 2.0]),
            RetainedTrace::new("phase(V(env))", vec![0.0, 1.0], vec![0.0, 90.0], "#fff")
                .with_unit("°"),
        ]),
    );

    state.results.results.session.viewer = super::super::ResultViewer::Waves;
    let presentation = state.model.preferences.result_presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        &mut state.results.results,
        presentation.complex_number_display(),
        &Tokens::default(),
    );

    assert_eq!(
        models
            .iter()
            .map(StripModel::analysis_type)
            .collect::<Vec<_>>(),
        vec![AnalysisType::Pss, AnalysisType::Envelope]
    );
    let envelope = &models[1];
    assert!(envelope.traces.iter().any(|trace| {
        trace.source_waveform_name == "phase(V(env))" && trace.kind == TraceKind::PhaseDeg
    }));
}

#[test]
fn disto_frequency_curves_preserve_raw_values_and_units() {
    let mut state = ResultsTestHost::default();
    state.model.simulation.start_run().add_analysis(
        AnalysisResult::new(1, AnalysisType::Disto, "DISTO").with_waveforms(vec![
            RetainedTrace::new(
                "V(out) HD3(dBc)",
                vec![1.0e3, 1.0e4],
                vec![-80.0, -60.0],
                "#0af",
            )
            .with_unit("dBc"),
        ]),
    );
    state.results.results.session.viewer = super::super::ResultViewer::Bode;
    let presentation = state.model.preferences.result_presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        &mut state.results.results,
        presentation.complex_number_display(),
        &Tokens::default(),
    );

    assert_eq!(models.len(), 1);
    assert_eq!(models[0].x_scale, XScale::Log10);
    assert!(models[0].traces[0].kind == TraceKind::Value);
    assert_eq!(models[0].traces[0].unit.as_deref(), Some("dBc"));
    assert_eq!(
        models[0].traces[0].y.read_whole().unwrap().as_ref(),
        &[-80.0, -60.0]
    );
}

/// With the overlay set to two, the third run of a plan draws the two runs
/// before it behind it, at an overlay's weight, and a run of another plan
/// is not among them; set to none, it draws itself alone.
#[test]
fn overlaying_two_previous_runs_draws_the_two_before_the_shown_one() {
    use crate::workbench::documents::result_document::ResultsTestHost;
    use crate::workbench::documents::result_document::test_fixtures::{
        completed_prepared_run, digest,
    };
    use crate::workbench::results::commands::ResultsCommand;

    let plan = crate::product::SimulationPlanId::new();
    let other = crate::product::SimulationPlanId::new();
    let run = |id: u64, plan| {
        let mut run =
            completed_prepared_run(plan, crate::product::ObjectRevision::INITIAL, digest(0x40));
        run.id = id;
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
                RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![0.0, id as f64], "#ffffff"),
            ]),
        );
        run
    };
    let mut host = ResultsTestHost::default();
    // Newest first, as the history lists them.
    host.model.simulation.retained.runs = vec![
        run(4, plan),
        run(3, other),
        run(2, plan),
        run(1, plan),
        run(0, plan),
    ]
    .into();
    assert!(host.model.simulation.select_run(0));
    let overlaid = |host: &ResultsTestHost| {
        let models = build_models(
            &host.model.simulation,
            &mut DerivedSeries::default(),
            &Tokens::default(),
            false,
            ComplexNumberDisplay::MagnitudePhaseDegrees,
            Default::default(),
            None,
            &Default::default(),
        );
        let mut ends: Vec<(f64, bool)> = models[0]
            .traces
            .iter()
            .map(|trace| (trace.y.read_whole().unwrap()[1], trace.overlay))
            .collect();
        ends.sort_by(|a, b| b.0.total_cmp(&a.0));
        ends
    };

    host.run_command(ResultsCommand::OverlayPrevious(2));
    assert_eq!(
        overlaid(&host),
        [(4.0, false), (2.0, true), (1.0, true)],
        "the shown run at full weight, the two before it of its plan thinner"
    );
    host.run_command(ResultsCommand::OverlayPrevious(0));
    assert_eq!(overlaid(&host), [(4.0, false)]);
}
