//! QPSP editor, worker and service boundaries carry one request to a network
//! result the S-parameter views read.
use super::*;
use crate::runner::worker_contract::WorkerAnalysisSpec;
use rspice_core::engine::QpspLattices;
use rspice_simulation_contract::quasi_periodic_draft::{
    QpspSidebandSelection, QpssDraft, QuasiPeriodicSParameterDraft,
};

const DECK: &str = "QPSP multiplier
P1 a 0 portnum=1 z0=50
RA a 0 50
V1 c1 0 SIN(0 1 1MEG)
V2 c2 0 SIN(0 1 1.4142135623730951MEG)
B1 0 b I=0.01*V(a)*V(c1)*V(c2)
RB b 0 50
P2 b 0 portnum=2 z0=50
.end
";

#[test]
fn qpsp_reaches_the_runner_and_returns_a_network_named_by_sideband() {
    let draft = QuasiPeriodicSParameterDraft {
        explicit_offsets: "0, 210k".into(),
        sideband_selection: QpspSidebandSelection::Listed,
        lattices: "0, 0\n1, 1\n1, -1".into(),
        ..Default::default()
    };
    let draft: QuasiPeriodicSParameterDraft =
        ron::from_str(&ron::to_string(&draft).unwrap()).unwrap();
    let spec = draft.to_spec().unwrap();
    let worker = WorkerAnalysisSpec::from(&spec);
    let restored: AnalysisSpec =
        serde_json::from_str::<WorkerAnalysisSpec>(&serde_json::to_string(&worker).unwrap())
            .unwrap()
            .into();
    assert_eq!(restored, spec);
    let AnalysisSpec::Qpsp { lattices, .. } = &restored else {
        panic!("a QPSP draft makes a QPSP specification")
    };
    assert_eq!(
        *lattices,
        QpspLattices::Listed(vec![vec![0, 0], vec![1, 1], vec![1, -1]])
    );
    let producer = QpssDraft {
        tones: "1MEG, 1.4142135623730951MEG".into(),
        harmonics: "1, 1".into(),
        relative_tolerance: "1e-11".into(),
        current_absolute_tolerance: "1e-15".into(),
        voltage_absolute_tolerance: "1e-12".into(),
        ..Default::default()
    };
    let point = svc_runner::run_qpss_analysis_with_dc_seed_on_materialized_with_context(
        &svc_runner::test_entry::parse(DECK),
        producer.to_spec().unwrap().driven_qpss_config().unwrap(),
        None,
        svc_runner::test_entry::ctx(&rspice_core::abort_signal::NoAbort),
    )
    .unwrap()
    .operating_point;
    use crate::execution_artifact::ExecutionArtifactEnvelope;
    use crate::execution_artifact::PreparedDependencyBinding;
    use rspice_vocabulary::product::{AnalysisInstanceId, ContentDigest, ObjectRevision};
    let snapshot = ContentDigest::from_bytes([41; 32]);
    let binding = PreparedDependencyBinding::qpss_state(
        AnalysisInstanceId::new(),
        ObjectRevision::new(1).unwrap(),
        ContentDigest::from_bytes([42; 32]),
    );
    let artifact = ExecutionArtifactEnvelope::from_qpss_result_with_environment(
        snapshot,
        binding.producer_instance_id(),
        binding.producer_source_revision(),
        binding.producer_config_digest(),
        &producer.to_spec().unwrap(),
        &SimulationResult::from_qpss_operating_point(point).unwrap(),
        None,
    )
    .unwrap()
    .unwrap();
    let dependencies = ResolvedExecutionDependencies::resolve(
        snapshot,
        vec![binding.clone()],
        &std::collections::HashMap::from([(binding.producer_instance_id(), artifact)]),
    )
    .unwrap();
    let (metadata, buffers) =
        crate::runner::worker_contract::copy_dependency_transfer(&dependencies).unwrap();
    let dependencies = ResolvedExecutionDependencies::decode_transfer(&metadata, buffers).unwrap();
    let run = |dependencies: &ResolvedExecutionDependencies| {
        run_spec_request(
            &EngineBridge::new(),
            restored.clone(),
            SpecExecutionOptions::default(),
            DECK,
            None,
            dependencies,
            &rspice_core::NoAbort,
        )
    };
    assert!(
        run(&ResolvedExecutionDependencies::default()).is_err(),
        "QPSP never runs without its QPSS"
    );
    let SimulationResult::Ac {
        frequencies,
        waveforms,
        reference_impedances_ohm,
        ..
    } = run(&dependencies).unwrap()
    else {
        panic!("QPSP returns the network family the S-parameter views read")
    };
    assert_eq!(frequencies, [0.0, 210e3]);
    assert_eq!(reference_impedances_ohm, Some(vec![50.0, 50.0]));
    // Two ports, three sidebands: every port and sideband to every other.
    assert_eq!(waveforms.len(), 36);
    // The terms between zero sidebands keep the plain names Touchstone reads.
    assert!(waveforms.contains_key("S21"));
    // Each carrier hands -j/2 of itself to its upper sideband; half the drive
    // reaches node a and the current lands on 25 ohms.
    for (name, expected) in [
        ("S21", 0.0),
        ("S21[k=(1,1),m=(0,0)]", -0.0625),
        ("S21[k=(1,-1),m=(0,0)]", 0.0625),
        ("S12[k=(1,1),m=(0,0)]", 0.0),
    ] {
        let wave = &waveforms[name];
        assert_eq!(wave.y_unit, "1");
        for offset in 0..2 {
            let re = wave.y_values.sample(offset).unwrap();
            let im = wave.y_imag.as_ref().unwrap()[offset];
            assert!(
                (re - expected).abs() < 1e-10 && im.abs() < 1e-10,
                "{name} at offset {offset}: {re}{im:+}j, expected {expected}"
            );
        }
    }
}
