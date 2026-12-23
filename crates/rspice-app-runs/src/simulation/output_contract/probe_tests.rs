//! Physical probe semantics through prepared solver execution.
//! Ground has no solved unknown; numeric-looking node names do. AC differences
//! must subtract rectangular components before computing display magnitudes.

use super::fixtures::{output, run};
use super::*;
use crate::state::{OutputSelectionMode, SimulationRun};

const DECK: &str =
    "Grounded probes\nV1 pos 0 DC 2 AC 1 0\nV2 neg 0 DC -1 AC 1 180\nR1 pos neg 1k\n.end\n";

#[test]
fn save_all_keeps_dc_sweeps_and_native_noise_results() {
    let automatic =
        output("V(pos)", "V(pos)").with_origin(crate::state::SavedOutputOrigin::Automatic);
    let dc_run = run(
        DECK,
        dc(false, false),
        std::slice::from_ref(&automatic),
        OutputSelectionMode::SaveAll,
    );
    let result = &dc_run.analyses[0];
    assert!(result.success, "{:?}", result.error_message);
    let wave = result
        .waveforms
        .iter()
        .find(|wave| wave.name == "V(pos)")
        .expect("V(pos)");
    assert_eq!(wave.x.samples(..).collect::<Vec<_>>(), [-1.0, 0.0, 1.0]);
    assert_eq!(wave.y.samples(..).collect::<Vec<_>>(), [-1.0, 0.0, 1.0]);
    assert_eq!(result.saved_output_receipts.len(), 1);
    result.validate_retained_evidence().unwrap();

    let noise = AnalysisSpec::Noise {
        output_node: "out".into(),
        reference_node: "0".into(),
        input_source: "V1".into(),
        start_freq: 1e3,
        stop_freq: 1e3,
        points_per_decade: 1,
        sweep: NoiseSweepType::Linear,
        explicit_frequencies: None,
        data_table_name: None,
        parameter_columns: Vec::new(),
        contribution_detail: Default::default(),
        integration_mode: crate::simulation::config::NoiseIntegrationMode::Disabled,
        temperature: 300.0,
    };
    let id = AnalysisInstanceId::new();
    assert!(
        compile_saved_output_contracts(&automatic, [(id, &noise)])
            .unwrap()
            .is_empty()
    );
    let mut authored = automatic.clone();
    authored.origin = crate::state::SavedOutputOrigin::Plan;
    authored.compatible_analyses = SavedOutputCompatibility::only(AnalysisInstanceId::new());
    assert!(
        compile_saved_output_contracts(&authored, [(id, &noise)]).is_err(),
        "an incompatible explicit request must still be refused"
    );
    let noise_run = run(
        "Noise automatic\nV1 in 0 AC 1\nR1 in out 1k\nR2 out 0 1k\n.end\n",
        noise,
        &[automatic],
        OutputSelectionMode::SaveAll,
    );
    let result = noise_run.analyses.last().unwrap();
    assert_eq!(result.analysis_type, crate::state::AnalysisType::Noise);
    assert!(result.success, "{:?}", result.error_message);
    assert!(
        !result.waveforms.is_empty(),
        "saving everything erased the noise spectra"
    );
    assert!(result.waveforms.iter().any(|wave| {
        wave.y
            .read_whole()
            .unwrap()
            .iter()
            .any(|value| *value > 0.0)
    }));
    assert!(result.saved_output_receipts.is_empty());
    result.validate_retained_evidence().unwrap();
    let mut explicit = result.clone();
    apply_saved_output_policy(
        &mut explicit,
        crate::simulation::execution::SavePolicy::PlanOwned {
            output_selection_mode: OutputSelectionMode::ExplicitOnly,
            retained_dataset_limit: 10,
            maximum_storage_bytes: None,
            live_streaming_enabled: false,
            retain_failure_diagnostics: true,
        },
        &[],
    );
    assert!(
        explicit.waveforms.is_empty(),
        "explicit-only selection still selects no waveforms"
    );
}

