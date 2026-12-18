//! DC retention, projection and authenticated project-history integration.

use super::test_execution::dc_history::{evidence, history, nested_config, retain, solve};
use crate::simulation::SimulationResult;
use rspice_simulation_contract::config::DcSweepConfig;

fn stored(
    analysis: crate::state::AnalysisResult,
) -> crate::io::project_io::ProjectSimulationResults {
    crate::io::capture_simulation_results(&history(analysis))
}

#[test]
fn dc_project_round_trip_preserves_coordinates_units_selection_and_immutable_ownership() {
    use crate::io::project_io::ProjectSimulationResults;
    let result = solve(nested_config());
    let SimulationResult::DcSweep {
        evidence: Some(original),
        ..
    } = &result
    else {
        unreachable!()
    };
    let original = original.clone();
    let analysis = retain(result);
    assert!(std::sync::Arc::ptr_eq(&original, evidence(&analysis)));
    let digest = analysis.result_data_digest();
    let snapshot = stored(analysis);
    snapshot.validate().unwrap();
    assert_eq!(
        snapshot.schema_version,
        crate::io::project_io::ProjectSimulationResults::default().schema_version
    );
    let serialized = serde_json::to_value(&snapshot).unwrap();
    let restored: ProjectSimulationResults = serde_json::from_value(serialized.clone()).unwrap();
    let mut state = crate::state::SimulationState::default();
    crate::io::restore_simulation_results(restored, &mut state).unwrap();
    let analysis = &state.retained.runs[0].analyses[0];
    assert_eq!(evidence(analysis), &original);
    assert_eq!(analysis.result_data_digest(), digest);
    assert_eq!(analysis.waveforms.len(), 12);

    for (path, value) in [
        ("/source", serde_json::json!("V9")),
        ("/direction", serde_json::json!("descending")),
        ("/family/axes/0/values/0", serde_json::json!(1.01e-7)),
        ("/quantities/0/name", serde_json::json!("DIFFERENT")),
        (
            "/selection",
            serde_json::json!({"kind":"saved","curves":[]}),
        ),
    ] {
        let mut corrupt = serialized.clone();
        *corrupt
            .pointer_mut(&format!("/runs/0/analyses/0/result_payload/evidence{path}"))
            .unwrap() = value;
        let corrupt: ProjectSimulationResults = serde_json::from_value(corrupt).unwrap();
        assert!(
            corrupt.validate().is_err(),
            "altered DC evidence accepted: {path}"
        );
    }
}

#[test]
fn filtered_dc_curves_and_derived_aliases_keep_exact_projection_evidence() {
    use crate::simulation::output_contract::retain_plan_saved_outputs;
    use rspice_simulation::output_contract::PreparedSavedOutput;
    use rspice_simulation_contract::analysis_spec::AnalysisSpec;
    use rspice_simulation_contract::saved_output::SavedOutput;
    use rspice_simulation_contract::saved_output::SavedOutputCompatibility;
    let result = solve(DcSweepConfig {
        source: "V1".to_owned(),
        start: 0.0,
        stop: 1.0,
        step: 0.5,
        ..Default::default()
    });
    let mut analysis = retain(result);
    let original = evidence(&analysis).clone();
    let source_samples = analysis
        .waveforms
        .iter()
        .find(|w| w.name == "V(IN)")
        .unwrap()
        .y
        .clone();
    let spec = AnalysisSpec::DcSweep {
        source_name: "V1".to_owned(),
        start: 0.0,
        stop: 1.0,
        step: 0.5,
        outer: Vec::new(),
        hysteresis: false,
        modes: Default::default(),
    };
    let output = SavedOutput::new(
        "Input alias",
        "V(IN)",
        SavedOutputCompatibility::AllCompatibleAnalyses,
    )
    .unwrap();
    let contract = PreparedSavedOutput::prepare(
        &output,
        rspice_vocabulary::product::AnalysisInstanceId::new(),
        &spec,
    )
    .unwrap()
    .unwrap();
    retain_plan_saved_outputs(&mut analysis, &[contract]);
    assert_eq!(analysis.waveforms.len(), 1);
    assert_eq!(analysis.waveforms[0].name, "Input alias");
    assert!(rspice_results::waveform::WaveformValues::ptr_eq(
        &source_samples,
        &analysis.waveforms[0].y
    ));
    assert!(
        matches!(&evidence(&analysis).selection, rspice_results::dc_sweep::DcCurveSelection::Saved(curves) if curves.is_empty())
    );
    assert!(matches!(
        original.selection,
        rspice_results::dc_sweep::DcCurveSelection::All
    ));
    analysis.validate_retained_evidence().unwrap();
    stored(analysis).validate().unwrap();
}

