//! Behavior tests for the shared typed result document.

use num_complex::Complex64;

mod ac_match;
mod dc_match;
mod distortion;
mod json_admission;
mod json_precision;
mod monte_carlo;
mod pac;
mod pxf;
mod qpac;
mod resource_counts;
mod sensitivity;
mod stability_curve;
mod transient_rows;

use super::payload::{DigitalBusSourceTag, DigitalEventBus};
use super::*;
use crate::abort_signal::{CountingAbort, ImmediateAbort, NoAbort};
use crate::analysis::ac::AcResult;
use crate::analysis::acmatch::{AcMatchContributor, AcMatchPoint, AcMatchResult};
use crate::analysis::dcmatch::{DcMatchContributor, DcMatchResult, DcMatchScope};
use crate::analysis::distortion::{
    DistortionAnalysisResult, DistortionPointResult, DistortionProduct, DistortionProductResult,
};
use crate::analysis::fourier::{FourierResult, HarmonicComponent};
use crate::analysis::harmonic_balance::{
    HbConfig, HbReactiveKind, HbReactiveSpectrum, HbResult, SpectralBranchCurrent, SpectralVoltage,
};
use crate::analysis::monte_carlo::{MonteCarloResult, MonteCarloSampling, VariableStatistics};
use crate::analysis::noise::{
    NoiseContribution, NoiseResult, NoiseSourceIdentity, NoiseSourceType,
    PortNoiseCorrelationResult,
};
use crate::analysis::pnoise::{NoiseContributor, PhaseNoisePoint, PnoiseResult};
use crate::analysis::pole_zero::{PoleZeroResult, RootSetEvidence, SpectrumCertificate};
use crate::analysis::pss::{PeriodicWaveform, PssResult};
use crate::analysis::s_param::{Port, SMatrix, SParameterResult};
use crate::analysis::sensitivity::{ElementType, Sensitivity, SensitivityResult};
use crate::analysis::stb::{BodePoint, NyquistPoint, StabilityMargins, StbResult};
use crate::analysis::transfer::TransferFunctionResult;
use crate::circuit::{DeviceOpEntry, DeviceOpReport, OpLabel};
use crate::engine::{Engine, PeriodicNoiseResult, SimulationConfig};
use crate::engine::{TransientDeviceOpTrace, TransientResult, TransientStoreTrace};
use crate::execution::plan::AnalysisKind;
use crate::netlist::Netlist;
use crate::solver::SimulationResult;

//=============================================================================
// Fixtures
//=============================================================================

fn instance(kind: AnalysisKind) -> AnalysisInstanceId {
    AnalysisInstanceId::new(kind, 0)
}

fn coordinate() -> ResultCoordinate {
    let netlist = Netlist::parse(
        "Stepped deck\n\
         .param rload=1k\n\
         R1 in out {rload}\n\
         V1 in 0 DC 1\n\
         .step param rload 1k 3k 1k\n\
         .op\n\
         .end\n",
    )
    .expect("stepped deck parses");
    let limits = crate::resource::ResourceLimits::default();
    let plan = crate::execution::DeckPlan::from_netlist(&netlist, &limits).expect("plan builds");
    let coordinates = plan
        .coordinates_with_abort(&limits, &NoAbort)
        .expect("coordinates materialize");
    ResultCoordinate::from_run_coordinate(coordinates.first().expect("at least one coordinate"))
}

fn operating_point_result() -> SimulationResult {
    let mut result = SimulationResult::new(2, 1);
    result.node_names = vec!["0".to_owned(), "in".to_owned(), "out".to_owned()];
    result.node_voltages = vec![0.0, 1.0, 0.5];
    result.branch_names = vec!["v1".to_owned()];
    result.branch_currents = vec![-0.5e-3];
    result.dc_observables = vec![("I(R1)".to_owned(), 0.5e-3)];
    result
}

fn device_report() -> DeviceOpReport {
    DeviceOpReport {
        entries: vec![DeviceOpEntry::new(
            "M1".to_owned(),
            OpLabel::MOSFET,
            Some(OpLabel::SATURATION),
            vec![(OpLabel::GM, 1.5e-3)],
        )],
    }
}

fn ac_points() -> Vec<AcResult> {
    vec![
        AcResult {
            frequency: 1.0e3,
            node_names: vec!["out".to_owned()],
            branch_names: vec!["v1".to_owned()],
            voltages: vec![Complex64::new(1.0, -0.5)],
            currents: vec![Complex64::new(-1.0e-3, 2.0e-4)],
        },
        AcResult {
            frequency: 1.0e4,
            node_names: vec!["out".to_owned()],
            branch_names: vec!["v1".to_owned()],
            voltages: vec![Complex64::new(0.25, -0.75)],
            currents: vec![Complex64::new(-2.0e-3, 5.0e-4)],
        },
    ]
}

fn transient_result() -> TransientResult {
    TransientResult {
        instance_unknowns: Vec::new(),
        potential_units: Vec::new(),
        voltage_impulses: None,
        current_impulses: None,
        time: vec![0.0, 1.0e-6, 2.0e-6],
        step_sizes: vec![0.0, 1.0e-6, 1.0e-6],
        // The second node is deliberately unretained so the document has to
        // represent a whole missing series without inventing zeros.
        voltages: vec![vec![0.0, 0.5, 1.0], Vec::new()],
        branch_currents: vec![vec![0.0, -1.0e-3, -2.0e-3]],
        num_nodes: 2,
        node_names: vec!["out".to_owned(), "mid".to_owned()],
        branch_names: vec!["v1".to_owned()],
        digital_traces: Vec::new(),
        digital_buses: Vec::new(),
        real_traces: Vec::new(),
        hdl_sources: Vec::new(),
        event_only_nodes: Vec::new(),
        unsaved_device_ops: Vec::new(),
        device_op_traces: vec![TransientDeviceOpTrace {
            device_name: "M1".to_owned(),
            parameter: "gm".to_owned(),
            values: vec![1.0e-3, 1.1e-3, 1.2e-3],
        }],
        store_traces: vec![TransientStoreTrace {
            name: "YMEMRISTOR!MR1:R".to_owned(),
            values: vec![100.0, 110.0, 120.0],
        }],
        steady_state: None,
        energy: None,
        wave_files: Vec::new(),
        fft_results: Vec::new(),
    }
}

#[test]
fn current_impulse_document_preserves_charge_availability() {
    let mut result = transient_result();
    let document = |result: &TransientResult| {
        AnalysisResultDocument::from_transient(
            instance(AnalysisKind::Tran),
            result,
            None,
            Vec::new(),
        )
        .unwrap()
        .build()
        .unwrap()
    };
    let unavailable = document(&result);
    let base_count = unavailable.total_value_count();
    result.current_impulses = Some(vec![crate::CurrentImpulseTrace {
        derivatives: Vec::new(),
        owner: crate::CurrentImpulseOwner::Branch {
            branch_name: "v1".into(),
        },
        complete: false,
        points: vec![
            crate::CurrentImpulsePoint {
                time: 0.0,
                charge_coulombs: -1.25e-12,
            },
            crate::CurrentImpulsePoint {
                time: 1.23456789e-6,
                charge_coulombs: f64::from_bits(1),
            },
        ],
    }]);
    let recorded = document(&result);
    assert_eq!(recorded.total_value_count(), base_count + 6);
    let json = recorded.to_json().unwrap();
    assert_eq!(AnalysisResultDocument::from_json(&json).unwrap(), recorded);
    assert!(json.contains("chargeCoulombs"));
    assert!(!json.contains("Infinity"));
    result.current_impulses = Some(Vec::new());
    let empty = document(&result);
    assert_ne!(empty, unavailable);
    assert_eq!(
        AnalysisResultDocument::from_json(&empty.to_json().unwrap()).unwrap(),
        empty
    );
    let mut malformed = recorded.clone();
    let ResultPayload::Tran(payload) = &mut malformed.payload else {
        panic!("transient")
    };
    payload.current_impulses.as_mut().unwrap()[0].points[1].time = 3.0e-6;
    assert!(malformed.to_json().is_err());
}

/// A document names the code that ran it, and reads back with it; one
/// written before the run recorded anything carries no record.
#[test]
fn a_document_round_trips_the_code_that_ran_it() {
    use crate::backends::{AnalogBackend, DigitalBackend, ExecutionBackends};
    let builder = || {
        AnalysisResultDocument::from_transient(
            instance(AnalysisKind::Tran),
            &transient_result(),
            None,
            Vec::new(),
        )
        .unwrap()
    };
    let unrecorded = builder().build().unwrap();
    assert_eq!(unrecorded.backends(), None);
    assert!(!unrecorded.to_json().unwrap().contains("backends"));
    let backends = ExecutionBackends {
        analog: vec![AnalogBackend::Interpreter, AnalogBackend::GeneratedModel],
        digital: vec![DigitalBackend::VerilogHost],
        generated_models: vec!["juncap200".into()],
    };
    let recorded = builder().backends(backends.clone()).build().unwrap();
    assert_eq!(recorded.backends(), Some(&backends));
    let json = recorded.to_json().unwrap();
    assert!(json.contains("\"generatedModels\""), "{json}");
    assert!(json.contains("\"verilog-host\""), "{json}");
    let restored = AnalysisResultDocument::from_json(&json).unwrap();
    assert_eq!(restored, recorded);
    assert_eq!(restored.backends(), Some(&backends));
}

#[test]
fn current_impulse_document_round_trips_device_lead_owners() {
    let mut result = transient_result();
    result.current_impulses = Some(vec![
        crate::CurrentImpulseTrace {
            derivatives: Vec::new(),
            owner: crate::CurrentImpulseOwner::Branch {
                branch_name: "v1".into(),
            },
            complete: true,
            points: vec![],
        },
        crate::CurrentImpulseTrace {
            derivatives: Vec::new(),
            owner: crate::CurrentImpulseOwner::DeviceLead {
                device_name: "Q1".into(),
                parameter: "ic".into(),
            },
            complete: true,
            points: vec![],
        },
    ]);
    let document = AnalysisResultDocument::from_transient(
        instance(AnalysisKind::Tran),
        &result,
        None,
        Vec::new(),
    )
    .unwrap()
    .build()
    .unwrap();
    let json = document.to_json().unwrap();
    assert_eq!(AnalysisResultDocument::from_json(&json).unwrap(), document);
    // No finite device-current channel is needed to preserve a lead owner.
    let mut wire: serde_json::Value = serde_json::from_str(&json).unwrap();
    wire["payload"]["currentImpulses"][1]["branchName"] = "v1".into();
    assert!(AnalysisResultDocument::from_json(&wire.to_string()).is_err());
}

#[test]
fn current_impulse_derivative_document_counts_all_terms() {
    let mut result = transient_result();
    result.current_impulses = Some(vec![crate::CurrentImpulseTrace {
        owner: crate::CurrentImpulseOwner::Branch {
            branch_name: "v1".into(),
        },
        complete: true,
        points: vec![],
        derivatives: vec![crate::CurrentImpulseDerivative {
            time: 1e-6,
            order: 1,
            coefficient: -1e-21,
        }],
    }]);
    let document =
        AnalysisResultDocument::from_transient(instance(AnalysisKind::Tran), &result, None, vec![])
            .unwrap()
            .build()
            .unwrap();
    let json = document.to_json().unwrap();
    assert_eq!(AnalysisResultDocument::from_json(&json).unwrap(), document);
    let count = document.total_value_count();
    let mut wire: serde_json::Value = serde_json::from_str(&json).unwrap();
    wire["payload"]["currentImpulses"][0]
        .as_object_mut()
        .unwrap()
        .remove("derivatives");
    let without = AnalysisResultDocument::from_json(&wire.to_string()).unwrap();
    assert_eq!(without.total_value_count() + 3, count);
}

fn noise_points() -> Vec<NoiseResult> {
    let contribution = |identity: NoiseSourceIdentity, output: f64| NoiseContribution {
        identity,
        noise_type: NoiseSourceType::Thermal,
        output_contribution: output,
        input_contribution: output * 2.0,
        percentage: 100.0,
    };
    vec![
        NoiseResult {
            input_quantity: None,
            frequency: 1.0e3,
            node_names: vec!["out".to_owned()],
            branch_names: vec!["v1".to_owned()],
            voltages: vec![Complex64::new(1.0, 0.0)],
            currents: vec![Complex64::new(-1.0e-3, 0.0)],
            output_noise_density: 4.0e-18,
            input_referred_density: 8.0e-18,
            input_gain_squared: 0.5,
            contribution_catalog: vec![NoiseSourceIdentity::device("r1")],
            mechanisms_unavailable: vec!["x1".to_owned()],
            contributions: vec![contribution(NoiseSourceIdentity::device("r1"), 4.0e-18)],
        },
        NoiseResult {
            input_quantity: None,
            frequency: 1.0e4,
            node_names: vec!["out".to_owned()],
            branch_names: vec!["v1".to_owned()],
            voltages: vec![Complex64::new(0.5, 0.0)],
            currents: vec![Complex64::new(-2.0e-3, 0.0)],
            output_noise_density: 2.0e-18,
            input_referred_density: 4.0e-18,
            input_gain_squared: 0.5,
            contribution_catalog: vec![NoiseSourceIdentity::device("r1")],
            mechanisms_unavailable: vec!["x1".to_owned()],
            // The contributor drops out at this frequency, so the document
            // must record absence rather than a zero contribution.
            contributions: Vec::new(),
        },
    ]
}

fn s_parameter_result() -> SParameterResult {
    let mut result = SParameterResult::new(50.0, vec![Port::single_ended(1, "in", 50.0)]);
    let mut matrix = SMatrix::new(1.0e9, 1);
    matrix.set(1, 1, Complex64::new(0.1, -0.2));
    result.add(matrix);
    result
}

fn port_noise_assembly() -> crate::analysis::s_param::PortNoiseAssembly {
    crate::analysis::s_param::PortNoiseAssembly {
        reference_temperature_kelvin: 300.15,
        points: vec![PortNoiseCorrelationResult {
            frequency: 1.0e9,
            current_correlation: vec![vec![Complex64::new(1.6e-20, 0.0)]],
        }],
        // A one-port network has no two-port noise figures.
        two_port: None,
    }
}

fn distortion_result() -> DistortionAnalysisResult {
    let response = |frequency: f64, value: Complex64| AcResult {
        frequency,
        node_names: vec!["out".to_owned()],
        branch_names: Vec::new(),
        voltages: vec![value],
        currents: Vec::new(),
    };
    DistortionAnalysisResult {
        f2_over_f1: Some(0.9),
        points: vec![DistortionPointResult {
            fundamental_f1: response(1.0e3, Complex64::new(1.0, 0.0)),
            fundamental_f2: Some(response(9.0e2, Complex64::new(0.9, 0.0))),
            products: vec![DistortionProductResult {
                product: DistortionProduct::ThirdOrderDifference,
                response: response(1.1e3, Complex64::new(1.0e-3, -2.0e-3)),
            }],
        }],
    }
}

fn stability_result() -> StbResult {
    let mut result = crate::analysis::stb::StbAnalyzer::new(Default::default())
        .analyze_with_abort(
            &[1.0e3, 1.0e6, 2.0e6],
            &[
                Complex64::new(10.0, 0.0),
                Complex64::new(0.0, -1.0),
                Complex64::new(-0.25, 0.0),
            ],
            &NoAbort,
        )
        .unwrap();
    result.nyquist_points.truncate(1);
    result.margins.dc_loop_gain = Some(Complex64::new(10.0, 0.0));
    result.warnings = vec!["synthetic warning".to_owned()];
    result
}

fn sensitivity_result() -> SensitivityResult {
    let mut result = SensitivityResult::new("V(out)", 0.5, SignalUnit::Volt);
    result.add(Sensitivity::new(
        "R1",
        ElementType::Resistor,
        "value",
        1.0e3,
        -2.5e-4,
        0.5,
    ));
    result
}

fn pole_zero_result() -> PoleZeroResult {
    let mut result = PoleZeroResult::new("V1", "V(out)", SignalUnit::Dimensionless);
    result.poles = vec![Complex64::new(-1.0e6, 0.0)];
    let certificate = SpectrumCertificate::exact(1, 0).expect("exact certificate");
    result.pole_evidence = RootSetEvidence::Qualified { certificate };
    result.zero_evidence = RootSetEvidence::NotRequested;
    result.dc_gain = Some(1.0);
    result
}