#[test]
fn hb_device_current_saved_terminal_probes_preserve_hierarchy_phase_and_receipts() {
    let outputs = [
        ("Gate", "@/X1/M1[ig]"),
        ("Drain", "@/X1/M1[id]"),
        ("Drive", "I(VG)"),
    ]
    .map(|(name, expression)| output(name, expression));
    let mut outputs: Vec<SavedOutput> =
        serde_json::from_str(&serde_json::to_string(&outputs).unwrap()).unwrap();
    let mut deferred = output("Deferred gate", "@/X1/M1[ig]");
    deferred.save = false;
    outputs.push(deferred);
    assert!(rspice_vocabulary::raw_probe::validate_raw_probe("@M1[gm]").is_err());
    assert!(rspice_vocabulary::raw_probe::validate_raw_probe("@M1[ig]garbage").is_err());
    let deck = "Terminal currents\nVG gate 0 SIN(-1 .001 8meg)\nX1 gate cell\n.subckt cell g\nM1 0 g 0 0 nm L=1u W=10u M=3\n.model nm NMOS LEVEL=1 VTO=.7 KP=2e-5 TOX=20n CGSO=1e-10 CGDO=1e-10 CGBO=1e-11\n.ends\n.options GMIN=0\n.end\n";
    let config = rspice_simulation_contract::hb_draft::HbConfig {
        fundamental_freq: 8e6,
        num_harmonics: 3,
        fundamental_source: Some("VG".into()),
        additional_tones: Vec::new(),
        reltol: 1e-9,
        abstol: 1e-12,
        maxiter: 40,
        damping: 1.0,
        min_damping: 0.01,
        oversample: 2,
        collocation_points: None,
        max_mixing_order: 3,
        solver: rspice_simulation_contract::hb_draft::HbSolverType::Newton,
        gmres_restart: 12,
        source_stepping: false,
        use_exact_jacobian: true,
        verbose: false,
    };
    let spec = rspice_simulation::analysis_preparation::build_harmonic_balance_spec(
        &rspice_simulation_contract::hb_draft::HbDialogState::from_config(&config),
    )
    .unwrap();
    let instance = AnalysisInstanceId::new();
    let mut contracts = outputs
        .iter()
        .map(|output| {
            PreparedSavedOutput::prepare(output, instance, &spec)
                .unwrap()
                .unwrap()
        })
        .collect::<Vec<_>>();
    PreparedSavedOutput::bind_deck(&mut contracts, &rspice_core::Netlist::parse(deck).unwrap())
        .unwrap();
    let source = rspice_simulation::netlist_preparation::splice_before_terminal_end_card(
        deck,
        &config.to_spice(),
    );
    let mut analysis = crate::simulation::results::retained_manual_fixture(
        &source,
        crate::state::AnalysisType::HarmonicBalance,
    );
    apply_saved_output_policy(
        &mut analysis,
        crate::simulation::execution::SavePolicy::PlanOwned {
            output_selection_mode: OutputSelectionMode::ExplicitOnly,
            retained_dataset_limit: 10,
            maximum_storage_bytes: None,
            live_streaming_enabled: false,
            retain_failure_diagnostics: true,
        },
        &contracts,
    );
    let state = crate::simulation::controller::test_execution::dc_history::history(analysis);
    let stored = crate::io::capture_simulation_results(&state);
    stored.validate().unwrap();
    let loaded: crate::io::project_io::ProjectSimulationResults =
        serde_json::from_str(&serde_json::to_string(&stored).unwrap()).unwrap();
    let mut state = crate::io::simulation_state_from_results(loaded).unwrap();
    let run = &mut state.retained.runs[0];
    materialize_deferred_saved_output(&mut run.analyses[0], 3).unwrap();
    let gate = materialized(run, "Gate", 1)[0];
    let drain = materialized(run, "Drain", 1)[0];
    let drive = materialized(run, "Drive", 1)[0];
    let deferred = materialized(run, "Deferred gate", 1)[0];
    assert_eq!(deferred.y, gate.y);
    assert_eq!(
        deferred.complex.as_ref().unwrap().real,
        gate.complex.as_ref().unwrap().real
    );
    for wave in [gate, drain, drive] {
        assert_eq!(wave.unit.as_deref(), Some("A"));
        assert_eq!(
            wave.x.samples(..).collect::<Vec<_>>(),
            [0.0, 8e6, 16e6, 24e6]
        );
    }
    let gate = gate.complex.as_ref().unwrap();
    let drain = drain.complex.as_ref().unwrap();
    let drive = drive.complex.as_ref().unwrap();
    assert!(gate.real.read_whole().unwrap()[1] > 1e-9);
    assert!(drain.real.read_whole().unwrap()[1] < -1e-10);
    for h in 0..4 {
        assert!(
            (gate.real.read_whole().unwrap()[h] + drive.real.read_whole().unwrap()[h]).abs()
                < 1e-13
        );
        assert!(
            (gate.imag.read_whole().unwrap()[h] + drive.imag.read_whole().unwrap()[h]).abs()
                < 1e-13
        );
    }
    run.analyses[0].saved_output_receipts[0]
        .source_bindings
        .as_mut()
        .unwrap()
        .references
        .insert(
            "@/x1/m1[ig]".to_owned(),
            crate::state::SavedOutputBoundSource::Ground,
        );
    assert!(run.analyses[0].validate_retained_evidence().is_err());
}

fn dc(nested: bool, retraced: bool) -> AnalysisSpec {
    AnalysisSpec::DcSweep {
        source_name: "V1".to_owned(),
        start: -1.0,
        stop: 1.0,
        step: 1.0,
        outer: nested
            .then(|| rspice_simulation_contract::config::DcOuterSweep {
                source: "V2".to_owned(),
                start: -1.0,
                stop: 0.0,
                step: 1.0,
                mode: Default::default(),
            })
            .into_iter()
            .collect(),
        hysteresis: retraced,
        modes: Default::default(),
    }
}

#[test]
fn dc_output_forecasts_count_authored_modes_and_both_retrace_members() {
    use crate::simulation::config::DcAxisMode;
    for (mode, count) in [
        (DcAxisMode::Linear, 8),
        (
            DcAxisMode::List {
                values: vec![1.0, 2.0, 4.0, 8.0],
            },
            4,
        ),
        (
            DcAxisMode::Decade {
                points_per_decade: 1,
            },
            1,
        ),
        (
            DcAxisMode::Octave {
                points_per_octave: 1,
            },
            4,
        ),
    ] {
        for (nested, retraced, multiplier) in
            [(false, false, 1), (false, true, 2), (true, false, 3)]
        {
            let spec = AnalysisSpec::DcSweep {
                source_name: "V1".into(),
                start: 1.0,
                stop: 8.0,
                step: 1.0,
                outer: nested
                    .then(|| rspice_simulation_contract::config::DcOuterSweep {
                        source: "V2".into(),
                        start: 0.0,
                        stop: 0.0,
                        step: 0.0,
                        mode: DcAxisMode::List {
                            values: vec![0.0, 1.0, 3.0],
                        },
                    })
                    .into_iter()
                    .collect(),
                hysteresis: retraced,
                modes: crate::simulation::config::DcSweepModes {
                    primary: mode.clone(),
                },
            };
            let output = output("V(pos)", "V(pos)");
            let report = preflight_saved_output(&output, [(AnalysisInstanceId::new(), &spec)]);
            assert_eq!(
                report.storage_estimate(),
                &SavedOutputStorageEstimate::ExactBytes(count * multiplier * 16),
                "{mode:?}, nested={nested}, retraced={retraced}"
            );
        }
    }
}

fn ac() -> AnalysisSpec {
    AnalysisSpec::Ac {
        start_freq: 1.0,
        stop_freq: 10.0,
        points_per_unit: 3,
        sweep: FrequencySweep::Linear,
    }
}

fn execute(spec: AnalysisSpec, outputs: &[SavedOutput]) -> SimulationRun {
    run(DECK, spec, outputs, OutputSelectionMode::ExplicitOnly)
}