/// A `.dc` card over three sources runs through the app's own run: one
/// member for each pair of outer values, the second source varying fastest,
/// each labelled with both outer values as LTspice orders them, and each
/// member's curve the engine's flat table for the card, point for point.
#[test]
fn a_three_source_dc_card_runs_in_the_app_as_the_engine_tables_it() {
    const DECK: &str = "Three sources\nV1 in 0 0\nV2 b 0 0\nV3 c 0 0\nR1 in out 1k\n\
                        R2 b out 2k\nR3 c out 3k\nR4 out 0 4k\n\
                        .dc V1 0 1 0.5 V2 0 2 1 V3 0 1 1\n.end\n";
    let run = super::test_execution::run_manual_batch(DECK);
    let analysis = &run.analyses[0];
    assert!(analysis.success, "{:?}", analysis.error_message);
    analysis.validate_retained_evidence().unwrap();
    assert_eq!(evidence(analysis).member_count(), 6);

    let netlist = rspice_core::Netlist::parse(DECK).expect("the deck parses");
    let outer = |source: &str, stop: f64| rspice_core::netlist::DcSecondSweep {
        source: source.to_owned(),
        start: 0.0,
        stop,
        step: 1.0,
        mode: rspice_core::netlist::DcSweepMode::Linear,
    };
    let table = rspice_core::engine::Engine::new(rspice_core::SimulationConfig::default())
        .run_nested_dc_sweep_spec_with_report_and_abort(
            &netlist,
            "V1",
            &rspice_core::netlist::DcSweepSpec::linear(0.0, 1.0, 0.5),
            &[outer("V2", 2.0), outer("V3", 1.0)],
            &rspice_core::abort_signal::NoAbort,
        )
        .expect("the engine runs the card");
    assert_eq!(table.len(), 18);
    let out = table[0]
        .result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("the engine solves out");
    for member in 0..6 {
        let name = format!(
            "V(OUT) [V2={}, V3={}; point {}]",
            member % 3,
            member / 3,
            member + 1
        );
        let trace = analysis
            .waveforms
            .iter()
            .find(|trace| trace.name == name)
            .unwrap_or_else(|| panic!("the run keeps {name}"));
        let points = &table[member * 3..member * 3 + 3];
        assert_eq!(
            trace.x.read_whole().unwrap().as_ref(),
            points
                .iter()
                .map(|point| point.sweep_value)
                .collect::<Vec<_>>()
                .as_slice()
        );
        assert_eq!(
            trace.y.read_whole().unwrap().as_ref(),
            points
                .iter()
                .map(|point| point.result.node_voltages[out])
                .collect::<Vec<_>>()
                .as_slice(),
            "{name}"
        );
    }
}

/// An outer list may step one value twice. Each member's measurement still
/// gets a name of its own, the member's point included as its curves carry
/// it, so the sweep runs rather than failing on a repeated name.
#[test]
fn a_repeated_outer_list_value_names_each_members_measurement_apart() {
    const DECK: &str = "Repeated outer value\nV1 in 0 0\nV2 b 0 0\nR1 in out 1k\n\
                        R2 b out 1k\nR3 out 0 1k\n.meas dc vmax max V(out)\n\
                        .dc V1 0 1 0.5 V2 LIST 2 -1 2\n.end\n";
    let run = super::test_execution::run_manual_batch(DECK);
    let analysis = &run.analyses[0];
    assert!(analysis.success, "{:?}", analysis.error_message);
    let measured = analysis
        .measurements
        .iter()
        .map(|measurement| (measurement.name.as_str(), measurement.value))
        .collect::<Vec<_>>();
    // V(out) is (V1 + V2) / 3, largest at V1 = 1.
    let expected = [
        ("VMAX [V2=2; point 1]", 1.0),
        ("VMAX [V2=-1; point 2]", 0.0),
        ("VMAX [V2=2; point 3]", 1.0),
    ];
    assert_eq!(measured.len(), expected.len(), "{measured:?}");
    for ((name, value), (expected_name, expected_value)) in measured.iter().zip(expected) {
        assert_eq!(*name, expected_name);
        let value = value.expect("each member measures its maximum");
        assert!((value - expected_value).abs() < 1e-12, "{name}: {value}");
    }
}
