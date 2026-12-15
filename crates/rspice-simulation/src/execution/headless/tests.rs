use super::*;
use crate::execution::PreparedRunAuthorization;
use crate::execution_options::SpecExecutionOptions;
use crate::preparation::QueuedAnalysis;
use crate::results::SimulationResult;
use crate::runner::SimulationRunner;
use rspice_core::NoAbort;
use rspice_core::abort_signal::CountingAbort;
use rspice_core::netlist::SealedSourceEdge;
use rspice_simulation_contract::analysis_spec::AnalysisSpec;
use rspice_simulation_contract::config::FftRequest;
use rspice_vocabulary::product::AnalysisInstanceId;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const DIVIDER: &str = "Headless divider\nV1 in 0 1\nR1 in out 1k\nR2 out 0 1k\n.end\n";

fn origin() -> PathBuf {
    std::env::temp_dir()
        .join("rspice-headless-portable")
        .join("circuit.cir")
}

fn task(spec: AnalysisSpec, analysis_line: String) -> HeadlessTaskRequest {
    HeadlessTaskRequest {
        instance_id: AnalysisInstanceId::new(),
        label: spec.run_type().display_name().into(),
        dependencies: Vec::new(),
        analysis: QueuedAnalysis {
            spec,
            config: None,
            spec_options: SpecExecutionOptions::default(),
            analysis_line,
            numeric_override: None,
        },
    }
}

fn op() -> HeadlessTaskRequest {
    task(AnalysisSpec::dc_op(), ".op".into())
}

fn execute(snapshot: PreparedRunSnapshot) -> Vec<SimulationResult> {
    let dispatch = PreparedRunAuthorization::default()
        .authorize_campaign_member(snapshot)
        .unwrap();
    let mut artifacts = HashMap::new();
    let mut results = Vec::new();
    let mut runner = SimulationRunner::new();
    let mut pending = dispatch.into_tasks();
    while let Some(task) = pending.pop_front() {
        let identity = task.instance_id();
        let dispatch = task.resolve_dependency_artifacts(&artifacts).unwrap();
        let producer = dispatch.artifact_producer().unwrap();
        runner.start_prepared(dispatch, false).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        let result = loop {
            if let Some(result) = runner.poll_result() {
                break result.unwrap();
            }
            assert!(
                Instant::now() < deadline,
                "prepared headless task did not finish"
            );
            std::thread::sleep(Duration::from_millis(1));
        };
        let checkpoints = runner.take_task_transient_checkpoints();
        if let Some(artifact) = producer
            .capture_with_transient_checkpoints(&result, &checkpoints, &pending)
            .unwrap()
        {
            artifacts.insert(identity, artifact);
        }
        results.push(result);
    }
    results
}

fn voltage(result: &SimulationResult) -> f64 {
    assert!(matches!(result, SimulationResult::DcOp(_)));
    result
        .measurement("V(out)")
        .expect("divider output voltage")
}

#[test]
fn headless_snapshot_is_repeatable_and_executes_through_authorized_dispatch() {
    let path = origin();
    let request = op();
    let first = prepare_headless_run(
        HeadlessRunInput::new(DIVIDER, &path, vec![request.clone()]),
        &NoAbort,
    )
    .unwrap();
    let second = prepare_headless_run(
        HeadlessRunInput::new(DIVIDER, &path, vec![request]),
        &NoAbort,
    )
    .unwrap();
    assert_eq!(first.digest(), second.digest());
    assert_eq!(
        first.prepared_run_receipt().unwrap(),
        second.prepared_run_receipt().unwrap()
    );
    assert!((voltage(&execute(first)[0]) - 0.5).abs() < 1e-10);
}

#[test]
fn sealed_include_closure_reaches_the_worker_and_authenticates_unused_library_bytes() {
    let path = origin();
    let library = path.with_file_name("models.lib");
    let source = "Sealed library\n.lib models.lib nominal\nV1 in 0 1\n.end\n";
    let request = op();
    let prepare = |unused: &str| {
        let contents = format!(
            ".lib nominal\nR1 in out 1k\nR2 out 0 1k\n.endl nominal\n.lib spare\n{unused}\n.endl spare\n"
        );
        let bundle = SealedSourceBundle::try_new_with_edges(
            [(path.clone(), source.into()), (library.clone(), contents)],
            [SealedSourceEdge {
                owner: path.clone(),
                requested_path: "models.lib".into(),
                target: library.clone(),
            }],
        )
        .unwrap();
        let mut input = HeadlessRunInput::new(source, &path, vec![request.clone()]);
        input.resolver = HeadlessSourceResolver::Sealed(bundle);
        prepare_headless_run(input, &NoAbort).unwrap()
    };
    let first = prepare("* original unused section");
    let second = prepare("* changed unused section");
    let metadata = first.metadata();
    assert_eq!(metadata.sealed_source_dependencies.len(), 1);
    let dependency = &metadata.sealed_source_dependencies[0];
    assert_eq!(dependency.selected_section(), Some("nominal"));
    assert!(dependency.source().contains("original unused section"));
    assert_eq!(metadata.source_digest, second.metadata().source_digest);
    assert_ne!(metadata.receipt_digest, second.metadata().receipt_digest);
    assert_ne!(first.digest(), second.digest());
    assert!((voltage(&execute(first)[0]) - 0.5).abs() < 1e-10);
}