fn materialized<'a>(run: &'a SimulationRun, name: &str, count: usize) -> Vec<&'a RetainedTrace> {
    run.validate_provenance().unwrap();
    assert!(run.success);
    assert_eq!(run.analyses.len(), 1);
    let analysis = &run.analyses[0];
    assert!(analysis.success, "{:?}", analysis.error_message);
    let receipt = analysis
        .saved_output_receipts
        .iter()
        .find(|r| r.name == name)
        .unwrap();
    let names = receipt
        .status
        .materialized_waveforms()
        .map(|(name, _)| name)
        .collect::<Vec<_>>();
    assert_eq!(names.len(), count, "{name}: {:?}", receipt.status);
    names
        .into_iter()
        .map(|name| analysis.waveforms.iter().find(|w| w.name == name).unwrap())
        .collect()
}

fn assert_close(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-10, "{actual} != {expected}");
}

fn assert_ground(spec: AnalysisSpec, members: usize) {
    let is_ac = matches!(spec, AnalysisSpec::Ac { .. });
    let is_dc = matches!(spec, AnalysisSpec::DcSweep { .. });
    let outputs = [
        ("Positive", "V(pos,0)"),
        ("Negative", "V(0,pos)"),
        ("Ground", "V(0)"),
        ("Ground difference", "V(0,0)"),
    ]
    .map(|(name, expression)| output(name, expression));
    let run = execute(spec, &outputs);
    for (name, sign) in [
        ("Positive", 1.0),
        ("Negative", -1.0),
        ("Ground", 0.0),
        ("Ground difference", 0.0),
    ] {
        for wave in materialized(&run, name, members) {
            assert_eq!(wave.unit.as_deref(), Some("V"));
            for (&x, &y) in wave
                .x
                .read_whole()
                .unwrap()
                .iter()
                .zip(wave.y.read_whole().unwrap().iter())
            {
                assert_close(
                    y,
                    if is_ac {
                        f64::abs(sign)
                    } else {
                        sign * if is_dc { x } else { 2.0 }
                    },
                );
            }
            if is_ac {
                let complex = wave
                    .complex
                    .as_ref()
                    .expect("an AC ground reference retains phase");
                for (&real, &imag) in complex
                    .real
                    .read_whole()
                    .unwrap()
                    .iter()
                    .zip(complex.imag.read_whole().unwrap().iter())
                {
                    assert_close(real, sign);
                    assert_close(imag, 0.0);
                }
            }
        }
    }
}

/// An operating point answers the current into a device's pin from the
/// point's device report, as a transient answers it from its trace: all the
/// drain takes, the drain supply gives.
#[test]
fn an_operating_point_answers_a_terminal_current() {
    let run = run(
        "Pin current\nVD d 0 DC 2\nVG g 0 DC 1.5\nM1 d g 0 0 nm\n\
         .model nm nmos level=1 vto=0.5 kp=1e-4\n.end\n",
        AnalysisSpec::dc_op(),
        &[output("Drain", "@m1[id]"), output("Supply", "I(VD)")],
        OutputSelectionMode::ExplicitOnly,
    );
    let value = |name: &str| {
        let wave = materialized(&run, name, 1)[0];
        wave.y.read_whole().unwrap()[0]
    };
    let drain = value("Drain");
    assert!(drain > 1e-6, "the transistor conducts: {drain}");
    assert_close(drain, -value("Supply"));
}

#[test]
fn operating_point_ground_probes_use_the_solved_scalar_basis() {
    assert_ground(AnalysisSpec::dc_op(), 1);
}

#[test]
fn dc_ground_probes_use_the_solved_primary_axis() {
    assert_ground(dc(false, false), 1);
}

#[test]
fn nested_ground_probes_retain_every_member() {
    assert_ground(dc(true, false), 2);
}

#[test]
fn retraced_ground_probes_retain_both_traversals() {
    assert_ground(dc(false, true), 2);
}

#[test]
fn transient_ground_probes_use_accepted_times() {
    assert_ground(
        AnalysisSpec::Transient {
            stop_time: 1e-5,
            step_time: 1e-6,
            start_time: 0.0,
            max_timestep: Some(1e-6),
            uic: false,
        },
        1,
    );
}

#[test]
fn ac_ground_probes_preserve_polarity_as_phase() {
    assert_ground(ac(), 1);
}

#[test]
fn ac_differential_magnitude_comes_from_the_complex_difference() {
    let run = execute(ac(), &[output("Difference", "V(pos,neg)")]);
    let wave = materialized(&run, "Difference", 1)[0];
    let complex = wave.complex.as_ref().unwrap();
    for ((&magnitude, &real), &imag) in wave
        .y
        .read_whole()
        .unwrap()
        .iter()
        .zip(complex.real.read_whole().unwrap().iter())
        .zip(complex.imag.read_whole().unwrap().iter())
    {
        assert_close(real, 2.0);
        assert_close(imag, 0.0);
        assert_close(magnitude, real.hypot(imag));
    }
}

#[test]
fn authoring_accepted_probe_spacing_executes_in_scalar_and_family_results() {
    for (spec, members) in [(AnalysisSpec::dc_op(), 1), (dc(true, false), 2)] {
        let run = execute(spec, &[output("Spaced", " V ( pos ) ")]);
        for wave in materialized(&run, "Spaced", members) {
            assert_eq!(wave.unit.as_deref(), Some("V"));
        }
    }
}

#[test]
fn derived_ground_probes_execute_in_scalar_and_family_results() {
    for (spec, members, is_dc) in [
        (AnalysisSpec::dc_op(), 1, false),
        (dc(true, false), 2, true),
    ] {
        let run = execute(spec, &[output("Derived", "V(pos) - V(0)")]);
        for wave in materialized(&run, "Derived", members) {
            for (&x, &y) in wave
                .x
                .read_whole()
                .unwrap()
                .iter()
                .zip(wave.y.read_whole().unwrap().iter())
            {
                assert_close(y, if is_dc { x } else { 2.0 });
            }
        }
    }
}

