//! Spot-frequency tests publish one-point noise, stability, and distortion results.

use super::*;
use crate::runner::worker_contract::{WorkerAnalysisSpec, round_trip_response_for_test};
use rspice_simulation_contract::config::FrequencySweep;
use rspice_simulation_contract::config::{
    NoiseContributionDetail, NoiseIntegrationMode, NoiseSweepType,
};

#[test]
fn single_frequency_noise_stb_and_disto_execute_and_publish_one_point() {
    let run = |spec: AnalysisSpec, circuit: &str| {
        let request = WorkerAnalysisSpec::from(&spec);
        let result = run_spec_request(
            &EngineBridge::new(),
            AnalysisSpec::from(request),
            SpecExecutionOptions::default(),
            circuit,
            None,
            &ResolvedExecutionDependencies::default(),
            &rspice_core::NoAbort,
        )
        .unwrap();
        round_trip_response_for_test(result)
    };
    for (sweep, noise_sweep) in [
        (FrequencySweep::Linear, NoiseSweepType::Linear),
        (FrequencySweep::Decade, NoiseSweepType::Decade),
        (FrequencySweep::Octave, NoiseSweepType::Octave),
    ] {
        let noise = run(
            AnalysisSpec::Noise {
                output_node: "out".into(),
                reference_node: "0".into(),
                input_source: "VIN".into(),
                start_freq: 1000.0,
                stop_freq: 1000.0,
                points_per_decade: 1,
                sweep: noise_sweep,
                explicit_frequencies: None,
                data_table_name: None,
                parameter_columns: Vec::new(),
                contribution_detail: NoiseContributionDetail::Top50,
                integration_mode: NoiseIntegrationMode::Enabled,
                temperature: 300.0,
            },
            "spot noise\nVIN in 0 DC 0 AC 1\nR1 in out 1k\nR2 out 0 1k\n.end\n",
        );
        let SimulationResult::Noise {
            frequencies,
            output_noise,
            input_noise,
            summary: Some(summary),
            ..
        } = noise
        else {
            panic!("expected noise result");
        };
        assert_eq!(frequencies, [1000.0]);
        assert!(summary.rows.is_empty());
        assert_eq!((summary.total_rms, summary.input_rms), (None, None));
        let expected = 4.0 * rspice_core::constants::K_BOLTZMANN * 300.0 * 500.0;
        assert!((output_noise[0] / expected - 1.0).abs() < 1e-9);
        assert!((input_noise.unwrap()[0] / (expected * 4.0) - 1.0).abs() < 1e-9);

        let stability = run(
            AnalysisSpec::Stb {
                probe_node: "VPROBE".into(),
                start_freq: 1000.0,
                stop_freq: 1000.0,
                points_per_decade: 1,
                sweep,
                compute_nyquist: true,
                probe_pair: None,
            },
            "spot stability\nE1 EO 0 CTRL 0 -1000\nVPROBE EO X 0\nR1 X CTRL 1k\nC1 CTRL 0 159.154943091895n\n.end\n",
        );
        let SimulationResult::Stb { response, .. } = stability else {
            panic!("expected stability result");
        };
        let frequencies: Vec<_> = response.bode_points.iter().map(|p| p.frequency).collect();
        let waveforms = SimulationResult::stb_waveforms(&response).unwrap();
        assert_eq!(frequencies, [1000.0]);
        let expected_gain = 20.0 * (1000.0_f64 / 2.0_f64.sqrt()).log10();
        assert!(
            (waveforms["Loop Gain"].y_values.in_memory().unwrap()[0] - expected_gain).abs() < 1e-6
        );
        assert_eq!(
            waveforms[crate::results::STB_NYQUIST_CONTOUR_WAVEFORM]
                .y_values
                .len(),
            1
        );

        let distortion = run(
            AnalysisSpec::Disto {
                start_freq: 1000.0,
                stop_freq: 1000.0,
                points_per_unit: 1,
                sweep,
                f2_over_f1: None,
            },
            "spot distortion\nVIN in 0 DISTOF1 1 0\nR1 in out 1k\nR2 out 0 1k\n.end\n",
        );
        let SimulationResult::Ac {
            frequencies,
            waveforms,
            ..
        } = distortion
        else {
            panic!("expected distortion result");
        };
        assert_eq!(frequencies, [1000.0]);
        let f1 = waveforms
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("V(out) F1"))
            .unwrap()
            .1;
        let thd = waveforms
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("V(out) THD"))
            .unwrap()
            .1;
        assert!((f1.y_values.in_memory().unwrap()[0] - 0.5).abs() < 1e-12);
        assert_eq!(thd.y_values, vec![0.0]);
    }
}

/// A quantity that has a product and no F1 response keeps the product in its
/// own unit beside a ratio that reads as a gap.
#[test]
fn disto_keeps_the_product_of_a_quantity_without_a_first_order_response() {
    let result = run_spec_request(
        &EngineBridge::new(),
        AnalysisSpec::Disto {
            start_freq: 1000.0,
            stop_freq: 1000.0,
            points_per_unit: 1,
            sweep: FrequencySweep::Linear,
            f2_over_f1: None,
        },
        SpecExecutionOptions::default(),
        "squarer\nV1 in 0 DISTOF1 1 0\nB1 sq 0 V=V(in)*V(in)\nR1 sq 0 1k\n.end\n",
        None,
        &ResolvedExecutionDependencies::default(),
        &rspice_core::NoAbort,
    )
    .expect("a gap in one quantity does not end the analysis");
    let SimulationResult::Ac { waveforms, .. } = round_trip_response_for_test(result) else {
        panic!("expected a frequency-domain result");
    };
    let wave = |name: &str| {
        waveforms
            .values()
            .find(|wave| wave.name.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("no {name} in {:?}", waveforms.keys()))
    };
    assert!(wave("V(sq) 2f1/F1").y_values.sample(0).unwrap().is_nan());
    assert!(wave("V(sq) THD").y_values.sample(0).unwrap().is_nan());
    let product = wave("V(sq) 2f1");
    assert_eq!(product.y_unit, "V");
    assert!(product.y_values.sample(0).unwrap().is_finite());
    assert!(
        !waveforms
            .keys()
            .any(|name| name.eq_ignore_ascii_case("V(in) 2f1"))
    );
}