fn fourier_result() -> FourierResult {
    FourierResult {
        fundamental_freq: 1.0e3,
        dc_component: 0.01,
        harmonics: vec![
            HarmonicComponent {
                harmonic_number: 0,
                frequency: 0.0,
                magnitude: 0.01,
                phase: 0.0,
            },
            HarmonicComponent {
                harmonic_number: 1,
                frequency: 1.0e3,
                magnitude: 1.0,
                phase: -90.0,
            },
        ],
        thd: Some(1.25),
    }
}

fn monte_carlo_result() -> MonteCarloResult {
    let mut result = MonteCarloResult::new();
    result.num_runs = 3;
    result.num_failures = 0;
    result.all_converged = true;
    result.variables.insert(
        "V(out)".to_owned(),
        VariableStatistics::from_samples("V(out)", vec![0.9, 1.0, 1.1], 2),
    );
    result
}

#[test]
fn monte_carlo_units_are_explicit_and_shared_by_confidence_bounds() {
    use crate::analysis::monte_carlo::MeanConfidenceMethod;
    let mut result = monte_carlo_result();
    result.variables.insert(
        "V(unknown)".into(),
        VariableStatistics::from_samples("V(unknown)", vec![1.0, 2.0, 3.0], 2),
    );
    result.variables.insert(
        "current".into(),
        VariableStatistics::from_samples("current", vec![0.001, 0.002, 0.003], 2),
    );
    result
        .compute_mean_confidence(
            95.0,
            MeanConfidenceMethod::StudentT,
            crate::ResourceLimits::default(),
            &NoAbort,
        )
        .unwrap();
    let document = AnalysisResultDocument::from_monte_carlo_with_units(
        instance(AnalysisKind::MonteCarlo),
        &result,
        |name| match name {
            "V(out)" => Some(SignalUnit::Volt),
            "current" => Some(SignalUnit::Ampere),
            _ => None,
        },
    )
    .unwrap()
    .build()
    .unwrap();
    let restored = AnalysisResultDocument::from_json(&document.to_json().unwrap()).unwrap();
    let ResultPayload::MonteCarlo(payload) = restored.payload() else {
        panic!("MC");
    };
    for variable in &payload.statistics {
        let expected = match variable.name.as_str() {
            "V(out)" => Some(SignalUnit::Volt),
            "current" => Some(SignalUnit::Ampere),
            _ => None,
        };
        assert_eq!(variable.unit, expected);
        let identity = super::wire::encode_hex(variable.name.as_bytes());
        for bound in ["lower", "upper"] {
            assert_eq!(
                scalar_of(&restored, &format!("mean_confidence_{bound}:{identity}")).unit(),
                expected.as_ref()
            );
        }
    }
}

#[test]
fn monte_carlo_documents_validate_trial_accounting() {
    let analysis = instance(AnalysisKind::MonteCarlo);
    let mut result = monte_carlo_result();
    result.num_runs = 7;
    result.num_failures = 4;
    result.all_converged = false;
    assert!(
        AnalysisResultDocument::from_monte_carlo_with_units(analysis, &result, |_| None).is_ok()
    );
    result.num_failures = 8;
    assert!(
        AnalysisResultDocument::from_monte_carlo_with_units(analysis, &result, |_| None).is_err()
    );
    result.num_failures = 3;
    assert!(
        AnalysisResultDocument::from_monte_carlo_with_units(analysis, &result, |_| None).is_err()
    );
    result.num_failures = 7;
    result.variables.clear();
    assert!(
        AnalysisResultDocument::from_monte_carlo_with_units(analysis, &result, |_| None).is_ok()
    );
}

#[test]
fn monte_carlo_documents_retain_exact_seed_and_sampling_policy() {
    let mut result = monte_carlo_result();
    result.num_runs = 4;
    result.num_failures = 1;
    result.all_converged = false;
    result.successful_trial_indices = Some(vec![37, 39, 40]);
    result.sampling = Some(MonteCarloSampling {
        first_trial: 37,
        seed: u64::MAX,
        policy: "parameter-xoroshiro128plus-2018-v1",
    });
    let document = AnalysisResultDocument::from_monte_carlo_with_units(
        instance(AnalysisKind::MonteCarlo),
        &result,
        |_| None,
    )
    .unwrap()
    .build()
    .unwrap();
    let restored = AnalysisResultDocument::from_json(&document.to_json().unwrap()).unwrap();
    let ResultPayload::MonteCarlo(payload) = restored.payload() else {
        panic!("MC");
    };
    assert_eq!(
        payload.successful_trial_indices.as_deref(),
        Some([37, 39, 40].as_slice())
    );
    result.successful_trial_indices.as_mut().unwrap()[2] = 41;
    assert!(
        AnalysisResultDocument::from_monte_carlo_with_units(
            instance(AnalysisKind::MonteCarlo),
            &result,
            |_| None
        )
        .is_err()
    );
    assert_eq!(
        scalar_of(&restored, "first_trial").value(),
        &ScalarValue::Count { value: 37 }
    );
    assert_eq!(
        scalar_of(&restored, "sampling_seed").value(),
        &ScalarValue::Count { value: u64::MAX }
    );
    assert_eq!(
        scalar_of(&restored, "sampling_policy").value(),
        &ScalarValue::Text {
            value: "parameter-xoroshiro128plus-2018-v1".to_owned()
        }
    );
}

#[test]
fn monte_carlo_documents_retain_mean_confidence_and_reject_unqualified_intervals() {
    use crate::analysis::monte_carlo::{MeanConfidenceInterval, MeanConfidenceMethod};
    let mut result = monte_carlo_result();
    result.variables.insert(
        "v(out)".to_owned(),
        VariableStatistics::from_samples("v(out)", vec![5.9, 6.0, 6.1], 2),
    );
    result
        .compute_mean_confidence(
            95.0,
            MeanConfidenceMethod::StudentT,
            crate::resource::ResourceLimits::default(),
            &NoAbort,
        )
        .unwrap();
    let document = AnalysisResultDocument::from_monte_carlo_with_units(
        instance(AnalysisKind::MonteCarlo),
        &result,
        |_| None,
    )
    .unwrap()
    .build()
    .unwrap();
    let restored = AnalysisResultDocument::from_json(&document.to_json().unwrap()).unwrap();
    assert_eq!(
        scalar_of(&restored, "mean_confidence_level_pct").value(),
        &ScalarValue::Real { value: Some(95.0) }
    );
    assert_eq!(
        scalar_of(&restored, "mean_confidence_state:56286f757429").value(),
        &ScalarValue::Text {
            value: "available".to_owned()
        }
    );
    let MeanConfidenceInterval::Available { lower, .. } =
        result.variables["V(out)"].mean_confidence.unwrap()
    else {
        panic!("fixture needs a finite interval")
    };
    assert_eq!(
        scalar_of(&restored, "mean_confidence_lower:56286f757429").value(),
        &ScalarValue::Real { value: Some(lower) }
    );
    assert!(
        matches!(
            scalar_of(&restored, "mean_confidence_lower:76286f757429").value(),
            ScalarValue::Real { value: Some(value) } if *value > 5.0
        ),
        "case-distinct variable names keep separate confidence scalars"
    );
    result.confidence = None;
    assert!(
        AnalysisResultDocument::from_monte_carlo_with_units(
            instance(AnalysisKind::MonteCarlo),
            &result,
            |_| None,
        )
        .is_err()
    );
}

fn pss_result() -> PssResult {
    let mut result = PssResult::new(1.0e-6, 1, 3);
    result.time = vec![0.0, 5.0e-7, 1.0e-6];
    result.node_names = vec!["out".to_owned()];
    result.waveforms = vec![PeriodicWaveform::from_values(vec![0.0, 1.0, 0.0])];
    result.branch_names = vec!["V1".to_owned()];
    result.branch_waveforms = vec![PeriodicWaveform::from_values(vec![0.0, -1e-3, 0.0])];
    result.iterations = 4;
    result.residual_norm = 1.0e-9;
    result
}

fn pnoise_result() -> PnoiseResult {
    let mut result = PnoiseResult::new(1.0e9, "out");
    result.add_point(PhaseNoisePoint::new(1.0e3, -100.0));
    result.add_point(PhaseNoisePoint::new(1.0e4, -120.0));
    let mut contributor = NoiseContributor::new("R1", "resistor");
    contributor.contributions.push((1.0e3, -105.0));
    result.contributors.push(contributor);
    result.rms_jitter = Some(1.0e-12);
    result.rms_phase_error = Some(1.0e-3);
    result.jitter_bandwidth = Some((1.0e3, 1.0e6));
    result.converged = true;
    result
}

fn harmonic_balance_result() -> HbResult {
    let mut result = HbResult::new(1.0e6, 1, 2);
    result.converged = true;
    result.iterations = 3;
    result.residual_norm = 1.0e-10;
    result.node_names = vec!["out".to_owned()];
    result.spectral_voltages = vec![SpectralVoltage {
        node_name: "out".to_owned(),
        coefficients: vec![
            Complex64::new(0.5, 0.0),
            Complex64::new(1.0, -0.25),
            Complex64::new(0.1, 0.05),
        ],
        frequencies: result.harmonic_frequencies.clone(),
    }];
    result.mna_branch_currents = vec![SpectralBranchCurrent {
        device_name: "v1".to_owned(),
        coefficients: vec![
            Complex64::new(-1.0e-3, 0.0),
            Complex64::new(-2.0e-3, 1.0e-4),
            Complex64::new(-1.0e-4, 0.0),
        ],
        frequencies: result.harmonic_frequencies.clone(),
    }];
    result.reactive_spectra = vec![HbReactiveSpectrum {
        device_name: "c1".to_owned(),
        kind: HbReactiveKind::Capacitor,
        voltage_coefficients: vec![
            Complex64::new(0.5, 0.0),
            Complex64::new(1.0, -0.25),
            Complex64::new(0.1, 0.05),
        ],
        current_coefficients: vec![
            Complex64::ZERO,
            Complex64::new(0.0, 1.0e-3),
            Complex64::new(0.0, 2.0e-4),
        ],
        dc_current_is_exact: true,
    }];
    result.tones = vec!["f0".to_owned()];
    result.solve_time_seconds = 0.25;
    result
}

fn envelope_deck() -> Netlist {
    Netlist::parse(
        "HB Envelope continuation\n\
         Vcarrier carrier 0 SIN(0 1 1meg)\n\
         Vmod mod 0 DC 0 AC 2 PULSE(0 1 250n 20n 20n 2u 10u)\n\
         Rcarrier carrier out 1k\n\
         Rmod mod out 2k\n\
         Cout out 0 160p\n\
         .end\n",
    )
    .expect("envelope deck parses")
}

//=============================================================================
// One built document per family
//=============================================================================

fn document_for(kind: AnalysisResultKind) -> AnalysisResultDocument {
    let builder = match kind {
        AnalysisResultKind::Qpss
        | AnalysisResultKind::Qpac
        | AnalysisResultKind::Qpxf
        | AnalysisResultKind::Qpnoise
        | AnalysisResultKind::Qpsp => quasiperiodic_builder(kind),
        AnalysisResultKind::OperatingPoint => AnalysisResultDocument::from_operating_point(
            instance(AnalysisKind::Op),
            &operating_point_result(),
            Some(&device_report()),
        ),
        AnalysisResultKind::DcSweep => {
            let engine = Engine::new(SimulationConfig::default());
            let netlist =
                Netlist::parse("DC sweep\nV1 in 0 DC 0\nR1 in 0 1k\n.dc V1 0 1 0.5\n.end\n")
                    .expect("DC deck parses");
            let points = engine
                .run_dc_sweep_with_report_and_abort(&netlist, "V1", 0.0, 1.0, 0.5, &NoAbort)
                .expect("DC sweep runs");
            AnalysisResultDocument::from_nested_dc_sweep(
                instance(AnalysisKind::Dc),
                &[DcSweepAxisDocument {
                    name: "v1".to_owned(),
                    unit: SignalUnit::Volt,
                    value_count: points.len(),
                }],
                &points,
            )
        }
        AnalysisResultKind::Ac => {
            AnalysisResultDocument::from_ac(instance(AnalysisKind::Ac), &ac_points())
        }
        AnalysisResultKind::Transient => AnalysisResultDocument::from_transient(
            instance(AnalysisKind::Tran),
            &transient_result(),
            None,
            Vec::new(),
        ),
        AnalysisResultKind::Noise => {
            AnalysisResultDocument::from_noise(instance(AnalysisKind::Noise), &noise_points())
        }
        AnalysisResultKind::SParameters => AnalysisResultDocument::from_s_parameters(
            instance(AnalysisKind::Sp),
            &s_parameter_result(),
        ),
        AnalysisResultKind::PortNoise => AnalysisResultDocument::from_port_noise(
            instance(AnalysisKind::Sp),
            &port_noise_assembly(),
        ),
        AnalysisResultKind::Distortion => AnalysisResultDocument::from_distortion(
            instance(AnalysisKind::Distortion),
            &distortion_result(),
        ),
        AnalysisResultKind::TransferFunction => AnalysisResultDocument::from_transfer_function(
            instance(AnalysisKind::TransferFunction),
            &TransferFunctionResult::new(
                "V(out)",
                "V1",
                0.5,
                SignalUnit::Dimensionless,
                1.0e3,
                50.0,
            ),
        ),
        AnalysisResultKind::Stability => {
            AnalysisResultDocument::from_stability(instance(AnalysisKind::Stb), &stability_result())
        }
        AnalysisResultKind::Sensitivity => AnalysisResultDocument::from_sensitivity(
            instance(AnalysisKind::Sensitivity),
            &sensitivity_result(),
        ),
        AnalysisResultKind::PoleZero => AnalysisResultDocument::from_pole_zero(
            instance(AnalysisKind::PoleZero),
            &pole_zero_result(),
        ),
        AnalysisResultKind::Fourier => AnalysisResultDocument::from_fourier(
            instance(AnalysisKind::Fourier),
            instance(AnalysisKind::Tran),
            "V(out)",
            SignalUnit::Volt,
            &fourier_result(),
        ),
        AnalysisResultKind::Fft => AnalysisResultDocument::from_transient_fft(
            instance(AnalysisKind::Fft),
            instance(AnalysisKind::Tran),
            SignalUnit::Volt,
            &transient_fft_result(),
        ),
        AnalysisResultKind::MonteCarlo => AnalysisResultDocument::from_monte_carlo_with_units(
            instance(AnalysisKind::MonteCarlo),
            &monte_carlo_result(),
            |_| None,
        ),
        AnalysisResultKind::Pss => {
            AnalysisResultDocument::from_pss(instance(AnalysisKind::Pss), &pss_result())
        }
        AnalysisResultKind::Pac => {
            AnalysisResultDocument::from_pac(instance(AnalysisKind::Pac), &pac_result())
        }
        AnalysisResultKind::Pxf => {
            let (card, result) = pxf_measurement();
            AnalysisResultDocument::from_pxf(instance(AnalysisKind::Pxf), &card, &result)
        }
        AnalysisResultKind::Hbxf => AnalysisResultDocument::from_hbxf(
            instance(AnalysisKind::Hbxf),
            instance(AnalysisKind::HarmonicBalance),
            &hbxf_result(),
            &crate::ResourceLimits::default(),
        ),
        AnalysisResultKind::Psp => AnalysisResultDocument::from_psp(
            instance(AnalysisKind::Psp),
            instance(AnalysisKind::Pss),
            &psp_result(),
            &crate::ResourceLimits::default(),
            &NoAbort,
        ),
        AnalysisResultKind::Hbsp => AnalysisResultDocument::from_hbsp(
            instance(AnalysisKind::Hbsp),
            instance(AnalysisKind::HarmonicBalance),
            &psp_result(),
            &crate::ResourceLimits::default(),
            &NoAbort,
        ),
        AnalysisResultKind::PNoise => AnalysisResultDocument::from_pnoise(
            instance(AnalysisKind::PNoise),
            &PeriodicNoiseResult::Spectral(pnoise_result()),
        ),
        AnalysisResultKind::Pstb => {
            let (card, stability) = pstb_measurement();
            AnalysisResultDocument::from_pstb(instance(AnalysisKind::Pstb), &card, &stability)
        }
        AnalysisResultKind::HarmonicBalance => AnalysisResultDocument::from_harmonic_balance(
            instance(AnalysisKind::HarmonicBalance),
            &harmonic_balance_result(),
        ),
        AnalysisResultKind::Envelope => AnalysisResultDocument::from_envelope(
            instance(AnalysisKind::Envelope),
            &envelope_result(),
        ),
        AnalysisResultKind::DcMatch => AnalysisResultDocument::from_dc_match(
            instance(AnalysisKind::DcMatch),
            &dc_match_result(),
        ),
        AnalysisResultKind::AcMatch => AnalysisResultDocument::from_ac_match(
            instance(AnalysisKind::AcMatch),
            &ac_match_result(),
        ),
    };
    builder
        .unwrap_or_else(|error| panic!("{} projection failed: {error}", kind.tag()))
        .build()
        .unwrap_or_else(|error| panic!("{} document is invalid: {error}", kind.tag()))
}