#[test]
fn numeric_looking_node_names_are_not_numeric_values() {
    let deck = "Literal node identities\nV1 00 0 2\nV2 001 0 3\nV3 1k 0 4\nR1 00 0 1k\nR2 001 0 1k\nR3 1k 0 1k\n.end\n";
    let outputs = [
        output("Raw", "V(00)"),
        output("Sum", "V(00) + V(001) + V(1k)"),
    ];
    let run = run(
        deck,
        AnalysisSpec::dc_op(),
        &outputs,
        OutputSelectionMode::ExplicitOnly,
    );
    assert_close(
        materialized(&run, "Raw", 1)[0].y.read_whole().unwrap()[0],
        2.0,
    );
    assert_close(
        materialized(&run, "Sum", 1)[0].y.read_whole().unwrap()[0],
        9.0,
    );
}

#[test]
fn absent_non_ground_nodes_remain_unavailable() {
    for spec in [AnalysisSpec::dc_op(), dc(true, false), ac()] {
        let outputs = ["V(pos,missing)", "V(missing,0)", "V(missing)"]
            .map(|expression| output(expression, expression));
        let run = execute(spec, &outputs);
        run.validate_provenance().unwrap();
        assert!(run.success);
        assert_eq!(run.analyses[0].saved_output_receipts.len(), outputs.len());
        assert!(
            run.analyses[0]
                .saved_output_receipts
                .iter()
                .all(|receipt| matches!(
                    receipt.status,
                    SavedOutputMaterializationStatus::Unavailable { .. }
                ))
        );
    }
}

#[test]
fn incomplete_ac_phase_evidence_is_rejected_for_differential_arithmetic() {
    let plain = RetainedTrace::new("V(pos)", vec![1.0, 2.0], vec![1.0, 1.0], "#fff").with_unit("V");
    let complex = RetainedTrace::new("V(neg)", vec![1.0, 2.0], vec![1.0, 1.0], "#fff")
        .with_unit("V")
        .with_complex_components("V(neg)", vec![-1.0, -1.0], vec![0.0, 0.0]);
    for require_complex in [false, true] {
        assert!(
            resolve_raw_probe(
                "V(pos,neg)",
                &[plain.clone(), complex.clone()],
                "diff",
                require_complex
            )
            .is_err()
        );
    }
    assert!(resolve_raw_probe("V(0,pos)", std::slice::from_ref(&plain), "diff", true).is_err());
    let mut negative = plain.clone();
    negative.name = "V(neg)".to_owned();
    assert!(resolve_raw_probe("V(pos,neg)", &[plain.clone(), negative], "diff", true).is_err());
    let malformed = plain.with_complex_components("V(pos)", vec![1.0], vec![0.0]);
    assert!(resolve_raw_probe("V(pos,neg)", &[malformed, complex], "diff", true).is_err());
    assert!(resolve_raw_probe("V(0)", &[], "ground", true).is_err());
}

#[test]
fn ground_and_spaced_probes_evaluate_after_project_reload() {
    for spec in [ac(), dc(true, false)] {
        let is_ac = matches!(spec, AnalysisSpec::Ac { .. });
        let mut output = output("Deferred ground", " V ( 0, pos ) ");
        assert_eq!(output.inferred_unit(), "volts");
        output.save = false;
        let run = execute(spec, &[output]);
        run.validate_provenance().unwrap();
        let mut state = crate::state::SimulationState::default();
        state.retained.next_run_id = run.id;
        state.retained.runs = vec![run].into();
        let snapshot = crate::io::capture_simulation_results(&state);
        snapshot.validate().unwrap();
        let restored: crate::io::project_io::ProjectSimulationResults =
            serde_json::from_slice(&serde_json::to_vec(&snapshot).unwrap()).unwrap();
        crate::io::restore_simulation_results(restored, &mut state).unwrap();
        let mut analysis = state.retained.runs[0].analyses[0].clone();
        materialize_deferred_saved_output(&mut analysis, 0).unwrap();
        analysis.validate_retained_evidence().unwrap();
        let names = analysis.saved_output_receipts[0]
            .status
            .materialized_waveforms()
            .collect::<Vec<_>>();
        assert_eq!(names.len(), if is_ac { 1 } else { 2 });
        for (name, _) in names {
            let wave = analysis
                .waveforms
                .iter()
                .find(|wave| wave.name == name)
                .unwrap();
            assert_eq!(wave.unit.as_deref(), Some("V"));
            for (&x, &y) in wave
                .x
                .read_whole()
                .unwrap()
                .iter()
                .zip(wave.y.read_whole().unwrap().iter())
            {
                assert_close(y, if is_ac { 1.0 } else { -x });
            }
            if is_ac {
                assert!(
                    wave.complex
                        .as_ref()
                        .unwrap()
                        .real
                        .read_whole()
                        .unwrap()
                        .iter()
                        .all(|&real| (real + 1.0).abs() < 1e-10)
                );
            }
        }
    }
}

