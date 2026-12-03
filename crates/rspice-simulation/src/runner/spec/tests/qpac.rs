//! QPAC editor, worker and service boundaries preserve the same physical request.
use super::*;
use crate::runner::worker_contract::WorkerAnalysisSpec;
use rspice_core::analysis::quasi_periodic::QuasiPeriodicLinearMethod as Method;
use rspice_simulation_contract::quasi_periodic_draft::QpssDraft;
use rspice_simulation_contract::quasi_periodic_draft::QuasiPeriodicAcDraft;

fn authored() -> QuasiPeriodicAcDraft {
    QuasiPeriodicAcDraft {
        explicit_offsets: "0, 37, 127".into(),
        input_lattice: "0, 1, -1".into(),
        output_lattice: "0, 1, -1".into(),
        magnitude: ".2".into(),
        phase_degrees: "73".into(),
        linear_method: Method::Krylov,
        krylov_restart: "16".into(),
        krylov_cycles: "12".into(),
        linear_tolerance: "2e-11".into(),
        current_absolute_tolerance: "3e-13".into(),
        voltage_absolute_tolerance: "4e-10".into(),
        ..Default::default()
    }
}

/// The QPSS `producer` runs on `deck`, and its retained orbit crosses the
/// worker boundary as the dependency a QPAC run consumes.
fn qpss_dependency(
    producer: &AnalysisSpec,
    deck: &str,
) -> (
    std::sync::Arc<rspice_core::engine::QpssOperatingPoint>,
    ResolvedExecutionDependencies,
) {
    use crate::execution_artifact::ExecutionArtifactEnvelope;
    use crate::execution_artifact::PreparedDependencyBinding;
    use rspice_vocabulary::product::{AnalysisInstanceId, ContentDigest, ObjectRevision};
    let point = svc_runner::run_qpss_analysis_with_dc_seed_on_materialized_with_context(
        &svc_runner::test_entry::parse(deck),
        producer.driven_qpss_config().unwrap(),
        None,
        svc_runner::test_entry::ctx(&rspice_core::abort_signal::NoAbort),
    )
    .unwrap()
    .operating_point;
    let snapshot = ContentDigest::from_bytes([31; 32]);
    let binding = PreparedDependencyBinding::qpss_state(
        AnalysisInstanceId::new(),
        ObjectRevision::new(1).unwrap(),
        ContentDigest::from_bytes([32; 32]),
    );
    let artifact = ExecutionArtifactEnvelope::from_qpss_result_with_environment(
        snapshot,
        binding.producer_instance_id(),
        binding.producer_source_revision(),
        binding.producer_config_digest(),
        producer,
        &SimulationResult::from_qpss_operating_point(point.clone()).unwrap(),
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
    (point, dependencies)
}

/// A deck's `.QPAC` that names no output reads into the studio, crosses the
/// worker boundary unchanged and runs against the deck's own QPSS, reporting
/// every node at each sideband tuple its bounds hold.
#[test]
fn a_deck_qpac_without_an_output_runs_in_the_studio_at_every_sideband_it_bounds() {
    let circuit = "QPAC sidebands\n\
                   V1 l1 0 SIN(0 1 1k)\n\
                   V2 l2 0 SIN(0 1 1.4142135623730951k)\n\
                   Vrf rf 0 DC 0\n\
                   B1 0 out I=1m*V(rf)*(1+V(l1))*(1+V(l2))\n\
                   R1 out 0 1k\n";
    let queue = crate::manual_deck::build_manual_deck_queue(
        27.0,
        &format!(
            "{circuit}.QPSS 1k 1.4142135623730951k HARMS=1\n\
             .QPAC LIST=(10,37) SOURCE=Vrf INLATTICE=(0,0) MINLATTICE=(0,-3) MAXLATTICE=(3,0)\n\
             .end\n"
        ),
    )
    .unwrap();
    let specs: Vec<_> = queue.iter().map(|queued| &queued.spec).collect();
    let queued = |kind: fn(&AnalysisSpec) -> bool| {
        *specs
            .iter()
            .find(|spec| kind(spec))
            .unwrap_or_else(|| panic!("the deck queues its QPSS and its QPAC: {specs:?}"))
    };
    let producer = queued(|spec| matches!(spec, AnalysisSpec::Qpss { .. }));
    let spec = queued(|spec| matches!(spec, AnalysisSpec::Qpac { .. })).clone();
    let AnalysisSpec::Qpac {
        output_node,
        output_ref,
        output_lattice,
        lattice_bounds,
        ..
    } = &spec
    else {
        panic!("the deck's second analysis is its QPAC")
    };
    assert_eq!(output_node, &None);
    assert!(output_ref.is_empty() && output_lattice.is_empty());
    assert_eq!(
        lattice_bounds,
        &Some(rspice_core::netlist::QpacLatticeBounds {
            minimum: vec![0, -3],
            maximum: vec![3, 0],
        })
    );
    let worker = WorkerAnalysisSpec::from(&spec);
    let restored: AnalysisSpec =
        serde_json::from_str::<WorkerAnalysisSpec>(&serde_json::to_string(&worker).unwrap())
            .unwrap()
            .into();
    assert_eq!(restored, spec);
    assert_eq!(
        AnalysisSpec::from_qpac_card(&spec.qpac_card().unwrap()).unwrap(),
        spec
    );

    let deck = format!("{circuit}.end\n");
    let (_, dependencies) = qpss_dependency(producer, &deck);
    let simulation = run_spec_request(
        &EngineBridge::new(),
        spec,
        SpecExecutionOptions::default(),
        &deck,
        None,
        &dependencies,
        &rspice_core::NoAbort,
    )
    .unwrap();
    let SimulationResult::Qpac { waveforms, .. } = &simulation else {
        panic!("QPAC returned a different result family")
    };
    let mut tuples: Vec<_> = waveforms
        .keys()
        .filter_map(|name| name.strip_prefix("V(OUT)[sb="))
        .collect();
    tuples.sort_unstable();
    assert_eq!(tuples, ["(0,-1)]", "(0,0)]", "(1,-1)]", "(1,0)]"]);
    let mixed = &waveforms["V(OUT)[sb=(1,-1)]"];
    let (real, imaginary) = (
        mixed.y_values.in_memory().unwrap(),
        mixed.y_imag.as_deref().unwrap(),
    );
    assert!(
        real.iter()
            .zip(imaginary)
            .all(|(re, im)| re.hypot(*im) > 1e-6),
        "the pump moves the probe into (1,-1)"
    );
    assert!(!waveforms.keys().any(|name| name.starts_with("H(")));
}

#[test]
fn qpac_controls_survive_draft_worker_native_card_and_dependency_dispatch() {
    let draft: QuasiPeriodicAcDraft = ron::from_str(&ron::to_string(&authored()).unwrap()).unwrap();
    let spec = draft.to_spec().unwrap();
    let worker = WorkerAnalysisSpec::from(&spec);
    let restored: AnalysisSpec =
        serde_json::from_str::<WorkerAnalysisSpec>(&serde_json::to_string(&worker).unwrap())
            .unwrap()
            .into();
    assert_eq!(restored, spec);
    let card = restored.qpac_card().unwrap();
    assert_eq!(AnalysisSpec::from_qpac_card(&card).unwrap(), spec);
    let producer = QpssDraft {
        tones: "1k, 1414.2135623730951, 1732.0508075688772".into(),
        harmonics: "1, 1, 1".into(),
        relative_tolerance: "3e-8".into(),
        ..Default::default()
    };
    let deck = "QPAC Studio\nV1 in 0 DC 1\nR1 in out 1k\nC1 out 0 100n\n.temp 42\n.end\n";
    let (point, dependencies) = qpss_dependency(&producer.to_spec().unwrap(), deck);
    let run = |deck: &str, dependencies: &ResolvedExecutionDependencies| {
        run_spec_request(
            &EngineBridge::new(),
            spec.clone(),
            SpecExecutionOptions::default(),
            deck,
            None,
            dependencies,
            &rspice_core::NoAbort,
        )
    };
    assert!(run(deck, &ResolvedExecutionDependencies::default()).is_err());
    assert!(run(&deck.replace("R1 in out 1k", "R1 in out 2k"), &dependencies).is_err());
    let simulation = run(deck, &dependencies).unwrap();
    let SimulationResult::Qpac {
        response: result, ..
    } = simulation
    else {
        panic!("QPAC returned a different result family")
    };
    assert_eq!(
        result.metadata.operating_point_identity,
        point.retained_identity()
    );
    assert_eq!(result.metadata.request.input_lattice, [0, 1, -1]);
    assert_eq!(result.metadata.request.solver.linear.method, Method::Krylov);
    assert_eq!(result.metadata.request.solver.linear.restart, 16);
    assert_eq!(result.metadata.request.solver.linear.max_cycles, 12);
    assert_eq!(
        result.metadata.request.solver.linear.relative_tolerance,
        2e-11
    );
    assert_eq!(
        result.metadata.request.solver.current_absolute_tolerance,
        3e-13
    );
    assert_eq!(
        result.metadata.request.solver.voltage_absolute_tolerance,
        4e-10
    );
    for (i, &offset) in result.metadata.request.offsets_hz.iter().enumerate() {
        let frequency = offset + 1414.213562373095 - 1732.0508075688772;
        let expected = rspice_core::Complex64::new(1.0, 0.0)
            / rspice_core::Complex64::new(1.0, std::f64::consts::TAU * frequency * 1e-4);
        assert!((result.output_transfer[i] - expected).norm() < 1e-9);
        assert!(
            (result.output_response[i]
                - expected * rspice_core::Complex64::from_polar(0.2, 73.0_f64.to_radians()))
            .norm()
                < 1e-9
        );
    }
}

#[test]
fn qpac_controls_preserve_legacy_defaults_and_ignore_inactive_editor_buffers() {
    let defaults = QuasiPeriodicAcDraft::default();
    let legacy = defaults.to_spec().unwrap();
    let mut json = serde_json::to_value(&legacy).unwrap();
    json["Qpac"].as_object_mut().unwrap().remove("controls");
    assert_eq!(
        serde_json::from_value::<AnalysisSpec>(json).unwrap(),
        legacy
    );
    let legacy_draft: QuasiPeriodicAcDraft = serde_json::from_value(serde_json::json!({"sweep":defaults.sweep,"input_source":"V1","output_node":"out","output_ref":"0","input_lattice":"0, 0","output_lattice":"0, 0"})).unwrap();
    assert_eq!(legacy_draft.to_spec().unwrap(), legacy);
    let mut draft = authored();
    draft.sweep.start = "unfinished".into();
    draft.sweep.stop = "unfinished".into();
    draft.sweep.points = "unfinished".into();
    draft.linear_method = Method::Direct;
    draft.krylov_restart = "unfinished".into();
    draft.krylov_cycles = "unfinished".into();
    assert!(draft.to_spec().is_ok());
    draft.linear_tolerance = "unfinished".into();
    assert!(
        draft.to_spec().is_err(),
        "direct solves still use the authored physical-equation tolerance"
    );
    draft.linear_tolerance = "1e-10".into();
    draft.linear_method = Method::Krylov;
    assert!(draft.to_spec().is_err());
    draft.linear_method = Method::Direct;
    draft.explicit_offsets.clear();
    assert!(draft.to_spec().is_err());
    draft = authored();
    draft.output_lattice = "0,1".into();
    assert!(draft.to_spec().is_err());
}

#[test]
fn qpac_generated_sweep_controls_survive_worker_and_native_resolution() {
    for (mode, start, stop, expected) in [
        (
            0,
            "10",
            "800",
            vec![10.0, 10.0 * 10_f64.sqrt(), 100.0, 100.0 * 10_f64.sqrt()],
        ),
        (2, "-100", "100", vec![-100.0, 100.0]),
    ] {
        let mut draft = QuasiPeriodicAcDraft::default();
        draft.sweep.sweep = mode;
        draft.sweep.start = start.into();
        draft.sweep.stop = stop.into();
        draft.sweep.points = "2".into();
        let spec = draft.to_spec().unwrap();
        let worker = WorkerAnalysisSpec::from(&spec);
        let restored: AnalysisSpec =
            serde_json::from_str::<WorkerAnalysisSpec>(&serde_json::to_string(&worker).unwrap())
                .unwrap()
                .into();
        let card = restored.qpac_card().unwrap();
        let resolved = rspice_core::engine::QpacRequest::from_qpac_card(&card).unwrap();
        assert_eq!(resolved.offsets_hz.len(), expected.len());
        assert_eq!(
            rspice_core::engine::QpacRequest::validate_qpac_card(
                &card,
                &rspice_core::ResourceLimits::default()
            )
            .unwrap(),
            expected.len()
        );
        for (actual, expected) in resolved.offsets_hz.iter().zip(expected) {
            assert!((actual - expected).abs() < 1e-12 * expected.abs().max(1.0));
        }
    }
}