fn quasiperiodic_builder(
    kind: AnalysisResultKind,
) -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
    if kind == AnalysisResultKind::Qpsp {
        return qpsp_builder();
    }
    let netlist = Netlist::parse("QP documents\nV1 in 0 SIN(1 .1 1k)\nR1 in out 1k\nR2 out 0 1k\nC1 out 0 100n\n.QPSS 1k 1.4142135623730951k HARMS=1\n.QPAC LIN 2 10 100 SOURCE=V1 OUT=V(out) INLATTICE=(0,0) OUTLATTICE=(0,0)\n.QPXF LIN 2 10 100 SOURCES=(V1) OUT=V(out) INLATTICES=((0,0)) OUTLATTICE=(0,0) GROUPDELAY=YES\n.QPNOISE LIN 2 10 100 OUT=V(out) OUTLATTICE=(0,0) SOURCE=V1 INLATTICE=(0,0)\n.end\n").unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let limits = crate::ResourceLimits::default();
    let mut cards = netlist.analyses.iter();
    let crate::netlist::AnalysisCommand::Qpss(card) = cards.next().unwrap() else {
        panic!("QPSS fixture")
    };
    let point = engine
        .run_qpss(
            &netlist,
            crate::engine::QpssConfig::from_qpss_card(card).unwrap(),
        )
        .unwrap();
    let parent = instance(AnalysisKind::Qpss);
    if kind == AnalysisResultKind::Qpss {
        return AnalysisResultDocument::from_qpss(parent, &point, &limits, &NoAbort);
    }
    for card in cards {
        match (kind, card) {
            (AnalysisResultKind::Qpac, crate::netlist::AnalysisCommand::Qpac(card)) => {
                let result = engine
                    .run_qpac_card_from_qpss_with_abort(&netlist, card, &point, &NoAbort)
                    .unwrap();
                return AnalysisResultDocument::from_qpac(
                    instance(AnalysisKind::Qpac),
                    parent,
                    &result,
                    &limits,
                    &NoAbort,
                );
            }
            (AnalysisResultKind::Qpxf, crate::netlist::AnalysisCommand::Qpxf(card)) => {
                let result = engine
                    .run_qpxf_card_from_qpss_with_abort(&netlist, card, &point, &NoAbort)
                    .unwrap();
                return AnalysisResultDocument::from_qpxf(
                    instance(AnalysisKind::Qpxf),
                    parent,
                    &result,
                    &limits,
                    &NoAbort,
                );
            }
            (AnalysisResultKind::Qpnoise, crate::netlist::AnalysisCommand::Qpnoise(card)) => {
                let result = engine
                    .run_qpnoise_card_from_qpss_with_abort(&netlist, card, &point, &NoAbort)
                    .unwrap();
                return AnalysisResultDocument::from_qpnoise(
                    instance(AnalysisKind::Qpnoise),
                    parent,
                    &result,
                    &limits,
                    &NoAbort,
                );
            }
            _ => {}
        }
    }
    panic!("missing quasiperiodic fixture for {kind:?}")
}

fn qpsp_builder() -> Result<AnalysisResultDocumentBuilder, ResultDocumentError> {
    let netlist = Netlist::parse("QPSP document\nP1 a 0 portnum=1 z0=50\nRA a 0 50\nV1 l1 0 SIN(0 1 1k)\nV2 l2 0 SIN(0 1 1.4142135623730951k)\nB1 0 b I=0.01*V(a)*V(l1)*V(l2)\nRB b 0 50\nP2 b 0 portnum=2 z0=50\n.QPSS 1k 1.4142135623730951k HARMS=1\n.QPSP LIN 2 10 100 LATTICES=((0,0),(1,1))\n.end\n").unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let limits = crate::ResourceLimits::default();
    let [
        crate::netlist::AnalysisCommand::Qpss(qpss),
        crate::netlist::AnalysisCommand::Qpsp(qpsp),
    ] = netlist.analyses.as_slice()
    else {
        panic!("QPSP fixture")
    };
    let point = engine
        .run_qpss(
            &netlist,
            crate::engine::QpssConfig::from_qpss_card(qpss).unwrap(),
        )
        .unwrap();
    let result = engine
        .run_qpsp_card_from_qpss_with_abort(&netlist, qpsp, &point, &NoAbort)
        .unwrap();
    AnalysisResultDocument::from_qpsp(
        instance(AnalysisKind::Qpsp),
        instance(AnalysisKind::Qpss),
        &result,
        &limits,
        &NoAbort,
    )
}

#[test]
fn quasiperiodic_documents_validate_evidence_primary_series_and_budgets() {
    for kind in [
        AnalysisResultKind::Qpss,
        AnalysisResultKind::Qpac,
        AnalysisResultKind::Qpxf,
        AnalysisResultKind::Qpnoise,
        AnalysisResultKind::Qpsp,
    ] {
        let document = document_for(kind);
        let json = document.to_json().unwrap();
        assert_eq!(AnalysisResultDocument::from_json(&json).unwrap(), document);
        let mut changed = serde_json::from_str::<serde_json::Value>(&json).unwrap();
        changed["axes"][0]["values"]["values"][0] = serde_json::json!(987654);
        assert!(AnalysisResultDocument::from_json(&changed.to_string()).is_err());
        let mut changed = serde_json::from_str::<serde_json::Value>(&json).unwrap();
        // A QPSP result keeps no digest of its own; its primary series must
        // still agree with the offsets it retains.
        if kind == AnalysisResultKind::Qpsp {
            changed["payload"]["result"]["request"]["offsets_hz"][0] = serde_json::json!(11.0);
        } else {
            let identity = if kind == AnalysisResultKind::Qpss {
                &mut changed["payload"]["operatingPoint"]["retained_identity"]
            } else {
                &mut changed["payload"]["result"]["metadata"]["retained_identity"]
            };
            *identity = serde_json::json!("0".repeat(64));
        }
        assert!(AnalysisResultDocument::from_json(&changed.to_string()).is_err());
        let limits = crate::ResourceLimits::default()
            .with(|limits| limits.max_result_values = document.total_value_count() - 1);
        assert!(matches!(
            document.validate_with_limits_and_abort(&limits, &NoAbort),
            Err(ResultDocumentError::ResourceLimit(_))
        ));
    }
}

fn transient_fft_result() -> crate::engine::TransientFftResult {
    use crate::engine::{TransientFftBin, TransientFftHarmonic, TransientFftMetrics};
    use crate::netlist::{FftFormat, FftOutput, FftWindow, XyceFftMode};

    crate::engine::TransientFftResult {
        status: crate::engine::TransientFftStatus::Complete,
        output: FftOutput::Probe("V(out)".to_owned()),
        output_name: "V(out)".to_owned(),
        physical_type: "voltage",
        start_time: 0.0,
        stop_time: 1.0e-3,
        sample_interval: 0.25e-3,
        point_count: 4,
        accurate_sampling: true,
        format: FftFormat::Unnormalized,
        mode: XyceFftMode::HspiceCompatible,
        window: FftWindow::Hann,
        window_name: "HANN".to_owned(),
        alpha: 3.0,
        coherent_gain: 0.5,
        frequency_resolution: 1.0e3,
        fundamental_bin: 1,
        minimum_metric_bin: 1,
        maximum_metric_bin: 2,
        bins: vec![
            TransientFftBin {
                index: 0,
                frequency: 0.0,
                real: 0.01,
                imaginary: 0.0,
                magnitude: 0.01,
                phase_degrees: 0.0,
            },
            TransientFftBin {
                index: 1,
                frequency: 1.0e3,
                real: 0.0,
                imaginary: -1.0,
                magnitude: 1.0,
                phase_degrees: -90.0,
            },
            TransientFftBin {
                index: 2,
                frequency: 2.0e3,
                real: 0.0,
                imaginary: 0.0,
                magnitude: 0.0,
                phase_degrees: 0.0,
            },
        ],
        metrics: Some(TransientFftMetrics {
            fundamental_magnitude: 1.0,
            thd_ratio: 0.01,
            thd_db: -40.0,
            sndr_db: 39.0,
            enob_bits: 6.2,
            snr_db: 41.0,
            sfdr_db: 45.0,
            sfdr_spur_bin: Some(1),
            sfdr_spur_frequency: Some(1.0e3),
            largest_harmonics: vec![TransientFftHarmonic {
                rank: 1,
                bin: 1,
                frequency: 1.0e3,
                magnitude: 1.0,
                magnitude_db: 0.0,
                phase_degrees: -90.0,
            }],
        }),
    }
}

fn pac_result() -> crate::analysis::PacResult {
    let mut result = crate::analysis::PacResult::new(
        1.0e6,
        vec![1.0e3, 1.0e4],
        -1,
        1,
        vec!["out".to_owned()],
        vec!["v1".to_owned()],
    )
    .expect("PAC result allocates");
    for frequency_index in 0..2 {
        for sideband in -1..=1 {
            let data = result
                .get_sideband_data_mut(frequency_index, sideband)
                .expect("sideband record exists");
            data.set_voltage(0, Complex64::new(0.5, -0.25))
                .expect("finite voltage");
            data.set_current(0, Complex64::new(-1.0e-3, 0.0))
                .expect("finite current");
        }
    }
    result.iterations = 2;
    result.residual = 1.0e-12;
    result
}

/// One authored `.PXF` measurement and the transfer it produced.
///
/// The card and the result travel together because the document needs both:
/// the numbers, and the statement of what was measured.
fn pxf_measurement() -> (crate::netlist::PxfCard, crate::analysis::pxf::PxfResult) {
    use crate::analysis::pxf::{PxfResult, TransferPoint};

    let card = crate::netlist::PxfCard {
        sweep: crate::netlist::PeriodicSweep {
            variation: crate::netlist::FreqVariation::Lin,
            points: 3,
            start_freq: 1.0e3,
            stop_freq: 3.0e3,
        },
        input_source: "V1".to_owned(),
        input_sideband: 1,
        output_node: "OUT".to_owned(),
        output_ref: None,
        output_sideband: 0,
        max_sideband: 1,
        reltol: 1.0e-3,
        abstol: 1.0e-12,
        source: crate::netlist::PeriodicSourceSelector::Preceding,
    };
    let mut result = PxfResult::new(1.0e6, card.input_sideband, card.output_sideband);
    // A passband with both edges below unity and -3 dB, so all four curve
    // metrics resolve to a number rather than to a determination.
    for (index, magnitude) in [0.25, 4.0, 0.25].into_iter().enumerate() {
        let freq_in = 1.0e3 + 1.0e3 * index as f64;
        result.add_point(TransferPoint {
            freq_in,
            freq_out: freq_in + f64::from(card.output_sideband) * 1.0e6,
            transfer: Complex64::new(magnitude, -0.5 * magnitude),
            sideband_in: card.input_sideband,
            sideband_out: card.output_sideband,
        });
    }
    result.compute_metrics();
    (card, result)
}

/// Every source of two, one of each kind, read at three input sidebands into
/// one voltage at two output frequencies of a relative sweep.
fn hbxf_result() -> crate::analysis::hbxf::HbxfResult {
    use crate::analysis::hbxf::{
        HbxfFrequencyAxis, HbxfInput, HbxfObservation, HbxfQuantity, HbxfResult,
    };
    HbxfResult {
        output: HbxfObservation::Voltage {
            node: "OUT".to_owned(),
            reference: None,
        },
        fundamental_hz: 1.0e6,
        swept_hz: vec![1.0e3, 2.0e3],
        relative_harmonic: Some(1),
        output_frequencies_hz: vec![1.001e6, 1.002e6],
        sidebands: vec![-1, 0, 1],
        sources: vec![
            HbxfInput {
                name: "VDD".to_owned(),
                quantity: HbxfQuantity::Voltage,
            },
            HbxfInput {
                name: "IIN".to_owned(),
                quantity: HbxfQuantity::Current,
            },
        ],
        frequency_axis: HbxfFrequencyAxis::Output,
        transfers: (0..12)
            .map(|index| Complex64::new(0.5 - 0.1 * f64::from(index), 0.02 * f64::from(index)))
            .collect(),
        solved_sideband_min: -3,
        solved_sideband_max: 3,
    }
}

/// A two-port periodic scattering result over sidebands -1 to 1 at two
/// offsets, with its noise waves and the noise parameters between port 1 and
/// port 2 at the zero sideband.
fn psp_result() -> crate::engine::PspAnalysisResult {
    use crate::analysis::s_param::TwoPortNoise;
    use crate::analysis::s_param::{
        PeriodicPortNoiseParameters, PeriodicPortNoiseReference, PortRealization, SParameterPort,
    };
    use crate::engine::{PspNoiseCorrelation, PspNoiseParameters};
    let port = |number: usize, node: &str| SParameterPort {
        number,
        source_name: format!("P{number}"),
        node_pos: node.to_owned(),
        node_neg: "0".to_owned(),
        z0: 50.0,
        realization: PortRealization::Thevenin,
    };
    let channels = 6;
    let offsets = [1.0e4, 1.0e5];
    let data = offsets
        .iter()
        .map(|&offset| {
            let mut matrix = SMatrix::new(offset, channels);
            for row in 1..=channels {
                for column in 1..=channels {
                    let index = (row * channels + column) as f64;
                    matrix.set(row, column, Complex64::new(0.01 * index, -0.002 * index));
                }
            }
            matrix
        })
        .collect();
    let noise = offsets
        .iter()
        .map(|&frequency| PspNoiseCorrelation {
            frequency,
            wave_correlation: (0..channels)
                .map(|row| {
                    (0..channels)
                        .map(|column| {
                            let value = if row == column { 4.0e-21 } else { 1.0e-22 };
                            Complex64::new(value, 0.0)
                        })
                        .collect()
                })
                .collect(),
        })
        .collect();
    let points = offsets
        .iter()
        .map(|offset| PeriodicPortNoiseParameters {
            single_sideband: TwoPortNoise {
                noise_resistance: 20.0,
                noise_factor: 2.0 + offset * 1.0e-6,
                minimum_noise_factor: 1.5,
                optimum_source_reflection: Complex64::new(0.2, -0.1),
                valid: true,
            },
            double_sideband_noise_factor: None,
        })
        .collect();
    crate::engine::PspAnalysisResult {
        ports: vec![port(1, "IN"), port(2, "OUT")],
        fundamental_freq: 1.0e6,
        sideband_min: -1,
        sideband_max: 1,
        data,
        noise: Some(noise),
        termination_noise_temperatures_kelvin: vec![300.15, 300.15],
        noise_parameters: Some(PspNoiseParameters {
            reference: PeriodicPortNoiseReference::default(),
            points,
        }),
    }
}