/// A run keeps a module's variable by the name a deck reads it by, `X1:vin`,
/// never as a node's voltage: Save all keeps it beside the nodes, and an
/// output of `@x1[vin]` reads it in a transient as in an operating point.
#[test]
fn a_run_keeps_a_module_variable_by_its_own_name() {
    let directory = std::env::temp_dir().join(format!(
        "rspice_app_runs_module_variable_{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).expect("create the model directory");
    let model = directory.join("follower.va");
    std::fs::write(
        &model,
        "`include \"disciplines.vams\"\n\
         module follower(inp, out);\n\
         \x20 inout inp, out;\n\
         \x20 electrical inp, out;\n\
         \x20 (* units=\"V\", desc=\"Input voltage.\" *) real vin;\n\
         \x20 analog begin\n\
         \x20   vin = V(inp);\n\
         \x20   I(out) <+ (V(out) - 2.0 * vin) / 1000.0;\n\
         \x20 end\n\
         endmodule\n",
    )
    .expect("write the model");
    let deck = format!(
        "Module variable\nV1 in 0 DC 0.5 SIN(0.5 0.25 100meg)\nX1 in out follower\n\
         R1 out 0 1k\n.va \"{}\" follower\n.end\n",
        model.display().to_string().replace('\\', "/")
    );
    let transient = AnalysisSpec::Transient {
        stop_time: 1e-8,
        step_time: 1e-10,
        start_time: 0.0,
        max_timestep: Some(1e-10),
        uic: false,
    };
    let everything = run(&deck, transient.clone(), &[], OutputSelectionMode::SaveAll);
    let asked = [output("Input", "@x1[vin]"), output("Node", "V(in)")];
    let transient = run(&deck, transient, &asked, OutputSelectionMode::ExplicitOnly);
    let point = run(
        &deck,
        AnalysisSpec::dc_op(),
        &asked,
        OutputSelectionMode::ExplicitOnly,
    );
    let _ = std::fs::remove_dir_all(&directory);

    let kept = everything.analyses[0]
        .waveforms
        .iter()
        .map(|wave| (wave.name.as_str(), wave.unit.as_deref()))
        .collect::<Vec<_>>();
    assert!(kept.contains(&("X1:vin", Some("V"))), "{kept:?}");
    assert!(
        !kept.iter().any(|(name, _)| name.starts_with("V(X1:")),
        "{kept:?}"
    );
    for run in [&transient, &point] {
        let samples = |name: &str| {
            materialized(run, name, 1)[0]
                .y
                .read_whole()
                .unwrap()
                .to_vec()
        };
        let (input, node) = (samples("Input"), samples("Node"));
        assert_eq!(input.len(), node.len());
        for (input, node) in input.iter().zip(&node) {
            assert_close(*input, *node);
        }
    }
}

fn follower_model(tag: &str) -> (std::path::PathBuf, String) {
    let directory =
        std::env::temp_dir().join(format!("rspice_app_runs_{tag}_{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("create the model directory");
    let model = directory.join("follower.va");
    std::fs::write(
        &model,
        "`include \"disciplines.vams\"\n\
         module follower(inp, out);\n\
         \x20 inout inp, out;\n\
         \x20 electrical inp, out;\n\
         \x20 (* units=\"V\", desc=\"Input voltage.\" *) real vin;\n\
         \x20 analog begin\n\
         \x20   vin = V(inp);\n\
         \x20   I(out) <+ (V(out) - 2.0 * vin) / 1000.0;\n\
         \x20 end\n\
         endmodule\n",
    )
    .expect("write the model");
    let card = format!(
        ".va \"{}\" follower\n",
        model.display().to_string().replace('\\', "/")
    );
    (directory, card)
}

/// A DC sweep keeps a module's variable by the name a deck reads it by,
/// `X1:vin`, beside the nodes when the deck keeps everything, and a device's
/// value the deck saves, `@m1[gm]`, at every point of every member; an output
/// of the variable reads it in every member.
#[test]
fn a_dc_sweep_keeps_module_variables_and_saved_device_values() {
    let (directory, card) = follower_model("dc_device_values");
    let deck = format!(
        "DC device values\nV1 in 0 DC 0\nVD d 0 DC 2\nX1 in out follower\nR1 out 0 1k\n\
         M1 d in 0 0 nm\n.model nm nmos level=1 vto=0.5 kp=1e-4\n{card}.save all @m1[gm]\n.end\n"
    );
    let sweep = |nested: bool| AnalysisSpec::DcSweep {
        source_name: "V1".to_owned(),
        start: 0.0,
        stop: 1.5,
        step: 0.5,
        outer: nested
            .then(|| rspice_simulation_contract::config::DcOuterSweep {
                source: "VD".to_owned(),
                start: 1.5,
                stop: 2.0,
                step: 0.5,
                mode: Default::default(),
            })
            .into_iter()
            .collect(),
        hysteresis: false,
        modes: Default::default(),
    };
    let asked = [output("Input", "X1:vin"), output("Node", "V(in)")];
    let runs = [false, true].map(|nested| {
        (
            run(&deck, sweep(nested), &[], OutputSelectionMode::SaveAll),
            run(
                &deck,
                sweep(nested),
                &asked,
                OutputSelectionMode::ExplicitOnly,
            ),
            if nested { 2 } else { 1 },
        )
    });
    let _ = std::fs::remove_dir_all(&directory);

    for (everything, asked, members) in &runs {
        let analysis = &everything.analyses[0];
        assert!(analysis.success, "{:?}", analysis.error_message);
        let names = analysis
            .waveforms
            .iter()
            .map(|wave| wave.name.as_str())
            .collect::<Vec<_>>();
        let wave = |name: &str| {
            analysis
                .waveforms
                .iter()
                .find(|wave| wave.name.eq_ignore_ascii_case(name))
                .unwrap_or_else(|| panic!("{name} in {names:?}"))
        };
        let nodes = names
            .iter()
            .filter_map(|name| {
                name.strip_prefix("V(IN)")
                    .or_else(|| name.strip_prefix("V(in)"))
            })
            .collect::<Vec<_>>();
        assert_eq!(nodes.len(), *members, "{names:?}");
        for member in nodes {
            let input = wave(&format!("V(in){member}")).y.read_whole().unwrap();
            let variable = wave(&format!("X1:vin{member}"));
            assert_eq!(variable.unit.as_deref(), Some("V"), "{member}");
            let variable = variable.y.read_whole().unwrap();
            assert_eq!(variable.len(), input.len());
            for (variable, input) in variable.iter().zip(input.iter()) {
                assert_close(*variable, *input);
            }
            let gm = wave(&format!("@m1[gm]{member}"));
            let x = gm.x.read_whole().unwrap();
            for (x, gm) in x.iter().zip(gm.y.read_whole().unwrap().iter()) {
                let expected = 1e-4 * (x - 0.5).max(0.0);
                assert!(
                    (gm - expected).abs() < 1e-9,
                    "{member} at {x}: {gm} against {expected}"
                );
            }
        }
        let read = |name: &str| {
            materialized(asked, name, *members)
                .iter()
                .map(|wave| wave.y.read_whole().unwrap().to_vec())
                .collect::<Vec<_>>()
        };
        assert_eq!(read("Input"), read("Node"));
    }
}

/// A module may declare `gm` and `GM`: a DC sweep keeps both, and keeps once a
/// variable the deck spells in another case. A variable in amperes is an
/// output of a nested sweep as one in volts is.
#[test]
fn a_dc_sweep_keeps_apart_module_variables_that_differ_in_case() {
    let directory =
        std::env::temp_dir().join(format!("rspice_app_runs_dc_case_{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("create the model directory");
    let model = directory.join("twins.va");
    std::fs::write(
        &model,
        "`include \"disciplines.vams\"\n\
         module twins(inp);\n\
         \x20 inout inp;\n\
         \x20 electrical inp;\n\
         \x20 (* units=\"V\", desc=\"Input voltage.\" *) real vin;\n\
         \x20 (* units=\"A\", desc=\"Input current.\" *) real iin;\n\
         \x20 (* units=\"S\", desc=\"Conductance.\" *) real gm;\n\
         \x20 (* units=\"S\", desc=\"Doubled conductance.\" *) real GM;\n\
         \x20 analog begin\n\
         \x20   vin = V(inp);\n\
         \x20   gm = 1.0e-3;\n\
         \x20   GM = 2.0e-3;\n\
         \x20   iin = gm * vin;\n\
         \x20   I(inp) <+ iin;\n\
         \x20 end\n\
         endmodule\n",
    )
    .expect("write the model");
    let deck = format!(
        "DC case\nV1 pos 0 DC 0\nV2 neg 0 DC 0\nR1 pos neg 1k\nX1 pos twins\n\
         .va \"{}\" twins\n.save all @X1[VIN]\n.end\n",
        model.display().to_string().replace('\\', "/")
    );
    let current = [output("Current", "X1:iin")];
    let runs = [false, true].map(|nested| {
        (
            run(&deck, dc(nested, false), &[], OutputSelectionMode::SaveAll),
            run(
                &deck,
                dc(nested, false),
                &current,
                OutputSelectionMode::ExplicitOnly,
            ),
            if nested { 2 } else { 1 },
        )
    });
    let _ = std::fs::remove_dir_all(&directory);
    for (everything, asked, members) in &runs {
        let kept = |variable: &str| {
            everything.analyses[0]
                .waveforms
                .iter()
                .filter(|wave| wave.name.split(" [").next() == Some(variable))
                .collect::<Vec<_>>()
        };
        for (variable, value) in [("X1:gm", 1e-3), ("X1:GM", 2e-3)] {
            let waves = kept(variable);
            assert_eq!(waves.len(), *members, "{variable}");
            for wave in waves {
                for sample in wave.y.read_whole().unwrap().iter() {
                    assert_close(*sample, value);
                }
            }
        }
        assert_eq!(kept("X1:vin").len(), *members);
        assert!(kept("X1:VIN").is_empty(), "one variable, kept once");
        for wave in materialized(asked, "Current", *members) {
            let x = wave.x.read_whole().unwrap();
            for (x, current) in x.iter().zip(wave.y.read_whole().unwrap().iter()) {
                assert_close(*current, x * 1e-3);
            }
        }
    }
}

/// An output reads the variable it spells, of two its module tells apart by
/// case alone, as a probe, as a bare name and within an expression.
#[test]
fn outputs_of_variables_alike_but_for_case_read_each_its_own() {
    let directory =
        std::env::temp_dir().join(format!("rspice_app_runs_two_cases_{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("create the model directory");
    let model = directory.join("twins.va");
    std::fs::write(
        &model,
        "`include \"disciplines.vams\"\n\
         module twins(inp);\n\
         \x20 inout inp;\n\
         \x20 electrical inp;\n\
         \x20 (* desc=\"Rises.\" *) real gm;\n\
         \x20 (* desc=\"Falls.\" *) real GM;\n\
         \x20 real hid;\n\
         \x20 real HID;\n\
         \x20 analog begin\n\
         \x20   gm = 1.0e-3 * V(inp);\n\
         \x20   GM = 5.0e-3 - 2.0e-3 * V(inp);\n\
         \x20   hid = 2.0 * gm;\n\
         \x20   HID = 2.0 * GM;\n\
         \x20   I(inp) <+ gm;\n\
         \x20 end\n\
         endmodule\n",
    )
    .expect("write the model");
    let deck = format!(
        "Two cases\nV1 pos 0 DC 0.5 SIN(0.5 0.25 100meg)\nV2 neg 0 DC 0\nR1 pos neg 1k\n\
         X1 pos twins\n.va \"{}\" twins\n.save all @X1[hid] @X1[HID]\n.end\n",
        model.display().to_string().replace('\\', "/")
    );
    let transient = AnalysisSpec::Transient {
        stop_time: 1e-8,
        step_time: 1e-10,
        start_time: 0.0,
        max_timestep: Some(1e-10),
        uic: false,
    };
    // An operating point reports the described variables.
    let unlisted = [
        output("Rising unlisted", "@X1[hid]"),
        output("Falling unlisted", "@X1[HID]"),
    ];
    let asked = [
        output("Input", "V(pos)"),
        output("Rising probe", "@X1[gm]"),
        output("Falling probe", "@x1[GM]"),
        output("Rising name", "X1:gm"),
        output("Falling name", "X1:GM"),
        output("Sum", "X1:gm + X1:GM"),
    ];
    let every = asked.iter().chain(&unlisted).cloned().collect::<Vec<_>>();
    let runs = [
        ("transient", transient, &every[..]),
        ("sweep", dc(false, false), &every),
        ("operating point", AnalysisSpec::dc_op(), &asked),
    ]
    .map(|(kind, spec, outputs)| {
        let run = run(&deck, spec, outputs, OutputSelectionMode::ExplicitOnly);
        (kind, run, outputs)
    });
    let _ = std::fs::remove_dir_all(&directory);
    for (kind, run, outputs) in &runs {
        let samples = |name: &str| {
            materialized(run, name, 1)[0]
                .y
                .read_whole()
                .unwrap()
                .to_vec()
        };
        let input = samples("Input");
        let rising = |volts: f64| 1e-3 * volts;
        let falling = |volts: f64| 5e-3 - 2e-3 * volts;
        let expected: [(&str, &dyn Fn(f64) -> f64); 7] = [
            ("Rising probe", &rising),
            ("Falling probe", &falling),
            ("Rising name", &rising),
            ("Falling name", &falling),
            ("Rising unlisted", &|volts| 2.0 * rising(volts)),
            ("Falling unlisted", &|volts| 2.0 * falling(volts)),
            ("Sum", &|volts| rising(volts) + falling(volts)),
        ];
        for (name, value) in expected {
            if !outputs.iter().any(|output| output.name == name) {
                continue;
            }
            let read = samples(name);
            assert_eq!(read.len(), input.len(), "{kind} {name}");
            for (read, volts) in read.iter().zip(&input) {
                assert_close(*read, value(*volts));
            }
        }
    }
}

/// `X1:vin` names the module's variable and `X2:vin` the subcircuit's own
/// node of the same name: the instance's module decides, not the spelling.
/// Save all names the node as a voltage and leaves the variable as it is.
#[test]
fn a_subcircuit_node_named_like_a_module_variable_stays_a_node() {
    let (directory, card) = follower_model("subcircuit_node");
    let deck = format!(
        "Variable and node\nV1 in 0 DC 0.5 SIN(0.5 0.25 100meg)\nX1 in out follower\n\
         R1 out 0 1k\n.subckt halver a\nRA a vin 1k\nRB vin 0 1k\n.ends\n\
         X2 in halver\n{card}.end\n"
    );
    let transient = AnalysisSpec::Transient {
        stop_time: 1e-8,
        step_time: 1e-10,
        start_time: 0.0,
        max_timestep: Some(1e-10),
        uic: false,
    };
    let asked = [
        output("Variable", "X1:vin"),
        output("Node", "X2:vin"),
        output("Input", "V(in)"),
    ];
    let everything = run(&deck, transient.clone(), &[], OutputSelectionMode::SaveAll);
    let runs = [
        run(&deck, transient, &asked, OutputSelectionMode::ExplicitOnly),
        run(
            &deck,
            AnalysisSpec::dc_op(),
            &asked,
            OutputSelectionMode::ExplicitOnly,
        ),
    ];
    let _ = std::fs::remove_dir_all(&directory);

    let kept = everything.analyses[0]
        .waveforms
        .iter()
        .map(|wave| wave.name.to_ascii_lowercase())
        .collect::<Vec<_>>();
    assert!(kept.contains(&"x1:vin".to_owned()), "{kept:?}");
    assert!(kept.contains(&"v(x2.vin)".to_owned()), "{kept:?}");
    assert!(
        !kept.iter().any(|name| name.starts_with("v(x1:")),
        "{kept:?}"
    );
    for run in &runs {
        let samples = |name: &str| {
            materialized(run, name, 1)[0]
                .y
                .read_whole()
                .unwrap()
                .to_vec()
        };
        let (input, variable, node) = (samples("Input"), samples("Variable"), samples("Node"));
        assert_eq!(input.len(), node.len());
        for ((input, variable), node) in input.iter().zip(&variable).zip(&node) {
            assert_close(*variable, *input);
            assert_close(*node, input / 2.0);
        }
    }
}

/// An operating point answers a module pin's current typed as a deck types
/// it, `I(X1:out)`, as it answers the probe's `@x1[iout]`: the same value.
#[test]
fn an_operating_point_answers_a_module_pin_current_as_typed() {
    let (directory, card) = follower_model("pin_current");
    let deck =
        format!("Pin current\nV1 in 0 DC 0.5\nX1 in out follower\nR1 out 0 1k\n{card}.end\n");
    let point = run(
        &deck,
        AnalysisSpec::dc_op(),
        &[output("Typed", "I(X1:out)"), output("Meter", "@x1[iout]")],
        OutputSelectionMode::ExplicitOnly,
    );
    let _ = std::fs::remove_dir_all(&directory);
    let value = |name: &str| materialized(&point, name, 1)[0].y.read_whole().unwrap()[0];
    let typed = value("Typed");
    assert!(typed.abs() > 1e-6, "the pin conducts: {typed}");
    assert_close(typed, value("Meter"));
}

/// A periodic steady state keeps a described module variable at every point
/// of its period beside the nodes, in the units the module states, when the
/// deck keeps everything.
#[test]
fn a_periodic_steady_state_keeps_a_module_variable_over_the_period() {
    let (directory, card) = follower_model("pss_variable");
    let kept = crate::simulation::controller::test_execution::run_manual_batch(&format!(
        "Periodic variable\nV1 in 0 SIN(0.5 0.25 1meg)\nX1 in out follower\nR1 out 0 1k\n\
         C1 out 0 1p\n{card}.pss fund=1meg\n.save all\n.end\n"
    ));
    let _ = std::fs::remove_dir_all(&directory);
    let analysis = kept
        .analyses
        .iter()
        .find(|analysis| analysis.analysis_type == rspice_results::analysis_type::AnalysisType::Pss)
        .expect("the run holds the periodic steady state");
    assert!(analysis.success, "{:?}", analysis.error_message);
    let wave = |name: &str| {
        analysis
            .waveforms
            .iter()
            .find(|wave| wave.name.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| {
                let names = analysis.waveforms.iter().map(|wave| &wave.name);
                panic!("{name} in {:?}", names.collect::<Vec<_>>())
            })
    };
    assert_eq!(wave("X1:vin").unit.as_deref(), Some("V"));
    let samples = |name: &str| wave(name).y.read_whole().unwrap().to_vec();
    let (variable, node) = (samples("X1:vin"), samples("V(in)"));
    assert!(variable.len() > 10);
    for (variable, node) in variable.iter().zip(&node) {
        assert_close(*variable, *node);
    }
}

/// The engine folds a net's case and an output keeps the schematic's, so a
/// run could keep one net under both. No two signals of one analysis differ
/// only in case: the engine's curve takes the output's spelling, every member
/// of a sweep's family included, and it is the curve the output draws. An
/// output that waits to be asked for lends its spelling too.
#[test]
fn no_two_signals_of_one_analysis_differ_only_in_case() {
    let transient = AnalysisSpec::Transient {
        stop_time: 1e-5,
        step_time: 1e-6,
        start_time: 0.0,
        max_timestep: Some(1e-6),
        uic: false,
    };
    let analyses = [
        ("a sweep", dc(false, false), 1),
        ("a nested sweep", dc(true, false), 2),
        ("a retraced sweep", dc(false, true), 2),
        ("a transient", transient, 1),
        ("an AC analysis", ac(), 1),
    ];
    let probes = ["V(pos)", "v(neg)", "i(v1)"];
    for (analysis_name, spec, members) in analyses {
        let selected = execute(spec.clone(), &probes.map(|probe| output(probe, probe)));
        for save in [true, false] {
            let outputs = probes.map(|probe| output(probe, probe).with_save(save));
            for selection in [
                OutputSelectionMode::SaveAll,
                OutputSelectionMode::ExplicitOnly,
            ] {
                let context = format!("{analysis_name}, {selection:?}, save {save}");
                let kept = run(DECK, spec.clone(), &outputs, selection);
                let analysis = &kept.analyses[0];
                let names = analysis.waveforms.iter().map(|wave| &wave.name);
                let names = names.collect::<Vec<_>>();
                let folded = names
                    .iter()
                    .map(|name| name.to_ascii_lowercase())
                    .collect::<std::collections::HashSet<_>>();
                assert_eq!(folded.len(), names.len(), "{context}: {names:?}");
                if !save {
                    continue;
                }
                for probe in probes {
                    let samples = |run| {
                        materialized(run, probe, members)
                            .iter()
                            .map(|wave| {
                                assert!(wave.name.starts_with(probe), "{context}: {}", wave.name);
                                assert!(wave.visible, "{context}: {}", wave.name);
                                wave.y.read_whole().unwrap().to_vec()
                            })
                            .collect::<Vec<_>>()
                    };
                    assert_eq!(samples(&kept), samples(&selected), "{context}: {probe}");
                }
                let Some(crate::state::AnalysisResultPayload::DcSweep { evidence }) =
                    &analysis.result_payload
                else {
                    continue;
                };
                let kept_quantities = match selection {
                    OutputSelectionMode::SaveAll => evidence.quantities.len(),
                    OutputSelectionMode::ExplicitOnly => probes.len(),
                };
                assert_eq!(
                    evidence.curve_indices().count(),
                    kept_quantities * members,
                    "{context}: the sweep's own curves are the ones kept: {names:?}"
                );
            }
        }
    }
}

/// Save all keeps the transient's own waveforms, whose engine names a node's
/// voltage by the node alone. It names each `V(<node>)` as the engine spells
/// the node, an instance's `V(X1.N1)` too, as the plan's outputs and every
/// reader of a run do; a branch current keeps its `I(...)`. A probe of a node
/// named as its voltage keeps its own spelling and takes the engine's
/// waveform: one trace for the node, not two differing only in case.
#[test]
fn save_all_names_each_transient_node_voltage_by_its_voltage() {
    let deck = "Save all names\nV1 in 0 PULSE(0 1 0 1u 1u 4u 10u)\nX1 in out half\n\
                .subckt half a b\nR1 a n1 1k\nR2 n1 b 1k\n.ends\nR3 out 0 2k\n.end\n";
    let transient = AnalysisSpec::Transient {
        stop_time: 1e-5,
        step_time: 1e-6,
        start_time: 0.0,
        max_timestep: Some(1e-6),
        uic: false,
    };
    let names = |run: &SimulationRun| {
        run.analyses[0]
            .waveforms
            .iter()
            .map(|wave| (wave.name.clone(), wave.visible))
            .collect::<Vec<_>>()
    };

    let everything = run(deck, transient.clone(), &[], OutputSelectionMode::SaveAll);
    let kept = names(&everything);
    for voltage in ["V(IN)", "V(OUT)", "V(X1.N1)"] {
        assert!(
            kept.iter().any(|(name, _)| name == voltage),
            "Save all keeps {voltage}: {kept:?}"
        );
    }
    for current in ["I(V1)", "I(R3)", "I(X1.R1)"] {
        assert!(
            kept.iter().any(|(name, _)| name == current),
            "Save all keeps {current}: {kept:?}"
        );
    }
    assert!(
        kept.iter().all(|(name, _)| name.ends_with(')')),
        "no node voltage keeps the engine's bare name: {kept:?}"
    );

    let probe = output("V(out)", "V(out)");
    let probed = run(
        deck,
        transient.clone(),
        std::slice::from_ref(&probe),
        OutputSelectionMode::SaveAll,
    );
    let kept = names(&probed);
    let out = kept
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("V(out)"))
        .collect::<Vec<_>>();
    assert_eq!(
        out,
        [&("V(out)".to_owned(), true)],
        "the probe takes the engine's waveform under its own spelling: {kept:?}"
    );
    let selected = run(
        deck,
        transient,
        std::slice::from_ref(&probe),
        OutputSelectionMode::ExplicitOnly,
    );
    let wave = |run: &SimulationRun| {
        run.analyses[0]
            .waveforms
            .iter()
            .find(|wave| wave.name == "V(out)")
            .map(|wave| {
                (
                    wave.x.read_whole().unwrap().to_vec(),
                    wave.y.read_whole().unwrap().to_vec(),
                )
            })
            .expect("the probe")
    };
    assert_eq!(wave(&probed), wave(&selected), "the same samples both ways");
}