/// A host directory for a deck the native resolver reads, which a browser
/// build does not have.
#[cfg(not(target_arch = "wasm32"))]
struct NativeFixture(PathBuf);
#[cfg(not(target_arch = "wasm32"))]
impl NativeFixture {
    fn new() -> Self {
        let directory =
            std::env::temp_dir().join(format!("rspice-headless-{}", AnalysisInstanceId::new()));
        std::fs::create_dir(&directory).unwrap();
        Self(directory)
    }
}
#[cfg(not(target_arch = "wasm32"))]
impl Drop for NativeFixture {
    fn drop(&mut self) {
        for name in ["circuit.cir", "divider.inc"] {
            let _ = std::fs::remove_file(self.0.join(name));
        }
        let _ = std::fs::remove_dir(&self.0);
    }
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn native_dependencies_are_captured_once_and_sealed_resolution_has_no_host_fallback() {
    let fixture = NativeFixture::new();
    let path = fixture.0.join("circuit.cir");
    let include = fixture.0.join("divider.inc");
    let source = "Native library\n.include divider.inc\nV1 in 0 1\n.end\n";
    std::fs::write(&path, source).unwrap();
    std::fs::write(&include, "R1 in out 1k\nR2 out 0 1k\n").unwrap();
    assert!(
        prepare_headless_run(HeadlessRunInput::new(source, &path, vec![op()]), &NoAbort).is_err()
    );
    let request = op();
    let capture = || {
        let mut input = HeadlessRunInput::new(source, &path, vec![request.clone()]);
        input.resolver = HeadlessSourceResolver::Native {
            include_search_paths: vec![],
        };
        prepare_headless_run(input, &NoAbort).unwrap()
    };
    let first = capture();
    std::fs::write(&include, "R1 in out 1k\nR2 out 0 3k\n").unwrap();
    let second = capture();
    assert_ne!(first.digest(), second.digest());
    assert!((voltage(&execute(first)[0]) - 0.5).abs() < 1e-10);
    assert!((voltage(&execute(second)[0]) - 0.75).abs() < 1e-10);
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn measured_spectrum_reloads_on_the_worker_after_removing_host_files() {
    let fixture = NativeFixture::new();
    let path = fixture.0.join("circuit.cir");
    let model = fixture.0.join("sensor.va");
    let default = fixture.0.join("default.dat");
    let requested = fixture.0.join("requested.dat");
    std::fs::write(
        &model,
        r#"module sensor(p,n); inout p,n; electrical p,n;
        parameter string data="default.dat";
        analog I(p,n)<+ V(p,n)/1000.0 + noise_table(data,"measured"); endmodule"#,
    )
    .unwrap();
    std::fs::write(&default, "1 1e-13\n10 1e-12\n").unwrap();
    let deck = "worker noise\nIa 0 out dc 0 ac 1\nX1 out 0 sensor data=\"requested.dat\"\n.va \"sensor.va\" sensor\n.end\n";
    let prepare = |text: &str| {
        std::fs::write(&requested, text).unwrap();
        let sealed = crate::netlist_preparation::seal_deck_hdl_sources(
            deck,
            Some(&path),
            &crate::netlist_preparation::IncludeSearchChain::default(),
            rspice_core::ResourceLimits::default(),
        )
        .unwrap();
        assert!(
            sealed
                .dependencies
                .iter()
                .any(|dep| dep.resolved_path().ends_with("requested.dat") && dep.source() == text)
        );
        let line = ".noise V(out) Ia lin 3 1 10";
        let parsed =
            rspice_core::netlist::Netlist::parse(&format!("task\n{line}\n.end\n")).unwrap();
        let analysis =
            crate::manual_deck::command_to_queue_item(27.0, &parsed, &parsed.analyses[0]).unwrap();
        let mut input = HeadlessRunInput::new(
            &sealed.source,
            &path,
            vec![task(analysis.spec, line.into())],
        );
        input.veriloga_runtimes = sealed.runtimes;
        prepare_headless_run(input, &NoAbort).unwrap()
    };
    let first = prepare("1 2e-13\n10 2e-12\n");
    let second = prepare("1 3e-13\n10 3e-12\n");
    assert_ne!(first.digest(), second.digest());
    for file in [requested, default, model] {
        std::fs::remove_file(file).unwrap();
    }
    for (snapshot, expected) in [(first, 1.1e-6), (second, 1.65e-6)] {
        let results = execute(snapshot);
        let SimulationResult::Noise {
            frequencies,
            output_noise,
            ..
        } = &results[0]
        else {
            panic!("expected noise result")
        };
        assert_eq!(frequencies[1], 5.5);
        assert!(
            (output_noise[1] / expected - 1.0).abs() < 1e-9,
            "{output_noise:?}"
        );
    }
}

#[test]
fn source_capture_preserves_abort_and_resource_errors() {
    let path = origin();
    assert!(matches!(
        prepare_headless_run(
            HeadlessRunInput::new(DIVIDER, &path, vec![op()]),
            &CountingAbort::new(0)
        ),
        Err(HeadlessPreparationError::Aborted)
    ));
    let source = format!("Long circuit\n{}\n.end\n", "* a source line\n".repeat(4096));
    assert!(matches!(
        prepare_headless_run(
            HeadlessRunInput::new(&source, &path, vec![op()]),
            &CountingAbort::new(8)
        ),
        Err(HeadlessPreparationError::Aborted)
    ));
    let mut input = HeadlessRunInput::new(DIVIDER, &path, vec![op()]);
    input.preparation_limits.max_netlist_bytes = 8;
    assert!(matches!(
        prepare_headless_run(input, &NoAbort),
        Err(HeadlessPreparationError::ResourceLimit(
            ResourceLimitError {
                resource: ResourceKind::NetlistBytes,
                limit: 8,
                ..
            }
        ))
    ));
}

#[test]
fn source_errors_retain_parser_locations_and_refuse_competing_plans() {
    let path = origin();
    assert!(matches!(
        prepare_headless_run(
            HeadlessRunInput::new("broken\nR1\n.end\n", &path, vec![op()]),
            &NoAbort
        ),
        Err(HeadlessPreparationError::Parse(_))
    ));
    for card in [".op", ".fft V(out) NP=16", ".control\nop\n.endc"] {
        let source = DIVIDER.replace(".end", &format!("{card}\n.end"));
        let error =
            prepare_headless_run(HeadlessRunInput::new(&source, &path, vec![op()]), &NoAbort)
                .unwrap_err();
        assert!(error.to_string().contains("circuit-only"), "{error}");
    }
}

#[test]
fn unsealed_inputs_and_task_source_injection_fail_before_dispatch() {
    let path = origin();
    for line in [".include missing.inc", ".end", ".control\nop\n.endc"] {
        let mut request = op();
        request.analysis.analysis_line = line.into();
        assert!(
            prepare_headless_run(
                HeadlessRunInput::new(DIVIDER, &path, vec![request]),
                &NoAbort
            )
            .is_err(),
            "{line}"
        );
    }
    let source = "unsealed waveform\nV1 out 0 PWL FILE=missing.txt\nR1 out 0 1k\n.end\n";
    assert!(
        prepare_headless_run(HeadlessRunInput::new(source, &path, vec![op()]), &NoAbort).is_err()
    );
}

#[test]
fn fft_cards_reach_only_their_bound_transient_and_publish_its_exact_spectrum() {
    let path = origin();
    let source = "Scoped spectra\nV1 out 0 SIN(0 1 1k)\nR1 out 0 1k\n.end\n";
    let transient = |stop_time| {
        task(
            AnalysisSpec::Transient {
                stop_time,
                step_time: 1e-5,
                start_time: 0.0,
                max_timestep: Some(1e-5),
                uic: false,
            },
            format!(".tran 1e-5 {stop_time}"),
        )
    };
    let short = transient(0.0005);
    let long = transient(0.001);
    let fft_request = FftRequest {
        start: Some(0.0),
        stop: Some(0.001),
        points: 16,
        ..Default::default()
    };
    let mut fft = task(
        AnalysisSpec::Fft {
            request: fft_request.clone(),
        },
        fft_request.to_card(),
    );
    fft.dependencies.push(long.instance_id);
    let snapshot = prepare_headless_run(
        HeadlessRunInput::new(source, &path, vec![short, long, fft]),
        &NoAbort,
    )
    .unwrap();
    let results = execute(snapshot);
    let SimulationResult::Transient { spectra: short, .. } = &results[0] else {
        panic!("short transient")
    };
    let SimulationResult::Transient { spectra: long, .. } = &results[1] else {
        panic!("long transient")
    };
    let SimulationResult::Fft { spectrum, .. } = &results[2] else {
        panic!("FFT")
    };
    assert!(short.is_empty());
    assert_eq!(long.len(), 1);
    assert!(Arc::ptr_eq(spectrum, &long[0]));
}

#[test]
fn generated_transient_noise_settings_are_present_in_the_dispatched_source() {
    let path = origin();
    let spec = AnalysisSpec::TransientNoise {
        stop_time: 1e-5,
        step_time: 1e-7,
        start_time: 0.0,
        max_timestep: Some(1e-7),
        seed: Some(123),
        noise_fmax: 1e6,
        noise_fmin: None,
        scale: 1.0,
        uic: false,
    };
    let card = crate::analysis_preparation::build_transient_noise_command(&spec).unwrap();
    let snapshot = prepare_headless_run(
        HeadlessRunInput::new(DIVIDER, &path, vec![task(spec, card.clone())]),
        &NoAbort,
    )
    .unwrap();
    let dispatch = PreparedRunAuthorization::default()
        .authorize_campaign_member(snapshot)
        .unwrap();
    assert!(
        dispatch
            .tasks()
            .next()
            .unwrap()
            .executable_netlist()
            .contains(&card)
    );
}

#[test]
fn captured_includes_use_the_expanded_budget_after_root_admission() {
    let path = origin();
    let included = path.with_file_name("divider.inc");
    let source = "Expanded budget\n.include divider.inc\nV1 in 0 1\n.end\n";
    let contents = format!(
        "{}R1 in out 1k\nR2 out 0 1k\n",
        "* retained library comment\n".repeat(8)
    );
    assert!(contents.len() > source.len());
    let mut input = HeadlessRunInput::new(source, &path, vec![op()]);
    input.preparation_limits.max_netlist_bytes = source.len();
    input.preparation_limits.max_expanded_source_bytes = 4096;
    input.resolver = HeadlessSourceResolver::Sealed(
        SealedSourceBundle::try_new_with_edges(
            [(path.clone(), source.into()), (included.clone(), contents)],
            [SealedSourceEdge {
                owner: path.clone(),
                requested_path: "divider.inc".into(),
                target: included,
            }],
        )
        .unwrap(),
    );
    let prepared = prepare_headless_run(input, &NoAbort).unwrap();
    assert!((voltage(&execute(prepared)[0]) - 0.5).abs() < 1e-10);
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn captured_include_errors_keep_the_authored_file_and_line() {
    let fixture = NativeFixture::new();
    let path = fixture.0.join("circuit.cir");
    let included = fixture.0.join("divider.inc");
    let source = "Mapped diagnostics\n* root line two\n.include divider.inc\n.end\n";
    let contents = "* child line one\nR1 out 0 1k FIRST SECOND\n";
    std::fs::write(&included, contents).unwrap();
    let included = included.canonicalize().unwrap();
    // A message shows the canonical path the way it would be written: without
    // the Windows verbatim `\\?\` prefix canonicalize() adds.
    let shown = included.display().to_string();
    let shown = shown.strip_prefix(r"\\?\").unwrap_or(&shown);
    for native in [false, true] {
        let mut input = HeadlessRunInput::new(source, &path, vec![op()]);
        input.resolver = if native {
            HeadlessSourceResolver::Native {
                include_search_paths: Vec::new(),
            }
        } else {
            HeadlessSourceResolver::Sealed(
                SealedSourceBundle::try_new_with_edges(
                    [
                        (path.clone(), source.into()),
                        (included.clone(), contents.into()),
                    ],
                    [SealedSourceEdge {
                        owner: path.clone(),
                        requested_path: "divider.inc".into(),
                        target: included.clone(),
                    }],
                )
                .unwrap(),
            )
        };
        let Err(HeadlessPreparationError::Parse(ParseError::Syntax { line, message })) =
            prepare_headless_run(input, &NoAbort)
        else {
            panic!("malformed included resistor must fail with a source-mapped syntax error");
        };
        assert_eq!(line, 2, "native={native}: {message}");
        assert!(
            message.starts_with(&format!("{shown}:2: ")),
            "native={native}: {message}"
        );
        assert!(!message.contains(r"\\?\"), "native={native}: {message}");
    }
}

#[test]
fn a_subcircuit_opened_in_an_include_cannot_close_in_the_root() {
    let path = origin();
    let included = path.with_file_name("cell.inc");
    let source = "Scope ownership\n.include cell.inc\n.ends cell\nV1 in 0 1\nX1 in 0 cell\n.end\n";
    let contents = ".subckt cell a b\nR1 a b 1k\n";
    let mut input = HeadlessRunInput::new(source, &path, vec![op()]);
    input.resolver = HeadlessSourceResolver::Sealed(
        SealedSourceBundle::try_new_with_edges(
            [
                (path.clone(), source.into()),
                (included.clone(), contents.into()),
            ],
            [SealedSourceEdge {
                owner: path.clone(),
                requested_path: "cell.inc".into(),
                target: included.clone(),
            }],
        )
        .unwrap(),
    );
    let Err(HeadlessPreparationError::Parse(ParseError::MissingSubcircuitEnds(error))) =
        prepare_headless_run(input, &NoAbort)
    else {
        panic!("include EOF must reject its unterminated subcircuit");
    };
    assert_eq!(error.detected_at.path.as_deref(), Some(included.as_path()));
}

#[test]
fn multiple_captured_library_sections_share_one_source_member() {
    let path = origin();
    let library = path.with_file_name("divider.lib");
    let source =
        "Shared library\n.lib divider.lib upper\n.lib divider.lib lower\nV1 in 0 1\n.end\n";
    let contents = ".lib upper\nR1 in out 1k\n.endl upper\n.lib lower\nR2 out 0 1k\n.endl lower\n";
    let mut input = HeadlessRunInput::new(source, &path, vec![op()]);
    input.resolver = HeadlessSourceResolver::Sealed(
        SealedSourceBundle::try_new_with_edges(
            [
                (path.clone(), source.into()),
                (library.clone(), contents.into()),
            ],
            [SealedSourceEdge {
                owner: path.clone(),
                requested_path: "divider.lib".into(),
                target: library,
            }],
        )
        .unwrap(),
    );
    let prepared = prepare_headless_run(input, &NoAbort).unwrap();
    assert_eq!(prepared.metadata().sealed_source_dependencies.len(), 2);
    assert!((voltage(&execute(prepared)[0]) - 0.5).abs() < 1e-10);
}

#[test]
fn hierarchy_and_generated_task_decks_obey_preparation_limits() {
    let path = origin();
    let hierarchical =
        "Bounded hierarchy\n.subckt cell a b\nR1 a b 1k\nR2 a b 2k\n.ends\nX1 in 0 cell\n.end\n";
    let mut input = HeadlessRunInput::new(hierarchical, &path, vec![op()]);
    input.preparation_limits.max_flattened_elements = 1;
    assert!(matches!(
        prepare_headless_run(input, &NoAbort),
        Err(HeadlessPreparationError::ResourceLimit(
            ResourceLimitError {
                resource: ResourceKind::FlattenedElements,
                requested: 2,
                limit: 1,
            }
        ))
    ));

    // Source admission alone is insufficient: task cards are materialized
    // later, and that final deck needs the same hierarchy policy.
    let mut request = op();
    request
        .analysis
        .analysis_line
        .push_str("\nRextra in out 3k");
    let mut input = HeadlessRunInput::new(DIVIDER, &path, vec![request]);
    input.preparation_limits.max_flattened_elements = 3;
    assert!(matches!(
        prepare_headless_run(input, &NoAbort),
        Err(HeadlessPreparationError::ResourceLimit(
            ResourceLimitError {
                resource: ResourceKind::FlattenedElements,
                requested: 4,
                limit: 3,
            }
        ))
    ));
}

#[test]
fn generated_card_separators_count_towards_the_expanded_source_budget() {
    let path = origin();
    let request = op();
    let mut input = HeadlessRunInput::new(DIVIDER, &path, vec![request]);
    // The card also adds a newline. The final deck must be checked, not just
    // the sum of the original source and the card's content.
    input.preparation_limits.max_expanded_source_bytes = DIVIDER.len() + ".op".len();
    assert!(matches!(
        prepare_headless_run(input, &NoAbort),
        Err(HeadlessPreparationError::ResourceLimit(
            ResourceLimitError {
                resource: ResourceKind::ExpandedSourceBytes,
                ..
            }
        ))
    ));
}

#[test]
fn hierarchy_cancellation_retains_its_type_through_preparation_errors() {
    let parsed = rspice_core::Netlist::parse(DIVIDER).unwrap();
    let failure = validated_parsed_hierarchy_with_limits_and_abort(
        &parsed,
        ResourceLimits::default(),
        &CountingAbort::new(2),
    )
    .unwrap_err();
    assert!(failure.is_aborted());
    assert!(matches!(
        HeadlessPreparationError::from(failure),
        HeadlessPreparationError::Aborted
    ));
}

fn periodic_tasks() -> Vec<HeadlessTaskRequest> {
    let seed = op();
    let mut carrier = task(
        AnalysisSpec::Pss {
            method: rspice_simulation_contract::analysis_spec::PssMethod::Shooting,
            fundamental_freq: 1e3,
            tone_sources: vec!["V1".into()],
            tstab_periods: 1,
            points_per_period: 32,
            tolerance: 1e-6,
            oscillator_mode: false,
            oscillator_node: None,
            num_harmonics: 1,
            integration_method: None,
            tstab: 0.0,
            max_iterations: 20,
            abstol: 1e-12,
            damping: 1.0,
            max_period_change: 0.1,
            verbose: false,
        },
        ".pss FUND=1k HARMS=1 POINTS=32 TSTABPERIODS=1".into(),
    );
    carrier.dependencies.push(seed.instance_id);
    let mut spectrum = task(
        AnalysisSpec::PssSpectrum { num_harmonics: 1 },
        "* retain the exact PSS spectrum".into(),
    );
    spectrum.dependencies.push(carrier.instance_id);
    vec![seed, carrier, spectrum]
}

#[test]
fn shared_artifact_capture_executes_an_op_pss_spectrum_chain() {
    let path = origin();
    let source = "Periodic handoffs\nV1 out 0 SIN(0 1 1k)\nR1 out 0 1k\n.end\n";
    let snapshot = prepare_headless_run(
        HeadlessRunInput::new(source, &path, periodic_tasks()),
        &NoAbort,
    )
    .unwrap();
    let results = execute(snapshot);
    assert_eq!(results.len(), 3);
    assert!(matches!(&results[0], SimulationResult::DcOp(_)));
    assert!(matches!(
        &results[1],
        SimulationResult::Transient {
            periodic_state: Some(_),
            ..
        }
    ));
    let SimulationResult::Ac {
        frequencies,
        waveforms,
        ..
    } = &results[2]
    else {
        panic!("PSS spectrum result");
    };
    assert!(frequencies.contains(&1000.0));
    assert!(!waveforms.is_empty());
}

#[test]
fn shared_artifact_capture_rejects_foreign_consumers_and_invalid_results() {
    let path = origin();
    let source = "Bounded handoffs\nV1 out 0 SIN(0 1 1k)\nR1 out 0 1k\n.end\n";
    let requests = periodic_tasks();
    let prepare = |source: &str| {
        let snapshot = prepare_headless_run(
            HeadlessRunInput::new(source, &path, requests.clone()),
            &NoAbort,
        )
        .unwrap();
        PreparedRunAuthorization::default()
            .authorize_campaign_member(snapshot)
            .unwrap()
    };
    let mut tasks = prepare(source).into_tasks();
    let producer = tasks
        .pop_front()
        .unwrap()
        .resolve_dependency_artifacts(&HashMap::new())
        .unwrap()
        .artifact_producer()
        .unwrap();
    let foreign = prepare(&source.replace("1k\n.end", "2k\n.end"));
    let result = SimulationResult::DcOp(Box::new(crate::results::DcOpResult {
        mna_node_names: vec!["OUT".into()],
        mna_solution: vec![f64::NAN],
        ..Default::default()
    }));
    assert!(matches!(
        producer.capture(&result, foreign.tasks()),
        Err(crate::prepared_dependency::ExecutionArtifactError::StaleSnapshot { .. })
    ));
    assert!(
        producer.capture(&result, &tasks).is_err(),
        "a nonfinite OP solution must not become a dependency artifact"
    );
    assert!(
        producer
            .capture(&result, std::iter::empty())
            .unwrap()
            .is_none()
    );
}

/// A transient task that solves one member of the deck's own study or sweep.
fn member_task(cards: &str, member: crate::execution_options::FamilyMember) -> HeadlessTaskRequest {
    let mut request = task(
        AnalysisSpec::Transient {
            stop_time: 1e-5,
            step_time: 1e-6,
            start_time: 0.0,
            max_timestep: None,
            uic: false,
        },
        format!(".tran 1u 10u\n{cards}"),
    );
    request.label = member.label();
    request.analysis.spec_options.member = Some(member);
    request
}

/// The final `V(out)` of a member's transient, which must be a whole one.
fn final_output(result: &SimulationResult) -> f64 {
    let SimulationResult::Transient {
        time, waveforms, ..
    } = result
    else {
        panic!("a member is solved as a transient, got {result:?}")
    };
    let output = &waveforms
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("out"))
        .unwrap_or_else(|| panic!("V(out) among {:?}", waveforms.keys().collect::<Vec<_>>()))
        .1
        .y_values;
    assert_eq!(output.len(), time.len(), "a full waveform per member");
    assert!(time.len() > 2, "a full waveform per member");
    *output.read_whole().unwrap().last().unwrap()
}

#[test]
fn a_monte_carlo_trial_task_solves_the_transient_of_the_trial_the_whole_study_draws() {
    use crate::execution_options::FamilyMember;
    use rspice_simulation_contract::analysis_spec::McVariationSource;
    let path = origin();
    let source =
        "Trial divider\n.param r={agauss(1k,100,1)}\nV1 in 0 1\nR1 in out {r}\nR2 out 0 1k\n.end\n";
    let card = ".mc 4 seed 9";
    // The engine's own Monte Carlo transient over the whole study: the `r`
    // each trial draws.
    let deck = format!(
        "{}\n.tran 1u 10u\n{card}\n.end\n",
        source.trim_end_matches(".end\n")
    );
    let netlist = rspice_core::Netlist::parse(&deck).unwrap();
    let mut study = rspice_core::engine::MonteCarloStudyConfig::new(4, 9, vec!["r".into()]);
    study.variation_source = rspice_core::engine::MonteCarloVariationSource::DeckStatistics;
    let drawn = std::sync::Mutex::new(std::collections::BTreeMap::new());
    rspice_core::Engine::new(Default::default())
        .run_monte_carlo_measurements_with_abort(
            &netlist,
            &study,
            &NoAbort,
            |_, trial, index, _| {
                let (_, r) = trial
                    .params
                    .all_params()
                    .into_iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case("r"))
                    .unwrap();
                drawn.lock().unwrap().insert(index, r);
                Ok(vec![r])
            },
        )
        .unwrap();
    let drawn = drawn.into_inner().unwrap();
    assert_eq!(drawn.len(), 4);
    let trials: Vec<_> = (0..4)
        .map(|index| {
            member_task(
                card,
                FamilyMember::MonteCarloTrial {
                    index,
                    variation_source: McVariationSource::DeckStatistics,
                },
            )
        })
        .collect();
    let snapshot =
        prepare_headless_run(HeadlessRunInput::new(source, &path, trials), &NoAbort).unwrap();
    let results = execute(snapshot);
    assert_eq!(results.len(), 4);
    for (index, result) in results.iter().enumerate() {
        let r = drawn[&index];
        let expected = 1e3 / (r + 1e3);
        let actual = final_output(result);
        assert!(
            (actual - expected).abs() <= 1e-9,
            "trial {index}: V(out) {actual} against {expected} for r = {r}"
        );
    }
    // The trials vary: no two drew the same resistance.
    let values: Vec<f64> = results.iter().map(final_output).collect();
    for (index, value) in values.iter().enumerate() {
        assert!(values[index + 1..].iter().all(|other| other != value));
    }
}

#[test]
fn a_step_point_task_solves_the_transient_of_its_point() {
    use crate::execution_options::FamilyMember;
    let path = origin();
    let source = "Point divider\n.param r=1k\nV1 in 0 1\nR1 in out {r}\nR2 out 0 1k\n.end\n";
    let card = ".step param r list 1k 2k 3k";
    let points: Vec<_> = (0..3)
        .map(|index| member_task(card, FamilyMember::StepPoint { index }))
        .collect();
    let snapshot =
        prepare_headless_run(HeadlessRunInput::new(source, &path, points), &NoAbort).unwrap();
    let results = execute(snapshot);
    for (result, r) in results.iter().zip([1e3, 2e3, 3e3]) {
        let expected = 1e3 / (r + 1e3);
        let actual = final_output(result);
        assert!((actual - expected).abs() <= 1e-9, "r = {r}: {actual}");
    }
}

/// A trial whose design calls `$finish` returns its transient up to the
/// finish, with the finish named in its checks, as a plain transient does.
#[test]
fn a_trial_that_ends_in_finish_returns_its_transient_up_to_the_finish() {
    use crate::execution_options::FamilyMember;
    use rspice_core::{ModelFinishPoint, ModelFinishTask};
    use rspice_simulation_contract::analysis_spec::McVariationSource;
    let directory = std::env::temp_dir().join(format!(
        "rspice-headless-trial-finish-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("ender.va"),
        "`timescale 1ns/1ns\nmodule ender(p, n);\n  inout p, n;\n  electrical p, n;\n  \
         initial begin\n    #5 $finish;\n  end\n  analog I(p, n) <+ V(p, n) / 1000.0;\nendmodule\n",
    )
    .unwrap();
    let path = directory.join("trial.cir");
    let source = "Trial finish\n.param r={agauss(1k,100,1)}\nV1 a 0 1\nR1 a p {r}\nx1 p 0 ender\n\
                  .va \"ender.va\" ender\n.end\n";
    let sealed = crate::netlist_preparation::seal_deck_hdl_sources(
        source,
        Some(&path),
        &crate::netlist_preparation::IncludeSearchChain::default(),
        rspice_core::ResourceLimits::default(),
    )
    .unwrap();
    let mut trial = task(
        AnalysisSpec::Transient {
            stop_time: 20e-9,
            step_time: 1e-9,
            start_time: 0.0,
            max_timestep: None,
            uic: false,
        },
        ".tran 1n 20n\n.mc 2 seed 3".into(),
    );
    trial.analysis.spec_options.member = Some(FamilyMember::MonteCarloTrial {
        index: 1,
        variation_source: McVariationSource::DeckStatistics,
    });
    let mut input = HeadlessRunInput::new(&sealed.source, &path, vec![trial]);
    input.veriloga_runtimes = sealed.runtimes;
    let results = execute(prepare_headless_run(input, &NoAbort).unwrap());
    let _ = std::fs::remove_dir_all(&directory);
    let SimulationResult::Transient {
        time,
        waveforms,
        checks,
        ..
    } = &results[0]
    else {
        panic!("a trial is solved as a transient, got {:?}", results[0])
    };
    let finish = checks
        .finish
        .as_ref()
        .expect("the trial's checks name the task that ended it");
    assert_eq!(finish.task, ModelFinishTask::Finish);
    assert_eq!(finish.instance, "x1");
    let ModelFinishPoint::Transient { time: at } = finish.point else {
        panic!("a transient finish: {finish:?}")
    };
    assert!((at - 5e-9).abs() < 1e-18, "finished at {at:e}");
    // The waveform runs to the finish and stops there.
    let last = *time.read_whole().unwrap().last().unwrap();
    assert!(time.len() > 2, "{} points", time.len());
    assert!((last - at).abs() < 1e-15, "the waveform ends at {last:e}");
    let p = &waveforms
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("p"))
        .unwrap()
        .1
        .y_values;
    assert_eq!(p.len(), time.len());
    // The trial drew its own resistance: the divider is off its nominal half.
    let end = *p.read_whole().unwrap().last().unwrap();
    assert!((end - 0.5).abs() > 1e-6, "V(p) {end}");
}

#[test]
fn a_member_outside_its_study_or_sweep_is_refused_by_name() {
    use crate::execution_options::FamilyMember;
    use rspice_simulation_contract::analysis_spec::McVariationSource;
    let path = origin();
    let source = "Member divider\n.param r=1k\nV1 in 0 1\nR1 in out {r}\nR2 out 0 1k\n.end\n";
    for (cards, member, message) in [
        (
            ".mc 2 seed 1",
            FamilyMember::MonteCarloTrial {
                index: 2,
                variation_source: McVariationSource::ParameterTolerance,
            },
            "trial 2 is outside the deck's .MC study, whose trials are 0 to 1",
        ),
        (
            ".step param r list 1k 2k",
            FamilyMember::StepPoint { index: 2 },
            "point 2 is outside the deck's .STEP sweep of 2 points",
        ),
        (
            "",
            FamilyMember::StepPoint { index: 0 },
            "point 0 names the deck's .STEP sweep, and the deck has no .STEP card",
        ),
    ] {
        let snapshot = prepare_headless_run(
            HeadlessRunInput::new(source, &path, vec![member_task(cards, member)]),
            &NoAbort,
        )
        .unwrap();
        let dispatch = PreparedRunAuthorization::default()
            .authorize_campaign_member(snapshot)
            .unwrap();
        let task = dispatch.into_tasks().pop_front().unwrap();
        let mut runner = SimulationRunner::new();
        runner
            .start_prepared(
                task.resolve_dependency_artifacts(&HashMap::new()).unwrap(),
                false,
            )
            .unwrap();
        let error = loop {
            if let Some(result) = runner.poll_result() {
                break result.expect_err("a member outside its family is refused");
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        assert!(error.to_string().contains(message), "{error}");
    }
}

fn checkpoint_transient(resume_at: Option<f64>) -> HeadlessTaskRequest {
    let mut request = task(
        AnalysisSpec::Transient {
            stop_time: 1e-5,
            step_time: 1e-7,
            start_time: 0.0,
            max_timestep: None,
            uic: false,
        },
        ".tran 0.1u 10u".into(),
    );
    match resume_at {
        None => {
            request.label = "uninterrupted".into();
            request.analysis.spec_options.tran_checkpoint =
                Some(crate::transient_checkpoint::TransientCheckpointRequest {
                    times: vec![4e-6],
                    resume: None,
                });
        }
        Some(time) => {
            request.label = format!("resumed@{time:e}");
            request.analysis.spec_options.resume_at = Some(time);
        }
    }
    request
}

const RC_PULSE: &str =
    "Checkpointed RC\nV1 in 0 PULSE(0 1 1u 0.2u 0.2u 2u 5u)\nR1 in out 1k\nC1 out 0 1n\n.end\n";

#[test]
fn a_resume_continues_the_transient_of_the_same_run_from_the_checkpoint_it_captured() {
    let path = origin();
    let producer = checkpoint_transient(None);
    let mut resume = checkpoint_transient(Some(4e-6));
    resume.dependencies.push(producer.instance_id);
    let snapshot = prepare_headless_run(
        HeadlessRunInput::new(RC_PULSE, &path, vec![producer, resume]),
        &NoAbort,
    )
    .unwrap();
    let results = execute(snapshot);
    let trace = |result: &SimulationResult| {
        let SimulationResult::Transient {
            time, waveforms, ..
        } = result
        else {
            panic!("a transient, got {result:?}")
        };
        let (_, output) = waveforms
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("out"))
            .unwrap();
        (time.clone(), output.y_values.clone())
    };
    let (full_time, full) = trace(&results[0]);
    let (resumed_time, resumed) = trace(&results[1]);
    assert!(
        resumed_time.read_whole().unwrap()[0] >= 4e-6 * (1.0 - 1e-12),
        "{}",
        resumed_time.read_whole().unwrap()[0]
    );
    assert_eq!(
        resumed_time.read_whole().unwrap().last(),
        full_time.read_whole().unwrap().last()
    );
    let mut shared = 0;
    for (time, value) in resumed_time
        .read_whole()
        .unwrap()
        .iter()
        .zip(resumed.read_whole().unwrap().iter())
    {
        if let Some(index) = full_time
            .read_whole()
            .unwrap()
            .iter()
            .position(|t| t.to_bits() == time.to_bits())
        {
            shared += 1;
            assert!(
                (full.read_whole().unwrap()[index] - value).abs() <= 1e-12,
                "at {time:e}: {} uninterrupted, {value} resumed",
                full.read_whole().unwrap()[index]
            );
        }
    }
    // The continuation is the uninterrupted run's own: it lands on the same
    // accepted times after the checkpoint.
    assert!(
        shared * 10 >= resumed_time.len() * 9,
        "{shared} of {}",
        resumed_time.len()
    );
}

#[test]
fn a_resume_whose_producer_schedules_no_checkpoint_there_is_refused_before_solving() {
    let path = origin();
    let producer = checkpoint_transient(None);
    let mut resume = checkpoint_transient(Some(5e-6));
    resume.dependencies.push(producer.instance_id);
    let error = prepare_headless_run(
        HeadlessRunInput::new(RC_PULSE, &path, vec![producer, resume]),
        &NoAbort,
    )
    .expect_err("an unscheduled resume time is refused at preparation");
    assert!(
        error
            .to_string()
            .contains("schedules no checkpoint at that time"),
        "{error}"
    );
}