/// One authored `.PSTB` measurement and the spectrum it produced.
///
/// A diagonal monodromy with two contracting modes, so the spectrum is stable,
/// the mode order is unambiguous and both mode shapes are unit vectors — which
/// makes the probe's participation exactly one on its own coordinate and zero
/// on the other.
fn pstb_measurement() -> (
    crate::netlist::PstbCard,
    crate::engine::PeriodicStabilityResult,
) {
    use crate::analysis::pstb::{PstbAnalyzer, PstbConfig};

    let card = crate::netlist::PstbCard {
        probe_instance: "L1".to_owned(),
        max_harmonics: 4,
        stability_threshold: 1.0 + 1e-6,
        detect_subharmonics: true,
    };
    let result = PstbAnalyzer::new(
        PstbConfig::new()
            .with_eigenvectors(true)
            .with_stability_threshold(card.stability_threshold)
            .with_subharmonic_detection(card.detect_subharmonics),
    )
    .analyze_monodromy_with_abort(&[vec![0.5, 0.0], vec![0.0, 0.25]], 1.0e-6, &NoAbort)
    .expect("a contracting diagonal map has a qualified spectrum");
    // The mode shapes are the coordinate axes, so the probe on coordinate 1
    // participates entirely in the second mode and not at all in the first.
    (
        card,
        crate::engine::PeriodicStabilityResult {
            probe_instance: "L1".to_owned(),
            probe_state_index: Some(1),
            probe_state_projection: vec![(1, 1.0)],
            probe_participation: vec![0.0, 1.0],
            result,
        },
    )
}

/// A two-contributor mismatch result whose shares sum to one, so the
/// document's own validation sees a well-formed ranked table.
fn dc_match_result() -> DcMatchResult {
    let contributor = |instance: &str, sensitivity: f64, share: f64| DcMatchContributor {
        instance: instance.to_owned(),
        parameter: "DVTH".to_owned(),
        scope: DcMatchScope::Mismatch,
        sigma_parameter: 5.0e-3,
        sensitivity,
        contribution: sensitivity * 5.0e-3,
        share,
    };
    DcMatchResult {
        output: "V(out)".to_owned(),
        nominal_value: 0.0,
        sigma_multiplier: 3.0,
        sigma_total: libm::sqrt(2.0) * 0.05,
        sigma_mismatch: libm::sqrt(2.0) * 0.05,
        sigma_process: 0.0,
        contributors: vec![contributor("M1", 10.0, 0.5), contributor("M2", -10.0, 0.5)],
        evaluated_contributors: 2,
        applied_correlations_mismatch: 0,
        applied_correlations_process: 0,
    }
}

/// Two independent contributors over two frequencies. At the first the
/// response is real and one contributor owns the whole spread, split 3:4
/// between magnitude and phase; at the second the response is zero, so only
/// the deviation is stated, and the two share it equally.
fn ac_match_result() -> AcMatchResult {
    let contributor =
        |instance: &str, contributions: [Complex64; 2], shares: [f64; 2]| AcMatchContributor {
            instance: instance.to_owned(),
            parameter: "DVTH".to_owned(),
            scope: DcMatchScope::Mismatch,
            sigma_parameter: 5.0e-3,
            contributions: contributions.to_vec(),
            shares: shares.to_vec(),
        };
    AcMatchResult {
        output: "V(out)".to_owned(),
        sigma_multiplier: 3.0,
        points: vec![
            AcMatchPoint {
                frequency: 1.0e3,
                nominal: Complex64::new(1.0, 0.0),
                sigma_deviation: 5.0e-3,
                sigma_magnitude: Some(3.0e-3),
                sigma_phase_degrees: Some(4.0e-3_f64.to_degrees()),
            },
            AcMatchPoint {
                frequency: 1.0e4,
                nominal: Complex64::new(0.0, 0.0),
                sigma_deviation: libm::sqrt(2.0) * 1.0e-3,
                sigma_magnitude: None,
                sigma_phase_degrees: None,
            },
        ],
        contributors: vec![
            contributor(
                "M1",
                [Complex64::new(3.0e-3, 4.0e-3), Complex64::new(1.0e-3, 0.0)],
                [1.0, 0.5],
            ),
            contributor(
                "M2",
                [Complex64::new(0.0, 0.0), Complex64::new(0.0, 1.0e-3)],
                [0.0, 0.5],
            ),
        ],
        evaluated_contributors: 2,
        applied_correlations_mismatch: 0,
        applied_correlations_process: 0,
    }
}

fn envelope_result() -> crate::engine::EnvelopeResult {
    Engine::new(SimulationConfig::default())
        .run_envelope_with_abort(
            &envelope_deck(),
            HbConfig::new(1.0e6).with_harmonics(4),
            &["Vmod".to_owned()],
            600.0e-9,
            10.0e-9,
            &NoAbort,
        )
        .expect("envelope run completes")
}

//=============================================================================
// Capability gate
//=============================================================================

/// Every registered result family must have a document mapping.
///
/// The match below is exhaustive on purpose: adding a variant to
/// `AnalysisResultKind` without giving it a payload and a projection stops this
/// test compiling.
#[test]
fn every_result_family_has_a_document_and_payload() {
    for kind in AnalysisResultKind::ALL {
        let document = document_for(kind);
        assert_eq!(
            document.result_kind(),
            kind,
            "{} document family",
            kind.tag()
        );
        assert_eq!(
            document.payload().result_kind(),
            kind,
            "{} payload family",
            kind.tag()
        );
        assert_eq!(document.schema(), ANALYSIS_RESULT_DOCUMENT_SCHEMA);
        assert_eq!(document.schema_version(), ANALYSIS_RESULT_DOCUMENT_VERSION);
        document
            .validate()
            .unwrap_or_else(|error| panic!("{} document is invalid: {error}", kind.tag()));
    }
}

#[test]
fn every_result_family_round_trips_through_json() {
    for kind in AnalysisResultKind::ALL {
        let document = document_for(kind);
        let json = document
            .to_json()
            .unwrap_or_else(|error| panic!("{} encode failed: {error}", kind.tag()));
        let decoded = AnalysisResultDocument::from_json(&json)
            .unwrap_or_else(|error| panic!("{} decode failed: {error}", kind.tag()));
        assert_eq!(decoded, document, "{} round trip", kind.tag());
    }
}

#[test]
fn coordinate_identity_and_topology_round_trip() {
    let fingerprint = crate::execution::TopologyFingerprint::from_materialized(
        ["0", "in", "out"],
        ["v(in)", "v(out)"],
        Vec::<String>::new(),
        [crate::execution::TopologyComponent::new(
            "resistor",
            "r1",
            "resistor",
            ["in", "out"],
            [(0, 0), (0, 1)],
        )
        .expect("component")],
    )
    .expect("fingerprint");

    let document = AnalysisResultDocument::from_ac(instance(AnalysisKind::Ac), &ac_points())
        .expect("AC projection")
        .coordinate(coordinate())
        .topology_fingerprint(fingerprint)
        .namespaces(ResultNamespaces {
            output: "run-001".to_owned(),
            checkpoint: "run-001/ac-001".to_owned(),
        })
        .build()
        .expect("document builds");

    let decoded =
        AnalysisResultDocument::from_json(&document.to_json().expect("encode")).expect("decode");
    assert_eq!(decoded, document);
    assert_eq!(decoded.topology_fingerprint(), Some(fingerprint));
    let restored = decoded.coordinate().expect("coordinate survives");
    assert_eq!(restored.id(), coordinate().id());
    assert_eq!(restored.assignments().len(), 1);
    assert_eq!(
        restored.assignments()[0].kind(),
        crate::execution::AxisKind::Step
    );
}

//=============================================================================
// Per-family fidelity
//=============================================================================

fn samples_of(document: &AnalysisResultDocument, canonical: &str) -> SeriesValues {
    document
        .signals()
        .iter()
        .find(|signal| signal.descriptor().canonical_name() == canonical)
        .unwrap_or_else(|| panic!("signal {canonical} is present"))
        .values()
        .clone()
}

fn scalar_of(document: &AnalysisResultDocument, name: &str) -> ResultScalar {
    document
        .scalars()
        .iter()
        .find(|scalar| scalar.name() == name)
        .unwrap_or_else(|| panic!("scalar {name} is present"))
        .clone()
}

#[test]
fn operating_point_document_matches_its_source() {
    let source = operating_point_result();
    let document = document_for(AnalysisResultKind::OperatingPoint);
    assert_eq!(document.point_count(), 1);
    assert_eq!(
        samples_of(&document, "v(out)"),
        SeriesValues::Real {
            samples: vec![Some(0.5)]
        }
    );
    assert_eq!(
        samples_of(&document, "i(v1)"),
        SeriesValues::Real {
            samples: vec![Some(source.branch_currents[0])]
        }
    );
    let voltage = document
        .signals()
        .iter()
        .find(|signal| signal.descriptor().canonical_name() == "v(out)")
        .expect("out voltage");
    assert_eq!(voltage.descriptor().unit(), &SignalUnit::Volt);
    assert_eq!(
        voltage.descriptor().owner(),
        &crate::execution::SignalOwner::Node("out".to_owned())
    );

    let ResultPayload::Op(payload) = document.payload() else {
        panic!("operating-point payload");
    };
    assert_eq!(payload.observables.len(), 1);
    assert_eq!(payload.observables[0].name, "I(R1)");
    assert_eq!(payload.observables[0].value, Some(0.5e-3));

    let state = document.device_states().first().expect("device state");
    assert_eq!(state.device_name(), "M1");
    assert_eq!(state.device_kind(), Some("MOSFET"));
    assert_eq!(state.regions, [Some("saturation".to_owned())]);
    assert_eq!(state.parameters()[0].values, vec![Some(1.5e-3)]);
}

/// An event-only net gets no voltage descriptor in an operating-point
/// document — not an unprojected one.
///
/// A descriptor promises the signal exists and this run chose what to keep of
/// it, and the voltage of a net that carries events does not exist. Its slot
/// in `node_voltages` is dense and holds the placeholder row the assembly
/// closed with `v = 0`, so without this the document would publish that zero
/// as a one-sample series and every frontend reading the document would show
/// it. The analog nodes of the same result are untouched, which is what makes
/// this a skip rather than a schema change.
#[test]
fn an_operating_point_document_omits_an_event_only_nets_voltage() {
    let mut source = operating_point_result();
    source.set_event_only_nodes(vec![
        None,
        Some(crate::analysis::transient::EventOnlyNetKind::Digital),
        None,
    ]);
    let document = AnalysisResultDocument::from_operating_point(
        instance(AnalysisKind::Op),
        &source,
        Some(&device_report()),
    )
    .expect("the point projects")
    .build()
    .expect("the document builds");

    assert!(
        document
            .signals()
            .iter()
            .all(|signal| signal.descriptor().canonical_name() != "v(in)"),
        "an event-only net has no voltage descriptor at all"
    );
    assert_eq!(
        samples_of(&document, "v(out)"),
        SeriesValues::Real {
            samples: vec![Some(0.5)]
        },
        "and the analog nodes are unaffected"
    );
    assert_eq!(
        samples_of(&document, "i(v1)"),
        SeriesValues::Real {
            samples: vec![Some(source.branch_currents[0])]
        }
    );
}

#[test]
fn ac_document_preserves_complex_values_units_and_names() {
    let source = ac_points();
    let document = document_for(AnalysisResultKind::Ac);
    assert_eq!(document.point_count(), 2);
    assert_eq!(document.axes().len(), 1);
    assert_eq!(document.axes()[0].unit(), &SignalUnit::Hertz);
    assert_eq!(
        document.axes()[0].values(),
        &AxisValues::Real {
            values: vec![1.0e3, 1.0e4]
        }
    );
    assert_eq!(
        samples_of(&document, "v(out)"),
        SeriesValues::Complex {
            samples: source
                .iter()
                .map(|point| Some(ComplexSample::from(point.voltages[0])))
                .collect()
        }
    );
    assert_eq!(
        samples_of(&document, "i(v1)"),
        SeriesValues::Complex {
            samples: source
                .iter()
                .map(|point| Some(ComplexSample::from(point.currents[0])))
                .collect()
        }
    );
}

#[test]
fn transient_document_keeps_unretained_series_as_explicit_absence() {
    let document = document_for(AnalysisResultKind::Transient);
    let mid = document
        .signals()
        .iter()
        .find(|signal| signal.descriptor().canonical_name() == "v(mid)")
        .expect("the unretained node keeps its descriptor");
    assert_eq!(mid.availability, SeriesAvailability::NotProjected);
    assert!(!mid.has_any_sample());
    assert_eq!(
        mid.values(),
        &SeriesValues::Real {
            samples: Vec::new()
        }
    );
    assert_eq!(mid.descriptor().unit(), &SignalUnit::Volt);

    let ResultPayload::Tran(payload) = document.payload() else {
        panic!("transient payload");
    };
    assert_eq!(payload.step_sizes, vec![0.0, 1.0e-6, 1.0e-6]);
    assert_eq!(payload.store_traces[0].name, "YMEMRISTOR!MR1:R");
    assert_eq!(
        payload.store_traces[0].values,
        vec![Some(100.0), Some(110.0), Some(120.0)]
    );
    let state = document.device_states().first().expect("device trace");
    assert_eq!(state.device_name(), "M1");
    assert_eq!(state.parameters()[0].name, "gm");
    assert_eq!(
        state.parameters()[0].values,
        vec![Some(1.0e-3), Some(1.1e-3), Some(1.2e-3)]
    );
}

/// A deck's `.SAVE` cards keep the samples of the node and branch signals they
/// name; every other one keeps its name with none, and what the analysis or a
/// device reports is kept.
#[test]
fn retained_signals_keep_samples_and_the_rest_keep_their_names() {
    let document = AnalysisResultDocument::from_transient(
        instance(AnalysisKind::Tran),
        &transient_result(),
        None,
        Vec::new(),
    )
    .expect("the result projects")
    .retain_signals(|name| name == "v(out)")
    .build()
    .expect("the document is valid");
    let kept = document
        .signals()
        .iter()
        .map(|signal| {
            (
                signal.descriptor().canonical_name(),
                signal.availability(),
                signal.values().len(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        kept,
        vec![
            ("v(out)", SeriesAvailability::Available, 3),
            ("v(mid)", SeriesAvailability::NotProjected, 0),
            ("i(v1)", SeriesAvailability::NotProjected, 0),
        ]
    );
    assert_eq!(document.device_states()[0].parameters()[0].values.len(), 3);
}

/// A transient whose save list names one value of a diode keeps that value's
/// waveform alone, and its document still names every value the diode
/// reported: the rest with no values and marked as not kept, so a reader can
/// tell them from values the diode does not have. The document reads back
/// from its JSON the same.
#[test]
fn a_transient_saving_one_device_value_names_the_devices_other_values_as_not_kept() {
    let netlist = Netlist::parse(
        "one saved diode value\n\
         V1 in 0 DC 0.6 SIN(0.6 0.05 1k)\n\
         R1 in mid 100\n\
         D1 mid 0 DMODEL\n\
         .MODEL DMODEL D(IS=1e-12 N=1)\n\
         .SAVE V(mid) @D1[Id]\n\
         .end\n",
    )
    .expect("deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 1.0e-3, 100.0e-6)
        .expect("the transient solves");
    let kept: Vec<(String, String)> = result
        .device_op_traces
        .iter()
        .map(|trace| {
            (
                trace.device_name.to_ascii_lowercase(),
                trace.parameter.to_ascii_lowercase(),
            )
        })
        .collect();
    assert_eq!(
        kept,
        vec![("d1".to_owned(), "id".to_owned())],
        "the run keeps the saved value's waveform and no other"
    );

    let document = AnalysisResultDocument::from_transient(
        instance(AnalysisKind::Tran),
        &result,
        None,
        Vec::new(),
    )
    .unwrap()
    .build()
    .unwrap();
    let document = AnalysisResultDocument::from_json(&document.to_json().unwrap()).unwrap();
    let diode = document
        .device_states()
        .iter()
        .find(|state| state.device_name().eq_ignore_ascii_case("d1"))
        .expect("the diode's state");
    let parameter = |name: &str| {
        diode
            .parameters()
            .iter()
            .find(|parameter| parameter.name.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("the diode names '{name}': {:?}", diode.parameters()))
    };
    let id = parameter("id");
    assert_eq!(id.availability, SeriesAvailability::Available);
    assert_eq!(id.values.len(), result.time.len());
    assert!(id.values.iter().all(Option::is_some));
    for name in ["vd", "gd", "cd"] {
        let left_out = parameter(name);
        assert_eq!(
            left_out.availability,
            SeriesAvailability::NotProjected,
            "{name}"
        );
        assert!(left_out.values.is_empty(), "{name}: {:?}", left_out.values);
    }
}

/// A device-state series is in amperes wherever the output layer reads its
/// parameter as a current: a lead current by its spelling (`@q1[ic]`), and a
/// metered terminal current whatever the length of its label (`@x1[igs]`,
/// whose `x1:igs` is a solved branch). Any other parameter declares no unit.
#[test]
fn device_states_carry_the_unit_of_a_current_parameter() {
    fn units(document: &AnalysisResultDocument, device: &str) -> Vec<(String, Option<SignalUnit>)> {
        document
            .device_states()
            .iter()
            .find(|state| state.device_name() == device)
            .expect("device state")
            .parameters()
            .iter()
            .map(|parameter| (parameter.name.clone(), parameter.unit.clone()))
            .collect()
    }
    let named = |pairs: &[(&str, Option<SignalUnit>)]| {
        pairs
            .iter()
            .map(|(name, unit)| ((*name).to_owned(), unit.clone()))
            .collect::<Vec<_>>()
    };

    let mut op = operating_point_result();
    op.branch_names.push("x1:igs".to_owned());
    op.branch_currents.push(2.0e-6);
    let report = DeviceOpReport {
        entries: vec![
            DeviceOpEntry::new(
                "Q1".to_owned(),
                OpLabel::BJT,
                Some(OpLabel::ACTIVE),
                vec![(OpLabel::IC, 1.0e-3), (OpLabel::GM, 4.0e-2)],
            ),
            DeviceOpEntry::new(
                "X1".to_owned(),
                OpLabel::MOSFET,
                None,
                vec![(OpLabel::IGS, 2.0e-6), (OpLabel::IGD, 0.0)],
            ),
        ],
    };
    let document = AnalysisResultDocument::from_operating_point(
        instance(AnalysisKind::Op),
        &op,
        Some(&report),
    )
    .expect("the point projects")
    .build()
    .expect("the document builds");
    assert_eq!(
        units(&document, "Q1"),
        named(&[("ic", Some(SignalUnit::Ampere)), ("gm", None)])
    );
    assert_eq!(
        units(&document, "X1"),
        named(&[("igs", Some(SignalUnit::Ampere)), ("igd", None)]),
        "only the metered terminal is a solved branch"
    );
    let json = document.to_json().expect("the document serializes");
    assert_eq!(AnalysisResultDocument::from_json(&json).unwrap(), document);

    let mut tran = transient_result();
    tran.branch_names.push("X1:IOUT".to_owned());
    tran.branch_currents.push(vec![0.0, 1.0e-6, 2.0e-6]);
    tran.device_op_traces.push(TransientDeviceOpTrace {
        device_name: "X1".to_owned(),
        parameter: "iout".to_owned(),
        values: vec![0.0, 1.0e-6, 2.0e-6],
    });
    let document = AnalysisResultDocument::from_transient(
        instance(AnalysisKind::Tran),
        &tran,
        None,
        Vec::new(),
    )
    .expect("the trace projects")
    .build()
    .expect("the document builds");
    assert_eq!(units(&document, "M1"), named(&[("gm", None)]));
    assert_eq!(
        units(&document, "X1"),
        named(&[("iout", Some(SignalUnit::Ampere))])
    );
}

#[test]
fn noise_document_records_an_absent_contributor_without_zero_filling() {
    let document = document_for(AnalysisResultKind::Noise);
    let onoise = document
        .signals()
        .iter()
        .find(|signal| signal.descriptor().canonical_name() == "onoise_spectrum")
        .expect("output noise density");
    assert_eq!(
        onoise.descriptor().unit(),
        &SignalUnit::Custom("V^2/Hz".to_owned())
    );
    assert_eq!(
        onoise.values(),
        &SeriesValues::Real {
            samples: vec![Some(4.0e-18), Some(2.0e-18)]
        }
    );

    let ResultPayload::Noise(payload) = document.payload() else {
        panic!("noise payload");
    };
    assert_eq!(payload.mechanisms_unavailable, ["x1"]);
    let contribution = &payload.contributions[0];
    assert_eq!(contribution.identity.device, "r1");
    assert_eq!(contribution.mechanism_kind, NoiseMechanismTag::Thermal);
    assert_eq!(
        contribution.output_contribution,
        vec![Some(4.0e-18), None],
        "a contributor that stops reporting must be absent, never zero"
    );
}

/// A generated model's two unlabelled noise calls on one branch share their
/// mechanism's identity; the document reports their sum under it, once.
#[test]
fn noise_document_sums_a_repeated_mechanism_under_its_identity() {
    let mut points = noise_points();
    points.truncate(1);
    let flicker = |output: f64, percentage: f64| NoiseContribution {
        identity: NoiseSourceIdentity::mechanism("q1", "flicker_b2_e1"),
        noise_type: NoiseSourceType::Flicker,
        output_contribution: output,
        input_contribution: output * 2.0,
        percentage,
    };
    points[0].contribution_catalog = vec![NoiseSourceIdentity::mechanism("q1", "flicker_b2_e1")];
    points[0].contributions = vec![flicker(3.0e-18, 75.0), flicker(1.0e-18, 25.0)];
    let document = AnalysisResultDocument::from_noise(instance(AnalysisKind::Noise), &points)
        .unwrap()
        .build()
        .unwrap();
    let ResultPayload::Noise(payload) = document.payload() else {
        panic!("noise payload");
    };
    let [contribution] = &payload.contributions[..] else {
        panic!("one contributor: {:?}", payload.contributions);
    };
    assert_eq!(contribution.output_contribution, vec![Some(4.0e-18)]);
    assert_eq!(contribution.input_contribution, vec![Some(8.0e-18)]);
    assert_eq!(contribution.percentage, vec![Some(100.0)]);
}

#[test]
fn s_parameter_and_port_noise_documents_carry_port_identity() {
    let document = document_for(AnalysisResultKind::SParameters);
    assert_eq!(
        samples_of(&document, "s(1,1)"),
        SeriesValues::Complex {
            samples: vec![Some(ComplexSample::new(0.1, -0.2))]
        }
    );
    let ResultPayload::Sp(payload) = document.payload() else {
        panic!("S-parameter payload");
    };
    assert_eq!(payload.reference_impedance, 50.0);
    assert_eq!(payload.ports[0].node_positive, "in");
    assert_eq!(payload.ports[0].node_negative, "0");

    let port_noise = document_for(AnalysisResultKind::PortNoise);
    assert_eq!(port_noise.analysis().kind(), AnalysisKind::Sp);
    let ResultPayload::PortNoise(payload) = port_noise.payload() else {
        panic!("port-noise payload");
    };
    assert_eq!(payload.port_count, 1);
    let entry = port_noise
        .signals()
        .iter()
        .find(|signal| signal.descriptor().canonical_name() == "cy(1,1)")
        .expect("correlation entry");
    assert_eq!(
        entry.descriptor().unit(),
        &SignalUnit::Custom("A^2/Hz".to_owned())
    );
}

#[test]
fn distortion_document_keeps_product_identity_and_order() {
    let document = document_for(AnalysisResultKind::Distortion);
    let ResultPayload::Distortion(payload) = document.payload() else {
        panic!("distortion payload");
    };
    assert_eq!(payload.f2_over_f1, Some(0.9));
    assert_eq!(payload.products.len(), 1);
    assert_eq!(payload.products[0].product.label(), "2f1-f2");
    assert_eq!(payload.products[0].order, 3);
    assert_eq!(payload.products[0].frequencies, vec![1.1e3]);

    let qualifiers = document
        .signals()
        .iter()
        .filter_map(ResultSignal::qualifier)
        .cloned()
        .collect::<Vec<_>>();
    assert!(
        qualifiers.contains(&SeriesQualifier::DistortionFundamental {
            tone: DistortionTone::F1
        })
    );
    assert!(
        qualifiers.contains(&SeriesQualifier::DistortionFundamental {
            tone: DistortionTone::F2
        })
    );
    assert!(qualifiers.contains(&SeriesQualifier::DistortionProduct {
        product: DistortionProductTag::ThirdOrderDifference
    }));
    // Same node name, three different responses: the qualifier is what keeps
    // them distinct.
    assert_eq!(
        document
            .signals()
            .iter()
            .filter(|signal| signal.descriptor().canonical_name() == "v(out)")
            .count(),
        3
    );
}

#[test]
fn stability_document_carries_typed_margins_and_nyquist() {
    let document = document_for(AnalysisResultKind::Stability);
    assert_eq!(
        scalar_of(&document, "gain_margin_db").unit(),
        Some(&SignalUnit::Custom("dB".to_owned()))
    );
    assert_eq!(
        scalar_of(&document, "gain_margin_db").value(),
        &ScalarValue::Real {
            value: Some(-20.0 * 0.25_f64.log10())
        }
    );
    assert_eq!(
        scalar_of(&document, "phase_margin_degrees").unit(),
        Some(&SignalUnit::Degree)
    );
    assert_eq!(
        scalar_of(&document, "unity_gain_crossovers").value(),
        &ScalarValue::Count { value: 1 }
    );
    let ResultPayload::Stb(payload) = document.payload() else {
        panic!("stability payload");
    };
    assert_eq!(payload.warnings, ["synthetic warning"]);
    assert_eq!(payload.nyquist.len(), 1);
    assert_eq!(payload.nyquist[0].real, 10.0);
}

#[test]
fn sensitivity_transfer_and_pole_zero_documents_have_no_series() {
    let sensitivity = document_for(AnalysisResultKind::Sensitivity);
    assert_eq!(sensitivity.point_count(), 0);
    assert!(sensitivity.signals().is_empty());
    let ResultPayload::Sensitivity(payload) = sensitivity.payload() else {
        panic!("sensitivity payload");
    };
    assert_eq!(payload.entries[0].vector_name, "R1");
    assert_eq!(
        payload.entries[0].element_kind,
        SensitivityElementTag::Resistor
    );
    assert_eq!(payload.entries[0].absolute, -2.5e-4);

    let transfer = document_for(AnalysisResultKind::TransferFunction);
    assert_eq!(
        scalar_of(&transfer, "input_impedance").unit(),
        Some(&SignalUnit::Ohm)
    );

    let pole_zero = document_for(AnalysisResultKind::PoleZero);
    let ResultPayload::PoleZero(payload) = pole_zero.payload() else {
        panic!("pole-zero payload");
    };
    assert_eq!(payload.poles, vec![ComplexSample::new(-1.0e6, 0.0)]);
    assert!(payload.zeros.is_empty());
    assert!(
        payload
            .to_pole_evidence()
            .is_some_and(|evidence| evidence.is_qualified())
    );
    assert_eq!(payload.zero_evidence, RootSetEvidenceDocument::NotRequested);
    assert_eq!(payload.dc_gain, Some(1.0));
}

#[test]
fn sensitivity_availability_survives_document_round_trip_and_rejects_unqualified_zeros() {
    use crate::analysis::{SensitivityUnavailability as Reason, SensitivityValue};
    for (nominal, derivative, output, expected) in [
        (
            0.0,
            1.0,
            0.0,
            SensitivityValue::unavailable(Reason::ZeroOutput),
        ),
        (
            1e200,
            1e200,
            1.0,
            SensitivityValue::unavailable(Reason::OutOfRange),
        ),
        (
            1e-200,
            1e-200,
            1.0,
            SensitivityValue::unavailable(Reason::OutOfRange),
        ),
        (1e200, 1e200, 1e200, SensitivityValue::Available(1e200)),
    ] {
        let document = AnalysisResultDocument::from_parameter_sensitivity(
            instance(AnalysisKind::Sensitivity),
            "V(out)",
            output,
            SignalUnit::Volt,
            "p",
            nominal,
            derivative,
        )
        .unwrap()
        .build()
        .unwrap();
        let ResultPayload::Sensitivity(payload) = document.payload() else {
            panic!("sensitivity payload");
        };
        assert_eq!(payload.entries[0].absolute, derivative);
        assert_eq!(payload.entries[0].normalized, expected);
        let json = document.to_json().unwrap();
        assert_eq!(AnalysisResultDocument::from_json(&json).unwrap(), document);
        let mut raw: serde_json::Value = serde_json::from_str(&json).unwrap();
        if expected.reason().is_some() {
            raw["payload"]["entries"][0]["normalized"] = serde_json::json!(0.0);
            assert!(AnalysisResultDocument::from_json(&raw.to_string()).is_err());
        }
    }
}

/// A design-parameter row is an ordinary entry of the version-8 document: it
/// is tagged `parameter`, named `PARAM:<NAME>`, and survives the round trip
/// beside the device rows of the same study. No field was added to carry it.
#[test]
fn a_sens_document_tags_a_design_parameter_as_a_parameter() {
    use crate::analysis::sensitivity::{AcSensitivity, AcSensitivityResult, SensitivityValue};

    let mut dc = sensitivity_result();
    dc.add(Sensitivity::new_named(
        "PARAM:RLOAD",
        "RLOAD",
        ElementType::DesignParameter,
        "RLOAD",
        1.0e3,
        -2.5e-4,
        0.5,
    ));
    let document =
        AnalysisResultDocument::from_sensitivity(instance(AnalysisKind::Sensitivity), &dc)
            .unwrap()
            .build()
            .unwrap();
    assert_eq!(document.schema_version(), ANALYSIS_RESULT_DOCUMENT_VERSION);
    let json = document.to_json().unwrap();
    assert_eq!(AnalysisResultDocument::from_json(&json).unwrap(), document);
    let raw: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(raw["payload"]["entries"][1]["vectorName"], "PARAM:RLOAD");
    assert_eq!(raw["payload"]["entries"][1]["elementKind"], "parameter");
    assert_eq!(raw["payload"]["entries"][1]["parameter"], "RLOAD");
    assert_eq!(
        ElementType::from(SensitivityElementTag::Parameter),
        ElementType::DesignParameter
    );

    let trace = |vector_name: &str, element_type| AcSensitivity {
        vector_name: vector_name.to_owned(),
        element: "RLOAD".to_owned(),
        element_type,
        parameter: "RLOAD".to_owned(),
        nominal_value: 1.0e3,
        absolute: vec![Complex64::new(-2.5e-4, 0.0)],
        normalized: vec![SensitivityValue::Available(Complex64::new(-0.5, 0.0))],
        magnitude: vec![SensitivityValue::Available(-2.5e-4)],
        phase: vec![SensitivityValue::Available(0.0)],
    };
    let ac = AcSensitivityResult {
        output: "V(out)".to_owned(),
        output_unit: SignalUnit::Volt,
        frequencies: vec![1.0e3],
        output_values: vec![Complex64::new(0.5, 0.0)],
        sensitivities: vec![
            trace("R1", ElementType::Resistor),
            trace("PARAM:RLOAD", ElementType::DesignParameter),
        ],
    };
    let document =
        AnalysisResultDocument::from_ac_sensitivity(instance(AnalysisKind::Sensitivity), &ac)
            .unwrap()
            .build()
            .unwrap();
    assert_eq!(document.schema_version(), ANALYSIS_RESULT_DOCUMENT_VERSION);
    let json = document.to_json().unwrap();
    assert_eq!(AnalysisResultDocument::from_json(&json).unwrap(), document);
    let raw: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(raw["payload"]["acEntries"][1]["vectorName"], "PARAM:RLOAD");
    assert_eq!(raw["payload"]["acEntries"][1]["elementKind"], "parameter");
}

/// The single-parameter probe names its row the way a `.SENS` card names the
/// same design parameter, so one reader serves both documents.
#[test]
fn a_probed_design_parameter_is_named_as_a_sens_card_names_it() {
    let document = AnalysisResultDocument::from_parameter_sensitivity(
        instance(AnalysisKind::Sensitivity),
        "V(out)",
        0.5,
        SignalUnit::Volt,
        "bias",
        2.0,
        -0.25,
    )
    .unwrap()
    .build()
    .unwrap();
    let ResultPayload::Sensitivity(payload) = document.payload() else {
        panic!("sensitivity payload");
    };
    assert_eq!(payload.entries[0].vector_name, "PARAM:BIAS");
    assert_eq!(payload.entries[0].element, "BIAS");
    assert_eq!(payload.entries[0].parameter, "BIAS");
    assert_eq!(
        payload.entries[0].element_kind,
        SensitivityElementTag::Parameter
    );
}

#[test]
fn incomplete_fft_documents_preserve_status_without_spectral_data() {
    use crate::engine::TransientFftStatus;
    let mut result = transient_fft_result();
    result.status = TransientFftStatus::IncompleteHistory {
        available_start: 0.0,
        available_stop: 1e-4,
    };
    result.bins.clear();
    result.metrics = None;
    let document = AnalysisResultDocument::from_transient_fft(
        instance(AnalysisKind::Fft),
        instance(AnalysisKind::Tran),
        SignalUnit::Volt,
        &result,
    )
    .unwrap()
    .build()
    .unwrap();
    assert_eq!(document.point_count(), 0);
    assert!(document.axes().is_empty());
    assert!(document.signals().is_empty());
    let json = document.to_json().unwrap();
    assert_eq!(AnalysisResultDocument::from_json(&json).unwrap(), document);
    let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
    value["payload"].as_object_mut().unwrap().remove("status");
    assert!(AnalysisResultDocument::from_json(&value.to_string()).is_err());
    result.status = TransientFftStatus::IncompleteHistory {
        available_start: 0.0,
        available_stop: 1e-3,
    };
    assert!(
        AnalysisResultDocument::from_transient_fft(
            instance(AnalysisKind::Fft),
            instance(AnalysisKind::Tran),
            SignalUnit::Volt,
            &result,
        )
        .is_err(),
        "an available record must not be labeled incomplete"
    );
}

#[test]
fn fourier_and_fft_documents_name_their_parent_transient() {
    let fourier = document_for(AnalysisResultKind::Fourier);
    assert_eq!(
        fourier.parent_analysis().map(AnalysisInstanceId::kind),
        Some(AnalysisKind::Tran)
    );
    assert_eq!(fourier.axes().len(), 2);
    assert_eq!(
        fourier.axes()[0].values(),
        &AxisValues::Integer { values: vec![0, 1] }
    );
    assert_eq!(
        scalar_of(&fourier, "total_harmonic_distortion").value(),
        &ScalarValue::Real { value: Some(1.25) }
    );

    let fft = document_for(AnalysisResultKind::Fft);
    assert_eq!(
        fft.parent_analysis().map(AnalysisInstanceId::kind),
        Some(AnalysisKind::Tran)
    );
    let ResultPayload::Fft(payload) = fft.payload() else {
        panic!("FFT payload");
    };
    assert_eq!(payload.window, FftWindowTag::Hann);
    assert_eq!(payload.window_name, "HANN");
    assert_eq!(
        payload.coefficient_format,
        FftCoefficientFormatTag::Unnormalized
    );
    assert_eq!(payload.sample_count, 4);
    let metrics = payload.metrics.as_ref().expect("FFT metrics");
    assert_eq!(metrics.sfdr_spur_bin, Some(1));
    assert_eq!(metrics.largest_harmonics.len(), 1);
    assert_eq!(
        samples_of(&fft, "spectrum"),
        SeriesValues::Complex {
            samples: vec![
                Some(ComplexSample::new(0.01, 0.0)),
                Some(ComplexSample::new(0.0, -1.0)),
                Some(ComplexSample::new(0.0, 0.0)),
            ]
        }
    );
}

#[test]
fn monte_carlo_pss_pac_and_pnoise_documents_keep_their_typed_payloads() {
    let monte_carlo = document_for(AnalysisResultKind::MonteCarlo);
    let ResultPayload::MonteCarlo(payload) = monte_carlo.payload() else {
        panic!("Monte Carlo payload");
    };
    assert_eq!(payload.statistics[0].name, "V(out)");
    assert_eq!(
        payload.statistics[0].samples,
        vec![Some(0.9), Some(1.0), Some(1.1)]
    );
    assert_eq!(payload.statistics[0].minimum, Some(0.9));
    assert_eq!(
        scalar_of(&monte_carlo, "completed_runs").value(),
        &ScalarValue::Count { value: 3 }
    );

    let pss = document_for(AnalysisResultKind::Pss);
    assert_eq!(pss.axes()[0].unit(), &SignalUnit::Second);
    assert_eq!(
        samples_of(&pss, "i(v1)"),
        SeriesValues::Real {
            samples: vec![Some(0.0), Some(-1e-3), Some(0.0)],
        }
    );
    assert_eq!(
        pss.signals()
            .iter()
            .find(|signal| signal.descriptor().canonical_name() == "i(v1)")
            .unwrap()
            .descriptor()
            .unit(),
        &SignalUnit::Ampere
    );
    assert_eq!(
        scalar_of(&pss, "period").value(),
        &ScalarValue::Real {
            value: Some(1.0e-6)
        }
    );

    let pac = document_for(AnalysisResultKind::Pac);
    let ResultPayload::Pac(payload) = pac.payload() else {
        panic!("PAC payload");
    };
    assert_eq!(payload.sideband_minimum, -1);
    assert_eq!(payload.sideband_maximum, 1);
    assert_eq!(payload.sidebands.len(), 3);
    let sideband_qualifiers = pac
        .signals()
        .iter()
        .filter_map(ResultSignal::qualifier)
        .cloned()
        .collect::<Vec<_>>();
    assert!(sideband_qualifiers.contains(&SeriesQualifier::PacSideband { sideband: -1 }));
    assert!(sideband_qualifiers.contains(&SeriesQualifier::PacSideband { sideband: 1 }));

    let pxf = document_for(AnalysisResultKind::Pxf);
    let ResultPayload::Pxf(payload) = pxf.payload() else {
        panic!("PXF payload");
    };
    assert_eq!(payload.input_sideband, 1);
    assert_eq!(payload.output_sideband, 0);
    assert_eq!(payload.max_sideband, 1);
    assert_eq!(payload.input_source, "V1");
    assert_eq!(payload.output_node, "OUT");
    // Group delay is one shorter than the sweep and carries its own abscissa,
    // which is why it is a payload table and not a signal.
    assert_eq!(payload.group_delay.len(), pxf.point_count() - 1);
    assert_eq!(pxf.axes()[0].unit(), &SignalUnit::Hertz);
    assert!(
        pxf.signals()
            .iter()
            .filter_map(ResultSignal::qualifier)
            .any(|qualifier| *qualifier
                == SeriesQualifier::PxfConversion {
                    input: 1,
                    output: 0
                }),
        "the transfer names the ordered sideband pair it was measured over"
    );
    // The four curve metrics the Studio's own route drops.
    for name in [
        "peak_gain_db",
        "peak_gain_frequency",
        "bandwidth_3db",
        "unity_gain_frequency",
    ] {
        assert!(
            matches!(
                scalar_of(&pxf, name).value(),
                ScalarValue::Real { value: Some(_) }
            ),
            "{name} resolves to a number on a curve that has the feature"
        );
    }

    let pstb = document_for(AnalysisResultKind::Pstb);
    let ResultPayload::Pstb(payload) = pstb.payload() else {
        panic!("PSTB payload");
    };
    assert_eq!(payload.probe_instance, "L1");
    assert_eq!(payload.probe_state_index, Some(1));
    assert_eq!(payload.stability_classification, PstbStabilityTag::Stable);
    assert_eq!(payload.num_unstable, 0);
    assert_eq!(payload.modes.len(), 2);
    assert_eq!(pstb.point_count(), payload.modes.len());
    assert_eq!(pstb.axes()[0].unit(), &SignalUnit::Dimensionless);
    assert_eq!(
        pstb.axes()[0].values(),
        &AxisValues::Real {
            values: vec![1.0, 2.0]
        }
    );
    assert_eq!(
        samples_of(&pstb, "multiplier_magnitude"),
        SeriesValues::Real {
            samples: vec![Some(0.5), Some(0.25)]
        }
    );
    assert_eq!(
        samples_of(&pstb, "probe_mode_participation"),
        SeriesValues::Real {
            samples: vec![Some(0.0), Some(1.0)]
        }
    );
    assert_eq!(
        scalar_of(&pstb, "converged").value(),
        &ScalarValue::Boolean { value: true }
    );
    assert_eq!(
        scalar_of(&pstb, "num_unstable").value(),
        &ScalarValue::Count { value: 0 }
    );

    let pnoise = document_for(AnalysisResultKind::PNoise);
    let ResultPayload::PNoise(payload) = pnoise.payload() else {
        panic!("PNoise payload");
    };
    assert_eq!(payload.output_node, "out");
    assert_eq!(payload.contributors[0].name, "R1");
    assert_eq!(
        payload.jitter_bandwidth,
        Some(PNoiseBandwidth {
            start: 1.0e3,
            stop: 1.0e6
        })
    );
    assert_eq!(
        scalar_of(&pnoise, "rms_jitter").unit(),
        Some(&SignalUnit::Second)
    );
}

#[test]
fn harmonic_balance_document_keeps_reactive_spectra_and_harmonic_axes() {
    let source = harmonic_balance_result();
    let document = document_for(AnalysisResultKind::HarmonicBalance);
    assert_eq!(document.point_count(), source.harmonic_frequencies.len());
    assert_eq!(
        document.axes()[1].values(),
        &AxisValues::Real {
            values: source.harmonic_frequencies.clone()
        }
    );
    assert_eq!(
        samples_of(&document, "v(out)"),
        SeriesValues::Complex {
            samples: source.spectral_voltages[0]
                .coefficients
                .iter()
                .map(|value| Some(ComplexSample::from(*value)))
                .collect()
        }
    );
    assert_eq!(
        samples_of(&document, "i(v1)"),
        SeriesValues::Complex {
            samples: source.mna_branch_currents[0]
                .coefficients
                .iter()
                .map(|value| Some(ComplexSample::from(*value)))
                .collect()
        }
    );
    let ResultPayload::Hb(payload) = document.payload() else {
        panic!("HB payload");
    };
    assert_eq!(payload.tones, ["f0"]);
    assert_eq!(payload.reactive_spectra[0].device_name, "c1");
    assert_eq!(
        payload.reactive_spectra[0].kind,
        HbReactiveKindTag::Capacitor
    );
    assert!(payload.reactive_spectra[0].dc_current_is_exact);
}

#[test]
fn envelope_document_carries_carrier_state_and_continued_transient() {
    let source = envelope_result();
    let document = document_for(AnalysisResultKind::Envelope);
    assert_eq!(document.result_kind(), AnalysisResultKind::Envelope);
    assert_eq!(
        document.point_count(),
        source.continued_transient().time.len()
    );
    let ResultPayload::Envelope(payload) = document.payload() else {
        panic!("envelope payload");
    };
    assert_eq!(
        payload.continuation.guarantee,
        EnvelopeGuaranteeTag::ExactLinearRcMnaV1
    );
    assert_eq!(payload.continuation.slow_time_duration, 600.0e-9);
    assert_eq!(payload.continuation.slow_time_max_step, 10.0e-9);
    assert_eq!(payload.continuation.carrier_harmonics, 4);
    assert_eq!(
        payload.continuation.canonical_frozen_sources,
        source.state().canonical_frozen_sources()
    );
    assert_eq!(
        payload.carrier.harmonic_frequencies,
        source.carrier().harmonic_frequencies
    );
    assert!(!payload.carrier.node_spectra.is_empty());
    assert_eq!(payload.transient.step_sizes.len(), document.point_count());
}

#[test]
fn envelope_runner_composes_the_two_authenticated_halves() {
    let netlist = envelope_deck();
    let engine = Engine::new(SimulationConfig::default());
    let config = HbConfig::new(1.0e6).with_harmonics(4);
    let composed = engine
        .run_envelope_with_abort(
            &netlist,
            config.clone(),
            &["Vmod".to_owned()],
            600.0e-9,
            10.0e-9,
            &NoAbort,
        )
        .expect("envelope run completes");
    let (carrier, state) = engine
        .run_hb_envelope_continuation_state_with_abort(
            &netlist,
            config.clone(),
            &["Vmod".to_owned()],
            &crate::NoAbort,
        )
        .expect("carrier solve");
    let (transient, _) = engine
        .run_tran_from_hb_envelope_state_with_abort(
            &netlist,
            &config,
            &["Vmod".to_owned()],
            &state,
            600.0e-9,
            10.0e-9,
            &crate::NoAbort,
        )
        .expect("continuation");
    assert_eq!(
        composed.carrier().spectral_voltages.len(),
        carrier.result.spectral_voltages.len()
    );
    assert_eq!(composed.continued_transient().time, transient.time);
    assert_eq!(composed.time_origin(), state.time_origin());
}

//=============================================================================
// Version, shape, and encoding contracts
//=============================================================================

#[test]
fn any_other_version_is_rejected_before_any_field_is_decoded() {
    let document = document_for(AnalysisResultKind::Ac);
    let json = document.to_json().expect("encode");
    for other in [
        ANALYSIS_RESULT_DOCUMENT_VERSION - 1,
        ANALYSIS_RESULT_DOCUMENT_VERSION + 1,
    ] {
        let wire = json.replace(
            &format!("\"schemaVersion\":{ANALYSIS_RESULT_DOCUMENT_VERSION}"),
            &format!("\"schemaVersion\":{other}"),
        );
        assert_ne!(wire, json, "the version field must be present");
        // Also add a field this build has never seen, so a decoder that got
        // past the version check would fail with an unknown-field error instead.
        let wire = wire.replacen('{', "{\"futureField\":true,", 1);
        assert_eq!(
            AnalysisResultDocument::from_json(&wire),
            Err(ResultDocumentError::UnsupportedVersion {
                found: other,
                current: ANALYSIS_RESULT_DOCUMENT_VERSION,
            })
        );
    }

    let wrong_schema = json.replace(ANALYSIS_RESULT_DOCUMENT_SCHEMA, "rspice-something-else");
    assert!(matches!(
        AnalysisResultDocument::from_json(&wrong_schema),
        Err(ResultDocumentError::WrongSchema { .. })
    ));
}

#[test]
fn a_combined_pstb_current_projection_survives_persistence() {
    let (mut card, mut stability) = pstb_measurement();
    stability.probe_instance = "L3".to_owned();
    stability.probe_state_index = None;
    stability.probe_state_projection = vec![(0, 1.0), (1, -1.0)];
    stability
        .probe_participation
        .fill(std::f64::consts::FRAC_1_SQRT_2);
    let mismatched =
        AnalysisResultDocument::from_pstb(instance(AnalysisKind::Pstb), &card, &stability);
    assert!(
        mismatched
            .unwrap_err()
            .to_string()
            .contains("spectrum was measured at")
    );
    // Probe spelling is case-insensitive, while the result retains its canonical name.
    card.probe_instance = "l3".to_owned();
    let document =
        AnalysisResultDocument::from_pstb(instance(AnalysisKind::Pstb), &card, &stability)
            .unwrap()
            .build()
            .unwrap();
    let json = document.to_json().unwrap();
    let restored = AnalysisResultDocument::from_json(&json).unwrap();
    assert_eq!(restored, document);
    let ResultPayload::Pstb(payload) = restored.payload() else {
        panic!("the PSTB fixture must retain a PSTB payload")
    };
    assert_eq!(payload.probe_state_index, None);
    assert_eq!(payload.probe_state_projection, [(0, 1.0), (1, -1.0)]);
    assert_eq!(
        samples_of(&restored, "probe_mode_participation"),
        SeriesValues::Real {
            samples: vec![Some(std::f64::consts::FRAC_1_SQRT_2); 2]
        }
    );
}

#[test]
fn malformed_pstb_projections_are_refused_at_validation_and_decode() {
    for (index, projection) in [
        (None, vec![]),
        (Some(1), vec![(0, 1.0)]),
        (Some(0), vec![(0, 0.0)]),
        (Some(2), vec![(2, 1.0)]),
        (Some(2), vec![]),
        (None, vec![(0, 1.0), (0, -1.0)]),
        (None, vec![(1, 1.0), (0, -1.0)]),
        (None, vec![(0, 1.0), (2, -1.0)]),
        (Some(0), vec![(0, 1.0), (1, -1.0)]),
    ] {
        let mut document = document_for(AnalysisResultKind::Pstb);
        let ResultPayload::Pstb(payload) = &mut document.payload else {
            panic!("the PSTB fixture must retain a PSTB payload")
        };
        payload.probe_state_index = index;
        payload.probe_state_projection = projection;
        assert!(matches!(
            document.validate(),
            Err(ResultDocumentError::Malformed {
                location: "PSTB probe projection",
                ..
            })
        ));
        let wire = serde_json::to_string(&document).unwrap();
        assert!(matches!(
            AnalysisResultDocument::from_json(&wire),
            Err(ResultDocumentError::Malformed {
                location: "PSTB probe projection",
                ..
            })
        ));
    }
    for weight in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut document = document_for(AnalysisResultKind::Pstb);
        let ResultPayload::Pstb(payload) = &mut document.payload else {
            panic!("the PSTB fixture must retain a PSTB payload")
        };
        payload.probe_state_projection = vec![(1, weight)];
        assert!(document.validate().is_err());
    }
}

#[test]
fn an_hdl_source_map_round_trips() {
    let mut document = document_for(AnalysisResultKind::Transient);
    let ResultPayload::Tran(payload) = &mut document.payload else {
        panic!("the transient fixture carries a transient payload");
    };
    payload.digital_traces = vec![DigitalEventTrace {
        node_name: "xtb.ok".to_owned(),
        points: Vec::new(),
        hdl_time_precision: Some(1e-12),
    }];
    let line = |line| HdlSourceLineDocument {
        file: "tb.vams".to_owned(),
        line,
    };
    payload.hdl_sources = vec![HdlSourceDocument {
        trace: "xtb.ok".to_owned(),
        instance: "xtb".to_owned(),
        identifier: "ok".to_owned(),
        declaration: Some(line(12)),
        drivers: vec![
            HdlDriverDocument {
                scope: "xtb".to_owned(),
                kind: HdlDriverKindTag::Initial,
                source: Some(line(32)),
            },
            HdlDriverDocument {
                scope: "xtb".to_owned(),
                kind: HdlDriverKindTag::Always,
                source: None,
            },
        ],
    }];
    let json = document.to_json().expect("encode");
    assert!(json.contains(
        r#""hdlSources":[{"trace":"xtb.ok","instance":"xtb","identifier":"ok","declaration":{"file":"tb.vams","line":12},"drivers":[{"scope":"xtb","kind":"initial","source":{"file":"tb.vams","line":32}},{"scope":"xtb","kind":"always"}]}]"#
    ));
    let decoded = AnalysisResultDocument::from_json(&json).expect("the current version carries it");
    assert_eq!(decoded, document);
}

#[test]
fn an_hdl_source_naming_no_trace_of_the_result_is_refused() {
    let mut document = document_for(AnalysisResultKind::Transient);
    let ResultPayload::Tran(payload) = &mut document.payload else {
        panic!("the transient fixture carries a transient payload");
    };
    payload.hdl_sources = vec![HdlSourceDocument {
        trace: "xtb.gone".to_owned(),
        instance: "xtb".to_owned(),
        identifier: "gone".to_owned(),
        declaration: None,
        drivers: Vec::new(),
    }];
    let error = document.validate().expect_err("no trace is named so");
    let ResultDocumentError::Malformed { location, detail } = error else {
        panic!("an unanchored entry is malformed");
    };
    assert_eq!(location, "HDL source trace");
    assert!(detail.contains("'xtb.gone'"), "{detail}");
}

#[test]
fn an_empty_bus_table_leaves_no_trace_in_the_encoding() {
    // The field is skipped when empty, so a document with no bus carries no key.
    let json = document_for(AnalysisResultKind::Transient)
        .to_json()
        .expect("encode");
    assert!(!json.contains("digitalBuses"), "{json}");
}

#[test]
fn a_bus_is_judged_against_the_traces_it_declares_over() {
    let bus = |members: Vec<String>| DigitalEventBus {
        name: "D".to_owned(),
        msb: 1,
        lsb: 0,
        members,
        source: DigitalBusSourceTag::Schematic,
    };
    let with_bus = |traces: Vec<DigitalEventTrace>, buses: Vec<DigitalEventBus>| {
        let mut document = document_for(AnalysisResultKind::Transient);
        let ResultPayload::Tran(payload) = &mut document.payload else {
            panic!("the transient fixture carries a transient payload");
        };
        payload.digital_traces = traces;
        payload.digital_buses = buses;
        document.validate()
    };
    let trace = |name: &str| DigitalEventTrace {
        node_name: name.to_owned(),
        points: Vec::new(),
        hdl_time_precision: None,
    };

    assert_eq!(
        with_bus(
            vec![trace("d1"), trace("d0")],
            vec![bus(vec!["d1".to_owned(), "d0".to_owned()])]
        ),
        Ok(())
    );

    let error = with_bus(
        vec![trace("d1")],
        vec![bus(vec!["d1".to_owned(), "d0".to_owned()])],
    )
    .expect_err("a member with no trace cannot say what the bus held");
    let ResultDocumentError::Malformed { location, detail } = error else {
        panic!("a bus over a missing trace is malformed");
    };
    assert_eq!(location, "transient digital buses");
    assert!(detail.contains("d0"), "{detail}");
}

#[test]
fn an_unknown_field_at_the_current_version_is_rejected() {
    let json = document_for(AnalysisResultKind::Ac)
        .to_json()
        .expect("encode");
    let tampered = json.replacen('{', "{\"unexpected\":1,", 1);
    assert!(matches!(
        AnalysisResultDocument::from_json(&tampered),
        Err(ResultDocumentError::Json(_))
    ));
}

fn real_signal(name: &str, samples: Vec<Option<f64>>) -> ResultSignal {
    ResultSignal::new(
        SignalDescriptor::new(
            format!("v({name})"),
            format!("V({name})"),
            crate::execution::SignalKind::Voltage,
            SignalUnit::Volt,
            SignalValueType::Real,
            crate::execution::SignalShape::Vector,
            crate::execution::SignalOwner::Node(name.to_owned()),
        )
        .expect("descriptor"),
        None,
        SeriesAvailability::Available,
        SeriesValues::Real { samples },
    )
    .expect("signal")
}

fn two_point_axis() -> ResultAxis {
    ResultAxis::new(
        "time",
        "Time",
        ResultAxisKind::Time,
        SignalUnit::Second,
        AxisValues::Real {
            values: vec![0.0, 1.0],
        },
    )
    .expect("axis")
}

#[test]
fn a_series_whose_length_disagrees_with_the_point_count_is_rejected() {
    let error = AnalysisResultDocument::builder(
        instance(AnalysisKind::Tran),
        ResultPayload::Tran(TransientPayload {
            voltage_impulses: None,
            current_impulses: None,
            step_sizes: vec![0.0, 1.0],
            store_traces: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            fft_children: Vec::new(),
            compression: None,
        }),
        2,
    )
    .axis(two_point_axis())
    .signal(real_signal("out", vec![Some(0.0)]))
    .build()
    .expect_err("a short series must be rejected");
    assert!(matches!(
        error,
        ResultDocumentError::SeriesLength {
            expected: 2,
            actual: 1,
            ..
        }
    ));
}

#[test]
fn duplicate_signal_identities_are_rejected() {
    let error = AnalysisResultDocument::builder(
        instance(AnalysisKind::Ac),
        ResultPayload::Ac(AcPayload {}),
        2,
    )
    .axis(two_point_axis())
    .signal(real_signal("out", vec![Some(0.0), Some(1.0)]))
    .signal(real_signal("OUT", vec![Some(0.0), Some(1.0)]))
    .build()
    .expect_err("one canonical identity may appear once");
    assert!(matches!(
        error,
        ResultDocumentError::DuplicateSeries {
            location: "signal",
            ..
        }
    ));
}

#[test]
fn a_series_that_declares_absence_may_not_carry_samples() {
    let descriptor = SignalDescriptor::new(
        "v(out)",
        "V(out)",
        crate::execution::SignalKind::Voltage,
        SignalUnit::Volt,
        SignalValueType::Real,
        crate::execution::SignalShape::Vector,
        crate::execution::SignalOwner::Node("out".to_owned()),
    )
    .expect("descriptor");
    let error = ResultSignal::new(
        descriptor,
        None,
        SeriesAvailability::AbsentAtCoordinate,
        SeriesValues::Real {
            samples: vec![Some(1.0)],
        },
    )
    .expect_err("absence and samples cannot coexist");
    assert!(matches!(error, ResultDocumentError::Malformed { .. }));
}

#[test]
fn a_descriptor_that_disagrees_with_its_encoding_is_rejected() {
    let descriptor = SignalDescriptor::new(
        "v(out)",
        "V(out)",
        crate::execution::SignalKind::Voltage,
        SignalUnit::Volt,
        SignalValueType::Complex,
        crate::execution::SignalShape::Vector,
        crate::execution::SignalOwner::Node("out".to_owned()),
    )
    .expect("descriptor");
    let error = ResultSignal::new(
        descriptor,
        None,
        SeriesAvailability::Available,
        SeriesValues::Real {
            samples: vec![Some(1.0)],
        },
    )
    .expect_err("a complex descriptor cannot carry real samples");
    assert!(matches!(
        error,
        ResultDocumentError::SignalValueType {
            declared: SignalValueType::Complex,
            encoded: SignalValueType::Real,
            ..
        }
    ));
}

#[test]
fn a_non_finite_source_sample_is_rejected_with_its_signal_named() {
    let mut result = transient_result();
    result.voltages[0][1] = f64::INFINITY;
    let error = AnalysisResultDocument::from_transient(
        instance(AnalysisKind::Tran),
        &result,
        None,
        Vec::new(),
    )
    .expect_err("JSON cannot encode an infinity, so the projection must refuse");
    let ResultDocumentError::SourceResult { detail, .. } = &error else {
        panic!("expected a source-result error, got {error}");
    };
    assert!(detail.contains("out"), "{detail}");
}

#[test]
fn a_post_process_family_must_name_a_transient_parent() {
    let missing = AnalysisResultDocument::builder(
        instance(AnalysisKind::Fourier),
        ResultPayload::Fourier(FourierPayload {
            output: "V(out)".to_owned(),
        }),
        0,
    )
    .build()
    .expect_err("Fourier results derive from a transient");
    assert!(matches!(
        missing,
        ResultDocumentError::MissingParentAnalysis {
            result_kind: AnalysisResultKind::Fourier
        }
    ));

    let wrong = AnalysisResultDocument::builder(
        instance(AnalysisKind::Fourier),
        ResultPayload::Fourier(FourierPayload {
            output: "V(out)".to_owned(),
        }),
        0,
    )
    .parent_analysis(instance(AnalysisKind::Ac))
    .build()
    .expect_err("an AC parent is not a transient");
    assert!(matches!(
        wrong,
        ResultDocumentError::WrongParentAnalysis {
            expected: [AnalysisKind::Tran],
            found: AnalysisKind::Ac,
            ..
        }
    ));

    let unexpected = AnalysisResultDocument::from_operating_point(
        instance(AnalysisKind::Op),
        &operating_point_result(),
        None,
    )
    .expect("operating-point projection")
    .parent_analysis(instance(AnalysisKind::Tran))
    .build()
    .expect_err("an operating point is not a post-process");
    assert!(matches!(
        unexpected,
        ResultDocumentError::UnexpectedParentAnalysis { .. }
    ));
}

#[test]
fn a_small_signal_result_at_a_transient_state_names_the_transient() {
    let at_op = AnalysisResultDocument::from_ac(instance(AnalysisKind::Ac), &ac_points())
        .expect("AC projection")
        .build()
        .expect("an AC result at the operating point has no parent");
    assert_eq!(at_op.parent_analysis(), None);
    assert!(at_op.scalars().is_empty());

    let state_time = ResultScalar::new(
        "state_time",
        "State time",
        Some(SignalUnit::Second),
        ScalarValue::Real {
            value: Some(5.5e-4),
        },
    )
    .expect("a state time is a scalar");
    let at_state = AnalysisResultDocument::from_ac(instance(AnalysisKind::Ac), &ac_points())
        .expect("AC projection")
        .parent_analysis(instance(AnalysisKind::Tran))
        .scalar(state_time)
        .build()
        .expect("an AC result around a transient state");
    assert_eq!(
        at_state.parent_analysis(),
        Some(instance(AnalysisKind::Tran))
    );
    let [scalar] = at_state.scalars() else {
        panic!("one state_time scalar: {:?}", at_state.scalars())
    };
    assert_eq!(scalar.name(), "state_time");
    assert_eq!(scalar.unit(), Some(&SignalUnit::Second));
    assert_eq!(
        scalar.value(),
        &ScalarValue::Real {
            value: Some(5.5e-4)
        }
    );
    let decoded = AnalysisResultDocument::from_json(&at_state.to_json().expect("serializes"))
        .expect("the document reads back");
    assert_eq!(decoded, at_state);

    let wrong = AnalysisResultDocument::from_ac(instance(AnalysisKind::Ac), &ac_points())
        .expect("AC projection")
        .parent_analysis(instance(AnalysisKind::Op))
        .build()
        .expect_err("an operating point is not a transient");
    assert!(matches!(
        wrong,
        ResultDocumentError::WrongParentAnalysis {
            expected: [AnalysisKind::Tran],
            found: AnalysisKind::Op,
            ..
        }
    ));
}

#[test]
fn a_payload_from_another_family_cannot_be_attached_to_an_analysis() {
    let error = AnalysisResultDocument::builder(
        instance(AnalysisKind::Ac),
        ResultPayload::Op(OperatingPointPayload {
            observables: Vec::new(),
        }),
        0,
    )
    .build()
    .expect_err("an AC card does not produce an operating point");
    assert!(matches!(
        error,
        ResultDocumentError::AnalysisFamilyMismatch { .. }
    ));
}

#[test]
fn encoding_stops_at_the_byte_limit_and_on_abort() {
    let document = document_for(AnalysisResultKind::Ac);
    let full = document.to_json().expect("encode");
    let limit = (full.len() / 2) as u64;
    assert_eq!(
        document.to_json_with_limits_and_abort(&crate::ResourceLimits::default(), &NoAbort, limit),
        Err(ResultDocumentError::ArtifactTooLarge { limit_bytes: limit })
    );
    assert_eq!(
        document.to_json_with_limits_and_abort(
            &crate::ResourceLimits::default(),
            &ImmediateAbort,
            u64::MAX
        ),
        Err(ResultDocumentError::Aborted)
    );

    // An abort that fires only once serialization is under way is still
    // observed at the byte that crosses it.
    let abort = CountingAbort::new(1);
    assert_eq!(
        document.to_json_with_limits_and_abort(&crate::ResourceLimits::default(), &abort, u64::MAX),
        Err(ResultDocumentError::Aborted)
    );

    assert_eq!(
        AnalysisResultDocument::from_json_with_limits_and_abort(
            &full,
            &crate::ResourceLimits::default(),
            &NoAbort,
            limit
        ),
        Err(ResultDocumentError::ArtifactTooLarge { limit_bytes: limit })
    );
    assert_eq!(
        AnalysisResultDocument::from_json_with_limits_and_abort(
            &full,
            &crate::ResourceLimits::default(),
            &ImmediateAbort,
            u64::MAX
        ),
        Err(ResultDocumentError::Aborted)
    );
}

#[test]
fn windows_are_bounded_and_carry_an_explicit_validity_mask() {
    let document = document_for(AnalysisResultKind::Transient);
    assert_eq!(document.point_count(), 3);
    assert_eq!(
        document.window(2, 2),
        Err(ResultDocumentError::WindowOutOfBounds {
            start: 2,
            count: 2,
            point_count: 3,
        })
    );
    assert_eq!(
        document.window(4, 0),
        Err(ResultDocumentError::WindowOutOfBounds {
            start: 4,
            count: 0,
            point_count: 3,
        })
    );

    let window = document.window(1, 2).expect("window fits");
    assert_eq!(window.start, 1);
    assert_eq!(window.count, 2);
    assert_eq!(window.point_count, 3);
    assert_eq!(
        window.axes[0].values,
        AxisValues::Real {
            values: vec![1.0e-6, 2.0e-6]
        }
    );
    let retained = window
        .signals
        .iter()
        .find(|signal| signal.canonical_name == "v(out)")
        .expect("retained node");
    assert_eq!(
        retained.values,
        SeriesWindowValues::Real {
            values: vec![0.5, 1.0],
            validity: vec![1, 1],
        }
    );
    let absent = window
        .signals
        .iter()
        .find(|signal| signal.canonical_name == "v(mid)")
        .expect("unretained node");
    assert_eq!(
        absent.values,
        SeriesWindowValues::Real {
            values: vec![0.0, 0.0],
            validity: vec![0, 0],
        },
        "a placeholder zero must always be paired with a zero validity byte"
    );
}

#[test]
fn value_accounting_counts_every_retained_number() {
    let document = document_for(AnalysisResultKind::Ac);
    // One frequency axis plus two complex signals is five values per point.
    assert_eq!(document.values_per_point(), 5);
    assert_eq!(document.total_value_count(), 10);

    let transient = document_for(AnalysisResultKind::Transient);
    // Time, two node voltages, one branch current: four values per point.
    assert_eq!(transient.values_per_point(), 4);
    assert!(transient.total_value_count() >= 4 * transient.point_count());
}

//=============================================================================
// Quantities with no finite value
//=============================================================================

fn scalar_value_of(document: &AnalysisResultDocument, name: &str) -> ScalarValue {
    scalar_of(document, name).value().clone()
}

#[test]
fn an_ideal_source_publishes_unbounded_input_impedance_instead_of_failing() {
    let document = AnalysisResultDocument::from_transfer_function(
        instance(AnalysisKind::TransferFunction),
        &TransferFunctionResult::new(
            "V(out)",
            "V1",
            0.5,
            SignalUnit::Dimensionless,
            f64::INFINITY,
            50.0,
        ),
    )
    .expect("an unbounded input impedance is a determination, not a projection failure")
    .build()
    .expect("document builds");
    assert_eq!(
        scalar_value_of(&document, "input_impedance"),
        ScalarValue::Unavailable {
            reason: ScalarUnavailability::PositiveInfinity
        }
    );
    assert_eq!(
        scalar_value_of(&document, "output_impedance"),
        ScalarValue::Real { value: Some(50.0) }
    );
}

#[test]
fn a_transfer_function_nan_is_still_a_projection_failure() {
    AnalysisResultDocument::from_transfer_function(
        instance(AnalysisKind::TransferFunction),
        &TransferFunctionResult::new(
            "V(out)",
            "V1",
            f64::NAN,
            SignalUnit::Dimensionless,
            1.0e3,
            50.0,
        ),
    )
    .expect_err("NaN is a defect in the producing computation, not a determination");
}

#[test]
fn a_loop_with_no_crossover_records_the_absence_rather_than_zero_hertz() {
    let mut result = stability_result();
    result.bode_points = vec![BodePoint::from_loop_gain(1e3, Complex64::new(0.01, 0.0))];
    result.nyquist_points.clear();
    result.margins = StabilityMargins {
        gain_margin: None,
        phase_margin: None,
        dc_loop_gain: Some(Complex64::new(0.01, 0.0)),
        num_crossovers: 0,
    };
    let document = AnalysisResultDocument::from_stability(instance(AnalysisKind::Stb), &result)
        .expect("a sweep without crossings must still publish")
        .build()
        .expect("document builds");
    assert_eq!(
        scalar_value_of(&document, "gain_margin_db"),
        ScalarValue::Unavailable {
            reason: ScalarUnavailability::NoCrossover
        }
    );
    for name in [
        "gain_margin_frequency",
        "phase_margin_frequency",
        "unity_gain_bandwidth",
    ] {
        assert_eq!(
            scalar_value_of(&document, name),
            ScalarValue::Unavailable {
                reason: ScalarUnavailability::NoCrossover
            },
            "{name} must record the missing crossover rather than naming DC"
        );
    }
}

/// The smallest stability margin is a minimum over the modes that are not the
/// autonomous phase mode. An orbit whose spectrum holds only that phase mode
/// leaves that set empty, and an empty set is not a crossing the orbit failed
/// to make — nothing in a Floquet spectrum crosses anything.
#[test]
fn a_spectrum_with_no_applicable_mode_reports_an_empty_domain_not_a_missing_crossover() {
    use crate::analysis::FloquetOrbitKind;
    use crate::analysis::pstb::{PstbAnalyzer, PstbConfig};

    let (card, _) = pstb_measurement();
    let result = PstbAnalyzer::new(
        PstbConfig::new()
            .with_orbit_kind(FloquetOrbitKind::Autonomous)
            .with_eigenvectors(true)
            .with_stability_threshold(1.0 + 1e-6),
    )
    .analyze_monodromy_with_abort(&[vec![1.0]], 1.0e-6, &NoAbort)
    .expect("a one-mode autonomous map has a qualified spectrum");
    assert_eq!(
        result.min_stability_margin_db, None,
        "the phase mode is the only mode, so no applicable margin exists"
    );

    let document = AnalysisResultDocument::from_pstb(
        instance(AnalysisKind::Pstb),
        &card,
        &crate::engine::PeriodicStabilityResult {
            probe_instance: "L1".to_owned(),
            probe_state_index: Some(0),
            probe_state_projection: vec![(0, 1.0)],
            probe_participation: vec![1.0],
            result,
        },
    )
    .expect("a phase-only spectrum is a determination, not a projection failure")
    .build()
    .expect("document builds");

    assert_eq!(
        scalar_value_of(&document, "min_stability_margin_db"),
        ScalarValue::Unavailable {
            reason: ScalarUnavailability::EmptyDomain
        },
        "an empty set of applicable modes must not be reported as a missing crossover"
    );
}

/// A `.PXF` curve can lack a metric two different ways, and the document says
/// which. A response that was measured but never reached the level asked
/// about is a missing crossover; a response with no finite magnitude anywhere
/// has no set to take a peak over at all.
#[test]
fn a_pxf_curve_separates_a_missing_crossing_from_an_empty_domain() {
    use crate::analysis::pxf::{PxfResult, TransferPoint};

    let (card, _) = pxf_measurement();
    let curve = |magnitude: f64| {
        let mut result = PxfResult::new(1.0e6, card.input_sideband, card.output_sideband);
        for index in 0..3 {
            let freq_in = 1.0e3 + 1.0e3 * index as f64;
            result.add_point(TransferPoint {
                freq_in,
                freq_out: freq_in + f64::from(card.output_sideband) * 1.0e6,
                transfer: Complex64::new(magnitude, 0.0),
                sideband_in: card.input_sideband,
                sideband_out: card.output_sideband,
            });
        }
        result.compute_metrics();
        AnalysisResultDocument::from_pxf(instance(AnalysisKind::Pxf), &card, &result)
            .expect("a curve missing a feature is a determination, not a projection failure")
            .build()
            .expect("document builds")
    };

    // Flat and well above unity: measured everywhere, but it never falls 3 dB
    // below its own peak and never reaches 0 dB.
    let flat = curve(4.0);
    assert!(
        matches!(
            scalar_value_of(&flat, "peak_gain_db"),
            ScalarValue::Real { value: Some(_) }
        ),
        "a flat finite curve has a peak"
    );
    for name in ["bandwidth_3db", "unity_gain_frequency"] {
        assert_eq!(
            scalar_value_of(&flat, name),
            ScalarValue::Unavailable {
                reason: ScalarUnavailability::NoCrossover
            },
            "{name} is a crossing this measured curve never makes"
        );
    }

    // Identically zero: -inf dB at every point, so the set the peak is taken
    // over is empty, and the bandwidth has no peak to be measured against.
    let zero = curve(0.0);
    for name in ["peak_gain_db", "peak_gain_frequency", "bandwidth_3db"] {
        assert_eq!(
            scalar_value_of(&zero, name),
            ScalarValue::Unavailable {
                reason: ScalarUnavailability::EmptyDomain
            },
            "{name} has no finite magnitude anywhere to measure over"
        );
    }
    assert_eq!(
        scalar_value_of(&zero, "unity_gain_frequency"),
        ScalarValue::Unavailable {
            reason: ScalarUnavailability::NoCrossover
        },
        "a zero transfer spans intervals it simply never crosses unity in"
    );
}

#[test]
fn a_truncated_above_unity_sweep_does_not_claim_a_negative_infinite_margin() {
    let mut result = stability_result();
    result.bode_points = vec![BodePoint::from_loop_gain(1e3, Complex64::new(1000.0, 0.0))];
    result.nyquist_points.clear();
    result.margins = StabilityMargins {
        gain_margin: None,
        phase_margin: None,
        dc_loop_gain: Some(Complex64::new(1000.0, 0.0)),
        num_crossovers: 0,
    };
    let document = AnalysisResultDocument::from_stability(instance(AnalysisKind::Stb), &result)
        .expect("projection succeeds")
        .build()
        .expect("document builds");
    assert_eq!(
        scalar_value_of(&document, "phase_margin_degrees"),
        ScalarValue::Unavailable {
            reason: ScalarUnavailability::NoCrossover
        }
    );
}

#[test]
fn a_crossing_loop_still_publishes_its_finite_margins() {
    let document =
        AnalysisResultDocument::from_stability(instance(AnalysisKind::Stb), &stability_result())
            .expect("projection succeeds")
            .build()
            .expect("document builds");
    assert_eq!(
        scalar_value_of(&document, "gain_margin_db"),
        ScalarValue::Real {
            value: Some(-20.0 * 0.25_f64.log10())
        }
    );
    assert_eq!(
        scalar_value_of(&document, "unity_gain_bandwidth"),
        ScalarValue::Real { value: Some(1.0e6) }
    );
}

//=============================================================================
// Periodic small-signal parents
//=============================================================================

#[test]
fn a_pac_result_accepts_either_periodic_large_signal_parent() {
    for parent in [AnalysisKind::Pss, AnalysisKind::HarmonicBalance] {
        AnalysisResultDocument::from_pac(instance(AnalysisKind::Pac), &pac_result())
            .expect("PAC projection")
            .parent_analysis(instance(parent))
            .build()
            .unwrap_or_else(|error| panic!("a {parent:?} carrier must be accepted: {error}"));
    }
}

/// A loop gain measured around a harmonic-balance steady state names that
/// steady state and reads back as it was written; shooting is no parent of
/// a loop gain, since no card measures one around it.
#[test]
fn a_loop_gain_names_its_harmonic_balance_steady_state_and_no_shooting_one() {
    let document =
        AnalysisResultDocument::from_stability(instance(AnalysisKind::Stb), &stability_result())
            .expect("projection succeeds")
            .parent_analysis(instance(AnalysisKind::HarmonicBalance))
            .build()
            .expect("a harmonic-balance steady state is a loop gain's parent");
    assert_eq!(
        document.parent_analysis(),
        Some(instance(AnalysisKind::HarmonicBalance))
    );
    let json = document.to_json().expect("the document encodes");
    assert_eq!(AnalysisResultDocument::from_json(&json).unwrap(), document);

    let error =
        AnalysisResultDocument::from_stability(instance(AnalysisKind::Stb), &stability_result())
            .expect("projection succeeds")
            .parent_analysis(instance(AnalysisKind::Pss))
            .build()
            .expect_err("no card measures a loop gain around shooting");
    assert!(
        matches!(error, ResultDocumentError::WrongParentAnalysis { .. }),
        "{error}"
    );
}

#[test]
fn a_pac_result_still_refuses_a_transient_parent() {
    let error = AnalysisResultDocument::from_pac(instance(AnalysisKind::Pac), &pac_result())
        .expect("PAC projection")
        .parent_analysis(instance(AnalysisKind::Tran))
        .build()
        .expect_err("a transient is not a periodic carrier");
    assert!(
        error.to_string().contains("pss or hb"),
        "the refusal names both accepted carriers: {error}"
    );
}

//=============================================================================
// Nested DC sweeps
//=============================================================================

#[test]
fn a_nested_dc_sweep_publishes_every_authored_sweep_variable() {
    let engine = Engine::new(SimulationConfig::default());
    let netlist = Netlist::parse(
        "Nested DC sweep\n\
         V1 in 0 DC 0\n\
         V2 mid 0 DC 0\n\
         R1 in mid 1k\n\
         R2 mid 0 1k\n\
         .dc V1 0 1 0.5 V2 0 1 1\n\
         .end\n",
    )
    .expect("nested DC deck parses");
    let command = netlist
        .analyses
        .iter()
        .find(|command| matches!(command, crate::netlist::AnalysisCommand::Dc { .. }))
        .expect("the deck authors a .DC card");
    let crate::netlist::AnalysisCommand::Dc {
        source,
        start,
        stop,
        step,
        mode,
        sweep2: Some(outer),
        restart,
    } = command
    else {
        panic!("the .DC card must carry an outer sweep");
    };
    let primary = crate::netlist::DcSweepSpec {
        start: *start,
        stop: *stop,
        step: *step,
        mode: mode.clone(),
        restart: *restart,
    };
    let points = engine
        .run_dc_sweep2_spec_with_report_and_abort(&netlist, source, &primary, Some(outer), &NoAbort)
        .expect("nested DC sweep runs");
    let document = AnalysisResultDocument::from_nested_dc_sweep(
        instance(AnalysisKind::Dc),
        &[
            DcSweepAxisDocument {
                name: outer.source.trim().to_ascii_lowercase(),
                unit: SignalUnit::Volt,
                value_count: outer.spec().points().len(),
            },
            DcSweepAxisDocument {
                name: source.trim().to_ascii_lowercase(),
                unit: SignalUnit::Volt,
                value_count: primary.points().len(),
            },
        ],
        &points,
    )
    .expect("nested projection")
    .build()
    .expect("document builds");
    let ResultPayload::Dc(payload) = document.payload() else {
        panic!("a .DC card projects a DC payload");
    };
    assert_eq!(
        payload
            .sweep_variables
            .iter()
            .map(|axis| axis.name.as_str())
            .collect::<Vec<_>>(),
        vec!["v2", "v1"],
        "the outer source must survive beside the inner one"
    );
    assert_eq!(
        payload
            .sweep_variables
            .last()
            .map(|axis| axis.name.as_str()),
        Some("v1")
    );
}

#[test]
fn a_declared_dc_grid_that_does_not_match_the_result_is_refused() {
    let engine = Engine::new(SimulationConfig::default());
    let netlist = Netlist::parse("DC sweep\nV1 in 0 DC 0\nR1 in 0 1k\n.dc V1 0 1 0.5\n.end\n")
        .expect("DC deck parses");
    let points = engine
        .run_dc_sweep_with_report_and_abort(&netlist, "V1", 0.0, 1.0, 0.5, &NoAbort)
        .expect("DC sweep runs");
    AnalysisResultDocument::from_nested_dc_sweep(
        instance(AnalysisKind::Dc),
        &[DcSweepAxisDocument {
            name: "v1".to_owned(),
            unit: SignalUnit::Volt,
            value_count: points.len() + 1,
        }],
        &points,
    )
    .expect_err("a declared grid that disagrees with the result must be refused");
}

//=============================================================================
// Units
//=============================================================================

#[test]
fn an_unspecified_unit_survives_the_wire_round_trip_distinct_from_dimensionless() {
    use crate::execution::schema::{SignalKind, SignalOwner, SignalShape};

    let descriptor = SignalDescriptor::new(
        "param:rload",
        "rload",
        SignalKind::Scalar,
        SignalUnit::Unspecified,
        SignalValueType::Real,
        SignalShape::Scalar,
        SignalOwner::Analysis,
    )
    .expect("an unspecified unit is a valid scalar descriptor");
    let signal = ResultSignal::new(
        descriptor,
        None,
        SeriesAvailability::Available,
        SeriesValues::Real {
            samples: vec![Some(1.0e3)],
        },
    )
    .expect("signal builds");
    let encoded = serde_json::to_string(&signal).expect("signal serializes");
    let decoded: ResultSignal = serde_json::from_str(&encoded).expect("signal decodes");
    assert_eq!(decoded.descriptor().unit(), &SignalUnit::Unspecified);
    assert_ne!(decoded.descriptor().unit(), &SignalUnit::Dimensionless);
}

mod noise_input_units;
