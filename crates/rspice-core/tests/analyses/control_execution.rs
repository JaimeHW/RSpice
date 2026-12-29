//! Electrical execution of the original control scripts. Presentation requests
//! are retained for a frontend; these tests do not claim plot rendering.

use rspice_core::engine::{
    ControlAnalysisResult, ControlCircuit, ControlCommandEffect, ControlPresentation,
    ControlPresentationKind,
};
use rspice_core::execution::SignalUnit;
use rspice_core::execution::control::{ControlCommand, ControlLimits, ControlProgram};
use rspice_core::{
    ComplexValue, ConvergenceConfig, Engine, Netlist, NoAbort, SimulationConfig, SpiceDialect,
};

fn drive(
    source: &str,
    engine: &Engine,
    configure: impl FnOnce(&mut Netlist),
) -> (ControlCircuit, Vec<ControlPresentation>) {
    let program =
        ControlProgram::parse_deck_with_abort(source, ControlLimits::default(), &NoAbort).unwrap();
    let mut netlist = Netlist::parse(program.declarative_source()).unwrap();
    configure(&mut netlist);
    let mut session = program.start(netlist.params.clone());
    let mut circuit = ControlCircuit::new(netlist).unwrap();
    let mut presentation = Vec::new();
    while let Some(command) = session
        .next_command(&mut circuit.evaluator(engine), &NoAbort)
        .unwrap()
    {
        if let ControlCommandEffect::Presentation(request) = circuit
            .execute(engine, &command, session.variables(), &NoAbort)
            .unwrap()
        {
            presentation.push(request);
        }
    }
    (circuit, presentation)
}

#[test]
fn original_foreach_bjt_script_runs_six_biases_against_independent_complex_currents() {
    let source = include_str!("../../../../tests/paranoia/control_structs/foreach_bjt_ft.sp");
    let engine = Engine::new(SimulationConfig {
        convergence_config: ConvergenceConfig::robust(),
        ..SimulationConfig::default()
    });
    let (circuit, presentation) = drive(source, &engine, |netlist| {
        // Same numerical qualification settings as bjt_excess_phase.rs; the
        // authored script, bias loop, PTF and model remain unchanged.
        netlist.options.reltol = Some(1e-10);
        netlist.options.abstol = Some(1e-18);
        netlist.options.vntol = Some(1e-12);
        netlist.options.gmin = Some(0.0);
    });
    let reference = include_str!("../testdata/gp_bfs17_ptf_ngspice46.tsv");
    assert_eq!(circuit.datasets().len(), 6);
    for (index, (dataset, bias)) in circuit
        .datasets()
        .iter()
        .zip(["0.5e-3", "1e-3", "5e-3", "10e-3", "50e-3", "100e-3"])
        .enumerate()
    {
        assert_eq!(dataset.name, format!("ac{}", index + 1));
        let ControlAnalysisResult::Ac(actual) = &dataset.result else {
            panic!("expected AC data");
        };
        let rows = reference
            .lines()
            .filter(|line| !line.starts_with('#'))
            .map(|line| line.split_whitespace().collect::<Vec<_>>())
            .filter(|row| row[0] == bias && row[1] == "21")
            .collect::<Vec<_>>();
        assert_eq!(actual.len(), 57);
        assert_eq!(actual.len(), rows.len());
        for (point, row) in actual.iter().zip(rows) {
            let frequency: f64 = row[2].parse().unwrap();
            assert!((point.frequency / frequency - 1.0).abs() < 1e-12);
            let expected =
                num_complex::Complex64::new(row[3].parse().unwrap(), row[4].parse().unwrap());
            let branch = point
                .branch_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("vgain"))
                .unwrap();
            let error = (point.currents[branch] - expected).norm();
            assert!(
                error <= 2e-6 * expected.norm() + 1e-12,
                "bias {bias}, frequency {frequency}: {error}"
            );
        }
    }
    assert_eq!(presentation.len(), 1);
    let ControlPresentationKind::Plot { traces, options } = &presentation[0].kind else {
        panic!("expected resolved plot");
    };
    assert_eq!(traces.len(), 6);
    assert!(options.x_logarithmic && options.y_logarithmic);
    assert_eq!(options.y_limits, Some([0.1, 100.0]));
    for (trace, dataset) in traces.iter().zip(circuit.datasets()) {
        assert_eq!(trace.y.dataset, dataset.name);
        assert_eq!(trace.y.unit, SignalUnit::Ampere);
        assert_eq!(trace.x.unit, SignalUnit::Hertz);
        let ControlAnalysisResult::Ac(points) = &dataset.result else {
            unreachable!()
        };
        for ((x, y), point) in trace.x.samples.iter().zip(&trace.y.samples).zip(points) {
            let branch = point
                .branch_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("vgain"))
                .unwrap();
            assert_eq!(x.re, point.frequency);
            assert_eq!(x.im, 0.0);
            assert_eq!(*y, point.currents[branch].norm().into());
        }
    }
}

#[test]
fn original_memristor_script_changes_frequency_and_restarts_each_uic_analysis() {
    let source = include_str!("../../../../tests/paranoia/memristor/memristor.sp");
    let engine = Engine::new(SimulationConfig {
        convergence_config: ConvergenceConfig::robust(),
        ..SimulationConfig::default()
    });
    let (circuit, presentation) = drive(source, &engine, |_| {});
    assert_eq!(circuit.datasets().len(), 3);
    // Each stop time is stime/1.1 or stime/1.4 as `$&` gives it, to the six
    // digits of ngspice's `%G`.
    for (index, (dataset, (frequency, stop))) in circuit
        .datasets()
        .iter()
        .zip([(1e8, 1e-8), (1.1e8, 9.09091e-9), (1.4e8, 7.14286e-9)])
        .enumerate()
    {
        assert_eq!(dataset.name, format!("tran{}", index + 1));
        let ControlAnalysisResult::Transient(result) = &dataset.result else {
            panic!("expected transient data");
        };
        assert!(result.time.len() > 50);
        let source_node = result
            .node_names
            .iter()
            .position(|name| name == "1")
            .unwrap();
        let state_node = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("xmem.x1"))
            .unwrap();
        assert!(
            (result.voltages[state_node][0] - 7000.0).abs() < 1e-8,
            "each UIC run must start from its authored Rinit"
        );
        assert!((result.time.last().unwrap() / stop - 1.0).abs() < 1e-12);
        for (&time, &voltage) in result.time.iter().zip(&result.voltages[source_node]) {
            let expected = -3.0 * (std::f64::consts::TAU * frequency * time).sin();
            assert!(
                (voltage - expected).abs() < 1e-9,
                "tran{} t={time}: {voltage} != {expected}",
                index + 1
            );
        }
        let movement = result.voltages[state_node]
            .iter()
            .map(|value| (value - 7000.0).abs())
            .fold(0.0_f64, f64::max);
        assert!(movement > 100.0, "the memristor state must actually evolve");
    }
    assert_eq!(
        presentation
            .iter()
            .filter(|request| request.command.name == "plot")
            .count(),
        4
    );
    assert_eq!(
        presentation
            .iter()
            .filter(|request| request.command.name == "settype")
            .count(),
        1
    );
    let ControlPresentationKind::Plot {
        traces: programming,
        options,
    } = &presentation[0].kind
    else {
        panic!("expected current groups");
    };
    assert_eq!(
        options.title.as_deref(),
        Some("Memristor with threshold: Internal Programming currents")
    );
    assert_eq!(
        programming.len(),
        circuit
            .datasets()
            .iter()
            .map(|dataset| {
                let ControlAnalysisResult::Transient(result) = &dataset.result else {
                    unreachable!()
                };
                result.branch_names.len()
            })
            .sum::<usize>()
    );
    for trace in programming {
        assert_eq!(trace.y.unit, SignalUnit::Ampere);
        assert_eq!(trace.y.current_sources.len(), 1);
        assert_eq!(trace.y.current_sources[0].dataset, trace.y.dataset);
    }
    for (request, voltage_axis, current) in [
        (&presentation[2], false, false),
        (&presentation[3], true, false),
        (&presentation[4], true, true),
    ] {
        let ControlPresentationKind::Plot { traces, .. } = &request.kind else {
            unreachable!()
        };
        assert_eq!(traces.len(), 3);
        for (trace, expected_name) in traces.iter().zip(["tran3", "tran1", "tran2"]) {
            assert_eq!(trace.y.dataset, expected_name);
            assert_eq!(trace.x.dataset, expected_name);
            assert_eq!(
                trace.y.unit,
                if current {
                    SignalUnit::Ampere
                } else {
                    SignalUnit::Ohm
                }
            );
            let dataset = circuit
                .datasets()
                .iter()
                .find(|dataset| dataset.name == expected_name)
                .unwrap();
            let ControlAnalysisResult::Transient(result) = &dataset.result else {
                unreachable!()
            };
            let expected_x = if voltage_axis {
                let index = result
                    .node_names
                    .iter()
                    .position(|name| name == "1")
                    .unwrap();
                &result.voltages[index]
            } else {
                &result.time
            };
            let expected_y = if current {
                let index = result
                    .branch_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("v1"))
                    .unwrap();
                &result.branch_currents[index]
            } else {
                let index = result
                    .node_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("xmem.x1"))
                    .unwrap();
                &result.voltages[index]
            };
            assert_eq!(trace.y.samples.len(), expected_y.len());
            assert_eq!(trace.x.samples.len(), expected_x.len());
            for (actual, expected) in trace.y.samples.iter().zip(expected_y) {
                assert_eq!(*actual, (*expected).into());
            }
            for (actual, expected) in trace.x.samples.iter().zip(expected_x) {
                assert_eq!(*actual, (*expected).into());
            }
        }
    }
}

#[test]
fn failed_control_alteration_and_run_limit_preserve_the_circuit_and_completed_dataset() {
    let netlist =
        Netlist::parse("atomic control\nV1 in 0 dc 2 sin(0 1 1k)\nR1 in 0 1k\n.end\n").unwrap();
    let variables = netlist.params.clone();
    let mut circuit = ControlCircuit::new(netlist).unwrap();
    let mut config = SimulationConfig::default();
    config.resource_limits.max_batch_runs = 1;
    let engine = Engine::new(config);
    let op = ControlCommand {
        line: 10,
        name: "op".into(),
        arguments: String::new(),
    };
    circuit.execute(&engine, &op, &variables, &NoAbort).unwrap();
    let before = format!("{:?}", circuit.netlist().elements);
    let bad = ControlCommand {
        line: 11,
        name: "alter".into(),
        arguments: "@V1[sin] [ 9 8 7 6 5 1e999 ]".into(),
    };
    assert!(
        circuit
            .execute(&engine, &bad, &variables, &NoAbort)
            .is_err()
    );
    assert_eq!(format!("{:?}", circuit.netlist().elements), before);
    assert!(circuit.execute(&engine, &op, &variables, &NoAbort).is_err());
    assert_eq!(circuit.datasets().len(), 1);
    assert_eq!(circuit.datasets()[0].name, "op1");
    let ControlAnalysisResult::OperatingPoint(result) = &circuit.datasets()[0].result else {
        panic!("expected OP data");
    };
    assert_eq!(result.voltage(1), 2.0);
}

#[test]
fn control_options_drive_the_integrator_and_survive_source_replay_atomically() {
    let source = "ordered solver options\n.param rval=1k\nV1 in 0 1\nR1 in out {rval}\nC1 out 0 1u ic=0\n.options reltol=1e-3\n.step param rval list 1k 2k\n.end\n";
    let netlist = Netlist::parse(source).unwrap();
    let variables = netlist.params.clone();
    let engine = Engine::new(SimulationConfig::default());
    let mut circuit = ControlCircuit::new(netlist).unwrap();
    let command = |name: &str, arguments: &str| ControlCommand {
        line: 9,
        name: name.into(),
        arguments: arguments.into(),
    };
    circuit
        .execute(
            &engine,
            &command("option", "method=trap xmu=0 trtol=2"),
            &variables,
            &NoAbort,
        )
        .unwrap();
    circuit
        .execute(
            &engine,
            &command("set", "num_threads = 1"),
            &variables,
            &NoAbort,
        )
        .unwrap();
    circuit
        .execute(&engine, &command("set", "noinit"), &variables, &NoAbort)
        .unwrap();
    assert!(circuit.settings().suppress_initial_listing);
    assert_eq!(circuit.settings().maximum_parallel_workers, Some(1));
    circuit
        .execute(
            &engine,
            &command("tran", ".1m 2m uic"),
            &variables,
            &NoAbort,
        )
        .unwrap();
    let ControlAnalysisResult::Transient(result) = &circuit.datasets()[0].result else {
        panic!("transient");
    };
    let column = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .unwrap();
    let voltage = &result.voltages[column];
    // XMU=0 is backward Euler even when METHOD=TRAP was selected. Check
    // every accepted interval against the independent RC recurrence.
    for index in 1..result.time.len() {
        let ratio = (result.time[index] - result.time[index - 1]) / 1e-3;
        let expected = (voltage[index - 1] + ratio) / (1.0 + ratio);
        assert!((voltage[index] - expected).abs() < 1e-9, "row {index}");
    }
    let completed = voltage.clone();
    circuit
        .execute(
            &engine,
            &command("options", "xmu=.49 reltol=1e-4"),
            &variables,
            &NoAbort,
        )
        .unwrap();
    for arguments in [
        "xmu=.1 reltol=-1",
        "xmu=.1 misspelled=4",
        "xmu=.1 restart file=data",
    ] {
        assert!(
            circuit
                .execute(&engine, &command("option", arguments), &variables, &NoAbort)
                .is_err()
        );
        assert_eq!(circuit.netlist().options.xmu, Some(0.49));
        assert_eq!(circuit.netlist().options.reltol, Some(1e-4));
    }
    assert!(
        circuit
            .execute(
                &engine,
                &command("set", "num_threads=0"),
                &variables,
                &NoAbort
            )
            .is_err()
    );
    assert_eq!(circuit.settings().maximum_parallel_workers, Some(1));
    let steps = circuit
        .netlist()
        .analyses
        .iter()
        .filter_map(|analysis| match analysis {
            rspice_core::netlist::AnalysisCommand::Step(step) => Some(step.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    let plan = engine
        .plan_step_commands_with_abort(
            circuit.netlist(),
            &steps,
            rspice_core::engine::StepPlanLimits::from_resource_limits(
                engine.config().resource_limits,
            ),
            &NoAbort,
        )
        .unwrap();
    let replayed = engine
        .materialize_step_run_with_abort(&plan, 1, &NoAbort)
        .unwrap();
    assert_eq!(replayed.netlist().options.xmu, Some(0.49));
    assert_eq!(replayed.netlist().options.reltol, Some(1e-4));
    assert_eq!(replayed.netlist().options.trtol, Some(2.0));
    let ControlAnalysisResult::Transient(result) = &circuit.datasets()[0].result else {
        panic!("retained transient");
    };
    assert_eq!(result.voltages[column], completed);
}

#[test]
fn control_vectors_preserve_probe_spelling_and_refuse_misaligned_or_unavailable_data() {
    let source =
        "control vectors\nV1 001 0 dc 0 ac 2 30\nV2 1 0 dc 0 ac 5\nR1 001 0 1k\nR2 1 0 1k\n.end\n";
    let netlist = Netlist::parse(source).unwrap();
    let variables = netlist.params.clone();
    let mut circuit = ControlCircuit::new(netlist).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let command = |name: &str, arguments: &str| ControlCommand {
        line: 7,
        name: name.into(),
        arguments: arguments.into(),
    };
    for arguments in ["lin 2 1k 2k", "lin 2 2k 3k"] {
        circuit
            .execute(&engine, &command("ac", arguments), &variables, &NoAbort)
            .unwrap();
    }
    let read = |circuit: &mut ControlCircuit, text: &str| {
        let ControlCommandEffect::Presentation(request) = circuit
            .execute(&engine, &command("print", text), &variables, &NoAbort)
            .unwrap()
        else {
            unreachable!()
        };
        let ControlPresentationKind::Print(traces) = request.kind else {
            unreachable!()
        };
        traces
    };
    let traces = read(&mut circuit, "ac1.v(001,1) abs(ac1.v(001)) ac2.v(001)");
    let expected = num_complex::Complex64::from_polar(2.0, 30f64.to_radians());
    assert!((traces[0].y.samples[0] - (expected - 5.0)).norm() < 1e-12);
    assert!((traces[1].y.samples[0].re - 2.0).abs() < 1e-12);
    assert!((traces[2].y.samples[0] - expected).norm() < 1e-12);
    assert_eq!(traces[0].x.samples[0].re, 1000.0);
    assert_eq!(traces[2].x.samples[0].re, 2000.0);
    // Even equal-length vectors cannot be combined by row across different grids.
    for text in [
        "ac1.v(001) + ac2.v(001)",
        "ac1.v(001) vs ac2.v(1)",
        "ac9.v(001)",
        "v(missing)",
    ] {
        assert!(
            circuit
                .execute(&engine, &command("print", text), &variables, &NoAbort)
                .is_err(),
            "{text}"
        );
        // ngspice -b never draws, so a plot of such data is not drawn and the
        // script continues; it is never drawn on a wrong grid either.
        assert!(
            matches!(
                circuit
                    .execute(&engine, &command("plot", text), &variables, &NoAbort)
                    .unwrap(),
                ControlCommandEffect::Presentation(ControlPresentation {
                    kind: ControlPresentationKind::Ignored(_),
                    ..
                })
            ),
            "{text}"
        );
    }
    assert!(
        circuit
            .execute(
                &engine,
                &command("settype", "impedance ac1.v(001) missing"),
                &variables,
                &NoAbort
            )
            .is_err()
    );
    assert_eq!(read(&mut circuit, "ac1.v(001)")[0].y.unit, SignalUnit::Volt);
    circuit
        .execute(
            &engine,
            &command("settype", "impedance ac1.v(001)"),
            &variables,
            &NoAbort,
        )
        .unwrap();
    let typed = read(&mut circuit, "ac1.v(001) ac2.v(001)");
    assert_eq!(typed[0].y.unit, SignalUnit::Ohm);
    assert_eq!(typed[1].y.unit, SignalUnit::Volt);
    assert_eq!(typed[0].y.samples, traces[2].y.samples);

    let mut config = SimulationConfig::default();
    config.resource_limits.max_result_values = 1;
    let bounded = Engine::new(config);
    assert!(
        circuit
            .execute(
                &bounded,
                &command("plot", "ac1.v(001)"),
                &variables,
                &NoAbort
            )
            .is_err()
    );
    assert_eq!(circuit.datasets().len(), 2);
}

#[test]
fn sealed_source_control_retention_preserves_commands_and_author_locations() {
    use rspice_core::netlist::{NetlistParseOptions, SealedSourceBundle, SealedSourceEdge};
    let root = std::path::PathBuf::from("C:/sealed-control/root.sp");
    let child = std::path::PathBuf::from("C:/sealed-control/commands.inc");
    let source = "sealed control\nV1 out 0 0\nR1 out 0 1k\n.include commands.inc\n.end\n";
    let commands =
        ".control\nforeach bias 1 2\nalter v1 $bias\nop\nend\nprint op1.v(out) op2.v(out)\n.endc\n";
    let bundle = SealedSourceBundle::try_new_with_edges(
        [
            (root.clone(), source.into()),
            (child.clone(), commands.into()),
        ],
        [SealedSourceEdge {
            owner: root.clone(),
            requested_path: "commands.inc".into(),
            target: child.clone(),
        }],
    )
    .unwrap();
    let netlist = Netlist::parse_with_path_and_sealed_sources_and_options_and_abort(
        source,
        &root,
        bundle,
        NetlistParseOptions {
            retain_control_script: true,
            ..NetlistParseOptions::default()
        },
        &NoAbort,
    )
    .unwrap();
    assert!(netlist.analyses.is_empty());
    assert!(netlist.control_dispositions.is_empty());
    let script = netlist.control_script.clone().unwrap();
    let program =
        ControlProgram::parse_deck_with_abort(script.text(), ControlLimits::default(), &NoAbort)
            .unwrap();
    let mut session = program.start(netlist.params.clone());
    let mut circuit = ControlCircuit::new(netlist).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    while let Some(command) = session
        .next_command(&mut circuit.evaluator(&engine), &NoAbort)
        .unwrap()
    {
        let origin = script.origin(command.line).unwrap();
        assert_eq!(origin.path.as_ref(), Some(&child));
        if command.name == "op" {
            assert_eq!(origin.line, 4);
        }
        circuit
            .execute(&engine, &command, session.variables(), &NoAbort)
            .unwrap();
    }
    assert_eq!(circuit.datasets().len(), 2);
    assert_eq!(circuit.datasets()[1].analysis_id.tag(), "op-002");
}

#[test]
fn a_transient_host_gets_runtime_identity_bound_postprocesses_and_resolved_options() {
    use rspice_core::engine::ControlExecutionError;
    use rspice_core::netlist::AnalysisCommand;
    let deck = Netlist::parse("hosted transients\nV1 out 0 SIN(0 1 1k)\nR1 out 0 1k\n.tran 10u 2m\n.four 1k V(out)\n.tran 10u 3m\n.four 2k V(out)\n.fft V(out) np=16\n.end\n").unwrap();
    let vars = deck.params.clone();
    let mut circuit = ControlCircuit::new(deck).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let command = |name: &str, arguments: &str| ControlCommand {
        line: 7,
        name: name.into(),
        arguments: arguments.into(),
    };
    circuit
        .execute(&engine, &command("option", "temp=50"), &vars, &NoAbort)
        .unwrap();
    let mut observed = Vec::new();
    circuit
        .execute_with_transient_runner(
            &engine,
            &command("run", ""),
            &vars,
            &NoAbort,
            &mut |engine, deck, command, id, abort| -> Result<_, ControlExecutionError> {
                assert_eq!(engine.config().temperature, 323.15);
                let four = deck
                    .analyses
                    .iter()
                    .filter(|card| matches!(card, AnalysisCommand::Four { .. }))
                    .count();
                observed.push((
                    id.tag(),
                    four,
                    deck.fft_analyses.len(),
                    engine.config().resource_limits.max_result_values,
                ));
                let AnalysisCommand::Tran { step, stop, .. } = command else {
                    panic!("transient callback only")
                };
                engine
                    .run_tran_with_abort(deck, *stop, *step, abort)
                    .map_err(|source| ControlExecutionError::Simulation { line: 7, source })
            },
        )
        .unwrap();
    assert_eq!(
        (&observed[0].0, observed[0].1, observed[0].2),
        (&"tran-001".into(), 1, 1)
    );
    assert_eq!(
        (&observed[1].0, observed[1].1, observed[1].2),
        (&"tran-002".into(), 1, 0)
    );
    assert!(
        observed[1].3 < observed[0].3,
        "later callbacks receive the remaining result budget"
    );
    assert_eq!(circuit.datasets().len(), 2);
    assert_eq!(circuit.datasets()[1].analysis_id.tag(), "tran-002");
}

#[test]
fn a_transient_host_failure_is_typed_and_does_not_consume_a_dataset_identity() {
    use rspice_core::engine::ControlExecutionError;
    use rspice_core::execution::control::ControlError;
    #[derive(Debug, PartialEq)]
    enum HostError {
        Core,
        Output,
    }
    impl From<ControlExecutionError> for HostError {
        fn from(_: ControlExecutionError) -> Self {
            Self::Core
        }
    }
    impl From<ControlError> for HostError {
        fn from(_: ControlError) -> Self {
            Self::Core
        }
    }
    let deck = Netlist::parse("host failure\nV1 n 0 1\nR1 n 0 1k\n.end\n").unwrap();
    let vars = deck.params.clone();
    let mut circuit = ControlCircuit::new(deck).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let command = ControlCommand {
        line: 4,
        name: "tran".into(),
        arguments: "1u 10u".into(),
    };
    let error = circuit
        .execute_with_transient_runner(&engine, &command, &vars, &NoAbort, &mut |_, _, _, _, _| {
            Err::<rspice_core::engine::TransientResult, _>(HostError::Output)
        })
        .unwrap_err();
    assert_eq!(error, HostError::Output);
    assert!(circuit.datasets().is_empty());
    circuit.execute(&engine, &command, &vars, &NoAbort).unwrap();
    assert_eq!(circuit.datasets()[0].analysis_id.tag(), "tran-001");
}

#[test]
fn control_voltage_expressions_retain_unique_node_and_dataset_provenance() {
    let (_, output) = drive(
        "Voltage provenance\nV1 out 0 1\nV2 ref 0 2\n.control\ntran 1u 10u\nprint v(out,ref)+v(out)\n.endc\n.end\n",
        &Engine::new(SimulationConfig::default()),
        |_| {},
    );
    let ControlPresentationKind::Print(traces) = &output[0].kind else {
        panic!("expected PRINT");
    };
    assert_eq!(traces.len(), 1);
    let vector = &traces[0].y;
    assert!(vector.current_sources.is_empty());
    assert_eq!(vector.voltage_sources.len(), 2);
    let mut names = vector
        .voltage_sources
        .iter()
        .map(|source| {
            assert_eq!(source.dataset, "tran1");
            source.node_name.to_ascii_lowercase()
        })
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(names, ["out", "ref"]);
    assert!(traces[0].x.voltage_sources.is_empty());
    assert!(vector.samples.iter().all(|value| value.norm() < 1e-12));
}

#[test]
fn batch_commands_print_or_continue_as_ngspice_b_runs_them() {
    let netlist =
        Netlist::parse("batch deck\nV1 in 0 dc 2\nR1 in out 1k\nR2 out 0 3k\n.end\n").unwrap();
    let variables = netlist.params.clone();
    let mut circuit = ControlCircuit::new(netlist).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let command = |name: &str, arguments: &str| ControlCommand {
        line: 9,
        name: name.into(),
        arguments: arguments.into(),
    };
    let kind = |circuit: &mut ControlCircuit, name: &str, arguments: &str| match circuit
        .execute(&engine, &command(name, arguments), &variables, &NoAbort)
        .unwrap()
    {
        ControlCommandEffect::Presentation(request) => Some(request.kind),
        _ => None,
    };
    let text = |kind: Option<ControlPresentationKind>| match kind {
        Some(ControlPresentationKind::Text(text)) => text,
        other => panic!("expected batch text, got {other:?}"),
    };
    // Before any analysis the constants plot is current, as ngspice-46
    // lists it (frontend/cpitf.c:40), `yes` its scale.
    assert_eq!(
        text(kind(&mut circuit, "display", "")),
        "Here are the vectors currently active:\n\nTitle: Constant values\n\
         Name: const (constants)\n\n\
         \x20   FALSE               : notype, real, 1 long\n\
         \x20   TRUE                : notype, real, 1 long\n\
         \x20   boltz               : notype, real, 1 long\n\
         \x20   c                   : notype, real, 1 long\n\
         \x20   e                   : notype, real, 1 long\n\
         \x20   echarge             : notype, real, 1 long\n\
         \x20   i                   : notype, complex, 1 long\n\
         \x20   kelvin              : notype, real, 1 long\n\
         \x20   no                  : notype, real, 1 long\n\
         \x20   pi                  : notype, real, 1 long\n\
         \x20   planck              : notype, real, 1 long\n\
         \x20   yes                 : notype, real, 1 long [default scale]\n"
    );
    kind(&mut circuit, "op", "");
    // com_echo.c: words unquoted and joined by one space; -n drops the newline.
    assert_eq!(
        text(kind(&mut circuit, "echo", "hello   \"a  b\" 'c'")),
        "hello a  b c\n"
    );
    assert_eq!(text(kind(&mut circuit, "echo", "-n x")), "x");
    assert_eq!(text(kind(&mut circuit, "echo", "")), "\n");
    // pvec.c: "    %-20s: type, real, N long", sorted by name.
    assert_eq!(
        text(kind(&mut circuit, "display", "")),
        "Here are the vectors currently active:\n\nTitle: batch deck\n\
         Name: op1 (Operating Point)\n\n\
         \x20   in                  : voltage, real, 1 long [default scale]\n\
         \x20   out                 : voltage, real, 1 long\n\
         \x20   v1#branch           : current, real, 1 long\n"
    );
    kind(&mut circuit, "dc", "v1 0 1 0.5");
    assert_eq!(
        text(kind(&mut circuit, "setplot", "")),
        "List of plots available:\n\nCurrent dc1\tbatch deck (DC transfer characteristic)\n\
         \top1\tbatch deck (Operating Point)\n\tconst\tConstant values (constants)\n"
    );
    // setplot selects the plot unqualified names resolve against.
    assert!(kind(&mut circuit, "setplot", "op1").is_none());
    let Some(ControlPresentationKind::Print(traces)) = kind(&mut circuit, "print", "v(out)") else {
        panic!("expected a print")
    };
    assert_eq!(traces[0].y.dataset, "op1");
    assert_eq!(traces[0].y.samples.len(), 1);
    assert!(
        circuit
            .execute(&engine, &command("setplot", "tran9"), &variables, &NoAbort)
            .is_err()
    );
    assert!(matches!(
        kind(&mut circuit, "listing", ""),
        Some(ControlPresentationKind::Listing)
    ));
    assert!(matches!(
        kind(&mut circuit, "rusage", "all"),
        Some(ControlPresentationKind::ResourceUsage)
    ));
    // ngspice -b ignores what has no batch meaning, and so does a plot it
    // cannot resolve, since com_plot.c never evaluates it in batch mode.
    for (name, arguments) in [
        ("gnuplot", "out v(out)"),
        ("hardcopy", "out.ps v(out)"),
        ("shell", "rm -rf out"),
        ("edit", ""),
        ("plot", "v(missing)"),
    ] {
        assert!(
            matches!(
                kind(&mut circuit, name, arguments),
                Some(ControlPresentationKind::Ignored(_))
            ),
            "{name}"
        );
    }
    // Every ngspice plot keyword is accepted, and the plot is still drawn.
    let Some(ControlPresentationKind::Plot { options, traces }) = kind(
        &mut circuit,
        "plot",
        "v(out) ylabel 'Output voltage' xlabel volts xl 0 1 nogrid xdelta 0.1 title out",
    ) else {
        panic!("expected a plot")
    };
    assert_eq!(options.title.as_deref(), Some("out"));
    assert_eq!(options.x_limits, Some([0.0, 1.0]));
    assert_eq!(traces.len(), 1);
    // Analysis commands rspice cannot run still refuse.
    assert!(
        circuit
            .execute(&engine, &command("pss", "1k"), &variables, &NoAbort)
            .is_err()
    );
}

/// Any `set` name is a shell variable (frontend/variable.c:86 cp_vset),
/// except the simulator options ngspice hands the circuit (options.c:454
/// if_option), which apply as `option` applies them; one `option` has no
/// handler for refuses the whole `set`.
#[test]
fn set_accepts_shell_variables_and_applies_assignments_atomically() {
    let netlist = Netlist::parse("set deck\nV1 in 0 1\nR1 in 0 1k\n.end\n").unwrap();
    let variables = netlist.params.clone();
    let mut circuit = ControlCircuit::new(netlist).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let set = |circuit: &mut ControlCircuit, arguments: &str| {
        circuit.execute(
            &engine,
            &ControlCommand {
                line: 3,
                name: "set".into(),
                arguments: arguments.into(),
            },
            &variables,
            &NoAbort,
        )
    };
    let error = set(&mut circuit, "noinit num_threads=2 rshunt=1e9").unwrap_err();
    assert!(error.to_string().contains("'RSHUNT'"), "{error}");
    assert!(!circuit.settings().suppress_initial_listing);
    assert_eq!(circuit.settings().maximum_parallel_workers, None);
    set(
        &mut circuit,
        "noaskquit xbrushwidth=2 color0=white color2=\"#ee82ee\" hcopydevtype = postscript \
         nolegend gnuplot_terminal=png noinit num_threads = 2",
    )
    .unwrap();
    assert!(circuit.settings().suppress_initial_listing);
    assert_eq!(circuit.settings().maximum_parallel_workers, Some(2));
    set(&mut circuit, "colorx=red units=degrees gold = unknown1").unwrap();
    // ngspice's noacct also suppresses the initial transient listing.
    let netlist = Netlist::parse("set deck\nV1 in 0 1\nR1 in 0 1k\n.end\n").unwrap();
    let mut circuit = ControlCircuit::new(netlist).unwrap();
    set(&mut circuit, "noacct").unwrap();
    assert!(circuit.settings().suppress_initial_listing);
}

/// Run a script to its first failure, returning what it presented and that
/// failure's message.
/// An operating point sweeps nothing, so `display` marks its first vector,
/// the circuit's first node, as the plot's scale (frontend/vectors.c
/// vec_new). The listing is ngspice-46's.
#[test]
fn display_marks_an_operating_points_first_node_as_its_scale() {
    let (presented, error) = run_until_error(
        "opscale\nR1 out in 1k\nV1 in 0 dc 2\nR2 out 0 3k\nL1 out mid 1u\nR3 mid 0 1k\n\
         .control\nop\ndisplay\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    assert_eq!(
        texts(&presented),
        ["Here are the vectors currently active:\n\nTitle: opscale\n\
          Name: op1 (Operating Point)\n\n\
          \x20   in                  : voltage, real, 1 long\n\
          \x20   l1#branch           : current, real, 1 long\n\
          \x20   mid                 : voltage, real, 1 long\n\
          \x20   out                 : voltage, real, 1 long [default scale]\n\
          \x20   v1#branch           : current, real, 1 long"]
    );
}

/// `i(source)` reads the vector `source#branch` of the current plot
/// (frontend/vectors.c:522 vec_fromplot), so on the plot linearize made it
/// is that plot's current: ngspice-46 prints 11 rows, -1e-04 A at index 1
/// and -1e-03 A at index 10, for a 0-1 V ramp over 1 ms into 1 kOhm.
#[test]
fn i_of_a_source_reads_the_branch_vector_of_a_linearized_plot() {
    let (presented, error) = run_until_error(
        "i alias\nv1 1 0 pwl(0 0 1m 1)\nr1 1 0 1k\n.control\ntran 0.1m 1m\nlinearize\n\
         print i(v1)\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let prints: Vec<_> = presented
        .iter()
        .filter(|request| matches!(request.kind, ControlPresentationKind::Print(_)))
        .map(printed)
        .collect();
    let [[trace]] = prints.as_slice() else {
        panic!("one trace: {prints:?}");
    };
    assert_eq!(trace.y.samples.len(), 11);
    for (index, current) in [(1, -1e-4), (10, -1e-3)] {
        let value = trace.y.samples[index].re;
        assert!((value - current).abs() < 1e-12, "{index}: {value}");
    }
}

/// `fft` transforms the current transient plot's vectors into a spectrum
/// plot (frontend/com_fft.c:27): hanning-weighted unless `specwindow` says
/// otherwise, padded to a power of two N, N/2 + 1 bins of the transform over
/// N/2 (the first and last over N). For a 0-1-0-1-0 V triangle over 4 ms,
/// linearized to 41 points, ngspice-46 reports a 4.1 ms span and 23 zeros of
/// padding, lists `frequency` and the complex `v(1)` of 33 points in sp2,
/// and prints bins 0, 1 and 4 at 0, 156.25 and 625 Hz as 3.222933e-01,
/// -1.37508e-01 - 4.13049e-01i and -1.10227e-02 + 2.333482e-01i; with
/// `specwindow` none, bins 0, 1 and 2 are 3.125000e-01, -1.22642e-01 -
/// 2.96085e-01i and 1.217008e-01 - 1.21701e-01i.
#[test]
fn fft_makes_a_spectrum_plot_of_the_transient_plot() {
    let (presented, error) = run_until_error(
        "fft of a triangle\nv1 1 0 pwl(0 0 1m 1 2m 0 3m 1 4m 0)\nr1 1 0 1k\n.control\n\
         tran 0.1m 4m\nlinearize\nfft v(1)\ndisplay\nprint frequency v(1)\nsetplot tran2\n\
         set specwindow=none\nfft v(1)\nprint v(1)\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let texts = texts(&presented);
    assert_eq!(
        texts[0],
        "FFT: Time span: 0.0041 s, input length: 41, zero padding: 23\n\
         FFT: Frequency resolution: 243.902 Hz, output length: 33"
    );
    assert!(texts[1].contains("Name: sp2 (Spectrum)"), "{}", texts[1]);
    assert!(
        texts[1].contains(
            "    frequency           : frequency, real, 33 long [default scale]\n\
             \x20   v(1)                : notype, complex, 33 long"
        ),
        "{}",
        texts[1]
    );
    let prints: Vec<_> = presented
        .iter()
        .filter(|request| matches!(request.kind, ControlPresentationKind::Print(_)))
        .map(printed)
        .collect();
    assert_eq!(prints.len(), 2);
    let check = |trace: &rspice_core::engine::ControlTrace, bins: &[(usize, f64, f64)]| {
        assert_eq!(trace.y.samples.len(), 33);
        for &(bin, re, im) in bins {
            let value = trace.y.samples[bin];
            assert!(
                (value.re - re).abs() < 1e-6 && (value.im - im).abs() < 1e-6,
                "bin {bin}: {value:?}"
            );
        }
    };
    let hanning = prints[0].last().expect("v(1) printed");
    assert!((hanning.x.samples[1].re - 156.25).abs() < 1e-9);
    check(
        hanning,
        &[
            (0, 3.222933e-1, 0.0),
            (1, -1.37508e-1, -4.13049e-1),
            (4, -1.10227e-2, 2.333482e-1),
        ],
    );
    check(
        &prints[1][0],
        &[
            (0, 3.125e-1, 0.0),
            (1, -1.22642e-1, -2.96085e-1),
            (2, 1.217008e-1, -1.21701e-1),
        ],
    );
}

/// `meas sp` measures the spectrum plot fft made, on its frequency scale
/// (com_measure2.c:1655 measures any tran, ac, dc or sp plot that is
/// current). For the hanning spectrum of the 0-1-0-1-0 V triangle, ngspice-46
/// prints `mx = 4.35337e-01 at= 1.56250e+02` between 100 Hz and 1 kHz and
/// `mn = 3.14264e-02 at= 3.12500e+02` between 200 and 600 Hz, and fails
/// `meas tran` there.
#[test]
fn meas_measures_the_spectrum_plot_fft_made() {
    let (presented, error) = run_until_error(
        "meas sp\nv1 1 0 pwl(0 0 1m 1 2m 0 3m 1 4m 0)\nr1 1 0 1k\n.control\n\
         tran 0.1m 4m\nlinearize\nfft v(1)\nlet m = mag(v(1))\n\
         meas sp mx max m from=100 to=1k\nmeas sp mn min m from=200 to=600\n\
         meas tran tx max v(1)\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let texts = texts(&presented);
    assert!(
        texts.contains(&"mx                  =  4.35337e-01 at=  1.56250e+02".to_owned()),
        "{texts:?}"
    );
    assert!(
        texts.contains(&"mn                  =  3.14264e-02 at=  3.12500e+02".to_owned()),
        "{texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|text| text.contains("meas tran tx max v(1) failed!")),
        "{texts:?}"
    );
}

/// `setscale vector` makes a vector of the constants plot, or of a plot
/// `setplot new` made, the scale its other vectors run against, and a bare
/// `setscale` prints its display line (frontend/com_setscale.c:34);
/// ngspice-46 prints `invec : notype, real, 4 long [default scale]` and
/// `Error: no such vector as nosuch.`
#[test]
fn setscale_names_the_scale_of_the_current_plot() {
    let (presented, error) = run_until_error(
        "setscale\nr1 1 0 1k\n.control\nlet invec = vector(4)\nlet outvec = invec*2\n\
         setscale invec\nsetscale\nprint outvec\nsetscale nosuch\nsetplot new\n\
         let a = vector(3)\nlet b = a + 10\nlet c = a * 3\nsetscale b\nprint c\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let texts = texts(&presented);
    assert_eq!(
        texts[..2],
        [
            "    invec               : notype, real, 4 long [default scale]",
            "Error: no such vector as nosuch.",
        ]
    );
    let prints: Vec<_> = presented
        .iter()
        .filter(|request| matches!(request.kind, ControlPresentationKind::Print(_)))
        .map(printed)
        .collect();
    let scales: Vec<(&str, Vec<f64>)> = prints
        .iter()
        .map(|traces| {
            let x = &traces[0].x;
            (
                x.expression.as_str(),
                x.samples.iter().map(|sample| sample.re).collect(),
            )
        })
        .collect();
    assert_eq!(
        scales,
        [
            ("invec", vec![0.0, 1.0, 2.0, 3.0]),
            ("b", vec![10.0, 11.0, 12.0])
        ]
    );
}

/// `remzerovec` drops only the current plot's vectors of no elements
/// (frontend/postcoms.c:78), so a transient plot keeps every vector.
#[test]
fn remzerovec_keeps_the_vectors_that_have_elements() {
    let (presented, error) = run_until_error(
        "remzerovec\nv1 1 0 pwl(0 0 1m 1)\nr1 1 0 1k\n.control\ntran 0.1m 1m\n\
         display\nremzerovec\ndisplay\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let texts = texts(&presented);
    assert_eq!(texts.len(), 2);
    assert_eq!(texts[0], texts[1]);
    assert!(texts[0].contains("v1#branch"), "{}", texts[0]);
}

/// `integ` integrates a vector by the trapezoidal rule over its plot's scale
/// (maths/cmaths/cmath4.c:439 cx_integ), here the 0.1 ms grid linearize made
/// from a 0-1-0 V triangle over 2 ms. ngspice-46 prints, for `integ(v(1))`
/// and `integ(v1#branch)`, 5e-06 and -5e-09 at index 1, 5e-04 and -5e-07 at
/// index 10, and 1e-03 and -1e-06 at index 20.
#[test]
fn integ_integrates_a_vector_over_its_scale() {
    let (presented, error) = run_until_error(
        "integ\nv1 1 0 pwl(0 0 1m 1 2m 0)\nr1 1 0 1k\n.control\ntran 0.1m 2m\nlinearize\n\
         let b = integ(v(1))\nlet c = integ(V1#branch)\nprint b c\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let prints: Vec<_> = presented
        .iter()
        .filter(|request| matches!(request.kind, ControlPresentationKind::Print(_)))
        .map(printed)
        .collect();
    let [traces] = prints.as_slice() else {
        panic!("one print: {prints:?}");
    };
    for (trace, bins) in traces.iter().zip([
        [(1, 5e-6), (10, 5e-4), (20, 1e-3)],
        [(1, -5e-9), (10, -5e-7), (20, -1e-6)],
    ]) {
        assert_eq!(trace.y.samples.len(), 21);
        for (index, expected) in bins {
            let value = trace.y.samples[index].re;
            assert!(
                (value - expected).abs() < 1e-9 * expected.abs(),
                "{} at {index}: {value}",
                trace.y.expression
            );
        }
    }
}

/// `mtimeavg` averages a vector over the `mtimeavgwindow` centred on each
/// time point (maths/cmaths/cmath4.c:1005), ten tran steps when unset, the
/// window cut at the plot's ends. For the 0-1-0 V triangle over 2 ms on a
/// 0.1 ms grid the exact means are 0.25 V at 0 and 0.75 V at 1 ms over 1 ms,
/// and 0.1, 0.5 and 0.9 V at 0, 0.5 and 1 ms over 0.4 ms.
#[test]
fn mtimeavg_averages_a_vector_over_a_time_window() {
    let (presented, error) = run_until_error(
        "mtimeavg\nv1 1 0 pwl(0 0 1m 1 2m 0)\nr1 1 0 1k\n.control\ntran 0.1m 2m\nlinearize\n\
         let m = mtimeavg(v(1))\nset mtimeavgwindow=0.4m\nlet w = mtimeavg(v(1))\nprint m w\n\
         .endc\n.end\n",
    );
    assert_eq!(error, None);
    let prints: Vec<_> = presented
        .iter()
        .filter(|request| matches!(request.kind, ControlPresentationKind::Print(_)))
        .map(printed)
        .collect();
    let [traces] = prints.as_slice() else {
        panic!("one print: {prints:?}");
    };
    let expected: [&[(usize, f64)]; 2] =
        [&[(0, 0.25), (10, 0.75)], &[(0, 0.1), (5, 0.5), (10, 0.9)]];
    for (trace, points) in traces.iter().zip(expected) {
        for &(index, mean) in points {
            let value = trace.y.samples[index].re;
            assert!(
                (value - mean).abs() < 1e-9,
                "{} at {index}: {value}",
                trace.y.expression
            );
        }
    }
}

/// `alter device parameter = value` changes that parameter, as `alter
/// @device[parameter] = value` does (frontend/device.c:1336). ngspice-46
/// prints v(1) = 4 and v(2) = 3 after `alter v1 dc = 4` and `alter r2 r =
/// 3k` on a 1k-1k divider.
#[test]
fn alter_reads_the_parameter_word_before_the_equals_sign() {
    let (presented, error) = run_until_error(
        "alter param\nv1 1 0 dc 1\nr1 1 2 1k\nr2 2 0 1k\n.control\nalter v1 dc = 4\n\
         alter r2 r = 3k\nop\nprint v(1) v(2)\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let prints: Vec<_> = presented
        .iter()
        .filter(|request| matches!(request.kind, ControlPresentationKind::Print(_)))
        .map(printed)
        .collect();
    let values: Vec<Vec<_>> = prints
        .iter()
        .map(|traces| traces.iter().map(|trace| trace.y.samples[0]).collect())
        .collect();
    assert_eq!(values.len(), 1, "{values:?}");
    assert!((values[0][0].re - 4.0).abs() < 1e-9, "{values:?}");
    assert!((values[0][1].re - 3.0).abs() < 1e-9, "{values:?}");
}

/// `alter` sets a source's AC magnitude by `ac` or `acmag` and its phase by
/// `acphase` (spicelib/devices/vsrc/vsrcpar.c:59). ngspice-46 prints v(2) =
/// 0 after `alter v1 ac = 0`, and 0.5 at 90 degrees after `alter
/// @v1[acmag] = 1` and `alter @v1[acphase] = 90`, for a 1k-1k divider.
#[test]
fn alter_sets_the_ac_magnitude_and_phase_of_a_source() {
    let (presented, error) = run_until_error(
        "alter ac\nv1 1 0 dc 1 ac 2\nr1 1 2 1k\nr2 2 0 1k\n.control\nalter v1 ac = 0\n\
         ac lin 1 1k 1k\nprint v(2)\nalter @v1[acmag] = 1\nalter @v1[acphase] = 90\n\
         ac lin 1 1k 1k\nprint v(2)\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let values: Vec<_> = presented
        .iter()
        .filter(|request| matches!(request.kind, ControlPresentationKind::Print(_)))
        .map(|request| printed(request)[0].y.samples[0])
        .collect();
    assert_eq!(values.len(), 2, "{values:?}");
    assert!(values[0].norm() < 1e-12, "{values:?}");
    assert!(
        values[1].re.abs() < 1e-12 && (values[1].im - 0.5).abs() < 1e-12,
        "{values:?}"
    );
}

/// `linearize` interpolates the transient plot onto the analysis's own even
/// grid, or the one `lin-tstart`, `lin-tstop` and `lin-tstep` set, in a new
/// plot (frontend/linear.c:24), and `cutout` copies its rows from the first
/// past `cut-tstart` to the last before the first past `cut-tstop`
/// (linear.c:173). For a 0-1 V ramp over 10 ms into an RC of 1 ms,
/// ngspice-46 prints v(1) = 0, 0.1, ... 1 at 0, 1m, ... 10m; with the
/// bounds 2m, 4m and 0.5m it reports "linearize tstart is set to:
/// 2.000000e-03" and the others, then v(1) = 0.2, 0.25, ... 0.4 and v(2) =
/// 1.135044e-01, 1.581752e-01, 2.049514e-01, 2.529974e-01 and
/// 3.018154e-01. Its cut plot runs from 2.145209e-03 to 3.945209e-03 on its
/// own time points, v(1) a hundred times each.
#[test]
fn linearize_and_cutout_make_transient_plots() {
    let (presented, error) = run_until_error(
        "linearize\nv1 1 0 pwl(0 0 10m 1)\nr1 1 2 1k\nc1 2 0 1u\n.control\ntran 1m 10m\n\
         linearize\nprint v(1)\nsetplot tran1\nlet lin-tstart = 2m\nlet lin-tstop = 4m\n\
         let lin-tstep = 0.5m\nlinearize v(1) 2\nprint v(1) v(2)\nsetplot tran1\n\
         let cut-tstart = 2m\nlet cut-tstop = 4m\ncutout\nprint v(1)\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    assert_eq!(
        texts(&presented),
        ["linearize tstart is set to: 2.000000e-03\n\
          linearize tstop is set to: 4.000000e-03\n\
          linearize tstep is set to: 5.000000e-04"]
    );
    let prints: Vec<_> = presented
        .iter()
        .filter(|request| matches!(request.kind, ControlPresentationKind::Print(_)))
        .map(printed)
        .collect();
    assert_eq!(prints.len(), 3);
    let grid = &prints[0][0];
    assert_eq!(grid.x.samples.len(), 11);
    for (index, (time, voltage)) in grid.x.samples.iter().zip(&grid.y.samples).enumerate() {
        assert!((time.re - index as f64 * 1e-3).abs() < 1e-15, "{time:?}");
        assert!(
            (voltage.re - index as f64 * 0.1).abs() < 1e-9,
            "{voltage:?}"
        );
    }
    let bounded = &prints[1];
    for (trace, expected) in bounded.iter().zip([
        [0.2, 0.25, 0.3, 0.35, 0.4],
        [
            1.135044e-1,
            1.581752e-1,
            2.049514e-1,
            2.529974e-1,
            3.018154e-1,
        ],
    ]) {
        let values: Vec<_> = trace.y.samples.iter().map(|value| value.re).collect();
        assert_eq!(values.len(), 5);
        for (value, expected) in values.iter().zip(expected) {
            assert!((value / expected - 1.0).abs() < 1e-3, "{values:?}");
        }
    }
    let cut = &prints[2][0];
    let times: Vec<_> = cut.x.samples.iter().map(|time| time.re).collect();
    assert!(times[0] > 2e-3 && times[0] < 2.3e-3, "{times:?}");
    assert!(*times.last().unwrap() <= 4e-3 && *times.last().unwrap() > 3.7e-3);
    for (time, voltage) in times.iter().zip(&cut.y.samples) {
        assert!(
            (voltage.re - 100.0 * time).abs() < 1e-9,
            "{time} {voltage:?}"
        );
    }
}

/// A control line that starts with `+` continues the line before it, past
/// the comment lines between them (frontend/inpcom.c:674). ngspice-46 echoes
/// `first second third fourth` and prints v(1) twice for `print v(1)` and
/// `+ v(1)`.
#[test]
fn a_plus_line_continues_the_control_line_before_it() {
    let (presented, error) = run_until_error(
        "cont\nv1 1 0 1\nr1 1 0 1k\n.control\necho first\n+ second\n+third\n* comment\n\
         + fourth\nop\nprint v(1)\n+ v(1)\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    assert_eq!(texts(&presented), ["first second third fourth"]);
    let print = presented
        .iter()
        .find(|request| matches!(request.kind, ControlPresentationKind::Print(_)))
        .expect("print");
    assert_eq!(printed(print).len(), 2);
}

/// `alterparam` changes a `.param` of the deck that `reset` loads, with the
/// parameters that depend on it, and the change stays through later resets.
/// For 1 V into 1k over {pr2} in parallel with {2*pr2}, ngspice-46 prints
/// v(n2) = 4.000000e-01, the same after `alterparam pr2 = 3k` until `reset`,
/// then 6.666667e-01, again after an `alter r1 3k` that the next reset
/// drops, and 4.000000e-01 after `alterparam pr2 = 1k` and `reset`.
#[test]
fn alterparam_changes_the_parameter_reset_loads() {
    let deck = "alterparam\n.param pr2 = 1k\n.param other = {2*pr2}\nv1 n1 0 1\nr1 n1 n2 1k\n\
                r2 n2 0 {pr2}\nr3 n2 0 {other}\n.control\nop\nprint v(n2)\n\
                alterparam pr2 = 3k\nop\nprint v(n2)\nreset\nop\nprint v(n2)\n\
                alter r1 3k\nreset\nop\nprint v(n2)\nalterparam pr2 = 1k\nreset\nop\n\
                print v(n2)\n.endc\n.end\n";
    let (presented, error) = run_until_error(deck);
    assert_eq!(error, None);
    let voltages: Vec<_> = presented
        .iter()
        .filter(|request| matches!(request.kind, ControlPresentationKind::Print(_)))
        .map(|request| printed(request)[0].y.samples[0].re)
        .collect();
    assert_eq!(voltages.len(), 5);
    for (voltage, expected) in voltages.iter().zip([0.4, 0.4, 2.0 / 3.0, 2.0 / 3.0, 0.4]) {
        assert!((voltage / expected - 1.0).abs() < 1e-9, "{voltages:?}");
    }
    let (_, error) =
        run_until_error(&deck.replace("alterparam pr2 = 3k", "alterparam nothere = 3k"));
    assert!(error.unwrap().contains("parameter 'nothere' not found"));
}

/// A `pre_` command runs without its prefix before the rest of the script
/// (frontend/inp.c:786), so a later `set` overrides a `pre_set`, and blocks
/// after it still run in order. ngspice-46 echoes `first 1`, `second 1`, `in
/// the loop` twice and `done 1`.
#[test]
fn a_pre_command_runs_before_the_rest_of_the_script() {
    let (presented, error) = run_until_error(
        "preset\nv1 1 0 1\nr1 1 0 1k\n.control\nset myvar = 1\necho first $myvar\n\
         pre_set myvar = 5\necho second $myvar\nrepeat 2\necho in the loop\nend\n\
         if $myvar = 1\necho done $myvar\nelse\necho wrong\nend\n\
         pre_set strict_errorhandling\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    assert_eq!(
        texts(&presented),
        [
            "first 1",
            "second 1",
            "in the loop",
            "in the loop",
            "done 1"
        ]
    );
}

/// `let` takes a vector name with a `-` in it, as ngspice's com_let does
/// (frontend/com_let.c:95), and refuses one that starts with a digit or
/// holds an `@`. ngspice-46 lists `lin-tstart : notype, real, 1 long`.
#[test]
fn let_takes_a_vector_name_with_a_dash() {
    let (presented, error) = run_until_error(
        "dashname\nv1 1 0 1\nr1 1 0 1k\n.control\nop\nlet lin-tstart = 4n\n\
         display lin-tstart\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    assert_eq!(
        texts(&presented),
        ["    lin-tstart          : notype, real, 1 long"]
    );
    for name in ["1x", "a@b", "all"] {
        let error = ControlProgram::parse_deck_with_abort(
            &format!("dashname\nv1 1 0 1\n.control\nlet {name} = 3\n.endc\n.end\n"),
            ControlLimits::default(),
            &NoAbort,
        )
        .err()
        .map(|error| error.to_string());
        assert!(
            error
                .as_deref()
                .is_some_and(|error| error.contains("invalid variable name")),
            "{name}: {error:?}"
        );
    }
}

/// `display` lists the `let` vectors bound in the current plot with its
/// own, and a plot `setplot new` made holds only what was bound in it, the
/// first of them its scale (frontend/vectors.c vec_new). The listings are
/// ngspice-46's for the script.
#[test]
fn display_lists_the_let_vectors_of_the_current_plot() {
    let (presented, error) = run_until_error(
        "listing\nV1 in 0 2\nR1 in out 1k\nR2 out 0 3k\n.control\nop\n\
         let a = v(out)\nlet s = 5\nsetplot new\nlet b = vector(3)\ndisplay\n\
         setplot op1\ndisplay\ndisplay s\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    assert_eq!(
        texts(&presented),
        [
            "Here are the vectors currently active:\n\nTitle: Anonymous\n\
             Name: unknown1 (unknown)\n\n\
             \x20   b                   : notype, real, 3 long [default scale]",
            "Here are the vectors currently active:\n\nTitle: listing\n\
             Name: op1 (Operating Point)\n\n\
             \x20   a                   : voltage, real, 1 long\n\
             \x20   in                  : voltage, real, 1 long [default scale]\n\
             \x20   out                 : voltage, real, 1 long\n\
             \x20   s                   : notype, real, 1 long\n\
             \x20   v1#branch           : current, real, 1 long",
            "    s                   : notype, real, 1 long",
        ]
    );
}

/// `display name` finds the vector as ngspice's vec_get does: without regard
/// to case, `v(node)` as the node and `i(source)` as its branch, and prints
/// its own name (frontend/vectors.c:183, 528). The lines are ngspice-46's.
#[test]
fn display_finds_a_vector_as_vec_get_does() {
    let (presented, error) = run_until_error(
        "lookup\nV1 in 0 dc 2\nR1 in out 1k\nR2 out 0 3k\n.control\nop\n\
         display V(OUT) i(V1) IN v(in)\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    assert_eq!(
        texts(&presented),
        ["    out                 : voltage, real, 1 long\n\
          \x20   v1#branch           : current, real, 1 long\n\
          \x20   in                  : voltage, real, 1 long [default scale]\n\
          \x20   in                  : voltage, real, 1 long [default scale]"]
    );
    let (presented, error) = run_until_error(
        "lookup\nV1 in 0 dc 2 ac 1 portnum 1 z0 50\nR1 in out 1k\nR2 out x 3k\n\
         V2 x 0 dc 0 ac 0 portnum 2 z0 50\n.control\nsp lin 3 1k 3k 0\n\
         display s_1_1 S_2_1 Frequency\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    assert_eq!(
        texts(&presented),
        ["    S_1_1               : s-param, complex, 3 long\n\
          \x20   S_2_1               : s-param, complex, 3 long\n\
          \x20   frequency           : frequency, complex, 3 long [default scale]"]
    );
    let (_, error) = run_until_error(
        "lookup\nV1 in 0 dc 2\nR1 in 0 1k\n.control\nop\ndisplay i(in)\n.endc\n.end\n",
    );
    assert!(error.unwrap().contains("no such vector as i(in)"));
}

/// A decade or octave sweep's scale carries GRID_XLOG, which `display` shows
/// as `, grid = xlog` (spicelib/analysis/acan.c:177, span.c:567,
/// frontend/plotting/pvec.c:36); a linear sweep's does not. The lines are
/// ngspice-46's.
#[test]
fn display_marks_a_log_sweeps_scale_xlog() {
    let (presented, error) = run_until_error(
        "grids\nV1 in 0 dc 0 ac 1 portnum 1 z0 50\nR1 in out 1k\nR2 out x 3k\n\
         V2 x 0 dc 0 ac 0 portnum 2 z0 50\n.control\nsp dec 2 1k 10k\ndisplay frequency\n\
         ac oct 1 1k 4k\ndisplay frequency\nac lin 3 1k 3k\ndisplay frequency\n\
         .endc\n.end\n",
    );
    assert_eq!(error, None);
    assert_eq!(
        texts(&presented),
        [
            "    frequency           : frequency, complex, 3 long, grid = xlog [default scale]",
            "    frequency           : frequency, complex, 3 long, grid = xlog [default scale]",
            "    frequency           : frequency, complex, 3 long [default scale]",
        ]
    );
}

/// ngspice reads the deck in lower case, its title line too
/// (frontend/inpcom.c:3421 inp_casefix), so `display`, the plot list and
/// wrs2p name the plots by the lower-case title. The lines are ngspice-46's.
#[test]
fn the_plots_carry_the_title_in_lower_case() {
    let (presented, error) = run_until_error(
        "Mixed CASE \"Title\"\nV1 in 0 dc 2\nR1 in 0 1k\n.control\nop\ndisplay\nsetplot\n\
         .endc\n.end\n",
    );
    assert_eq!(error, None);
    assert_eq!(
        texts(&presented),
        [
            "Here are the vectors currently active:\n\nTitle: mixed case \"title\"\n\
             Name: op1 (Operating Point)\n\n\
             \x20   in                  : voltage, real, 1 long [default scale]\n\
             \x20   v1#branch           : current, real, 1 long",
            "List of plots available:\n\nCurrent op1\tmixed case \"title\" (Operating Point)\n\
             \tconst\tConstant values (constants)",
        ]
    );
}

/// An XSPICE event node is no vector of the transient plot: ngspice-46
/// lists `in` and `aout` here, never `dig` or `dout`, which only `eprint`
/// and `edisplay` read.
#[test]
fn display_leaves_event_nodes_out_of_the_transient_plot() {
    let (presented, error) = run_until_error(
        "events\nV1 in 0 pulse(0 1 0 1n 1n 5n 10n)\nR1 in 0 1k\nabridge [in] [dig] adc\n\
         .model adc adc_bridge(in_low=0.3 in_high=0.7)\nainv dig dout inv1\n\
         .model inv1 d_inverter\nadac [dout] [aout] dac1\n.model dac1 dac_bridge\n\
         R2 aout 0 1k\n.control\ntran 1n 20n\ndisplay\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let listed: Vec<String> = texts(&presented)[0]
        .lines()
        .filter_map(|line| line.strip_prefix("    "))
        .map(|line| line.split(':').next().unwrap().trim().to_owned())
        .collect();
    for name in ["aout", "in", "time", "v1#branch"] {
        assert!(
            listed.iter().any(|listed| listed == name),
            "{name}: {listed:?}"
        );
    }
    for name in ["dig", "dout"] {
        assert!(
            !listed.iter().any(|listed| listed == name),
            "{name}: {listed:?}"
        );
    }
}

/// ngspice's `run` executes the deck's own analysis cards
/// (frontend/spiceif.c:347), so after the script's `tran` it finds none and
/// does nothing: ngspice-46 runs this deck's transient once and exits 0.
#[test]
fn run_after_the_scripts_own_analysis_does_nothing() {
    let (presented, error) = run_until_error(
        "run twice\nV1 in 0 pulse(0 1 0 1n 1n 5n 10n)\nR1 in 0 1k\n.control\n\
         tran 1n 10n\nrun\necho $curplot\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    assert!(matches!(
        presented[0].kind,
        ControlPresentationKind::Ignored(_)
    ));
    assert_eq!(texts(&presented), ["tran1"]);
    let (_, error) =
        run_until_error("nothing\nV1 in 0 1\nR1 in 0 1k\n.control\nrun\n.endc\n.end\n");
    assert!(
        error
            .unwrap()
            .contains("run has no declarative analysis to execute")
    );
}

/// `reset` loads the deck again (frontend/runcoms2.c:175): the alteration
/// and the option go, the first plot stays. ngspice-46 prints 1.5 V, the
/// reload line, then 1 V, and names the second plot op2.
#[test]
fn reset_reloads_the_deck_and_keeps_the_plots() {
    let (presented, error) = run_until_error(
        "Reset\nV1 in 0 dc 2\nR1 in out 1k\nR2 out 0 1k\n.control\nalter r2 3k\n\
         option temp=100\nop\nprint v(out)\nreset\nop\nprint v(out)\necho $curplot\n\
         .endc\n.end\n",
    );
    assert_eq!(error, None);
    assert!((printed(&presented[0])[0].y.samples[0].re - 1.5).abs() < 1e-9);
    assert!((printed(&presented[2])[0].y.samples[0].re - 1.0).abs() < 1e-9);
    assert_eq!(texts(&presented), ["Reset re-loads circuit reset", "op2"]);
}

/// The bridges between analog and digital nodes are made when the circuit is
/// loaded, from the shell variables set by then: `pre_set` is in time, and a
/// plain `set` or `unset` waits for `reset`. ngspice-46 prints these voltages
/// for the same scripts.
#[test]
fn the_script_chooses_the_bridges_of_the_circuit_it_loads() {
    let template = |high: &str| {
        format!(
            "auto_bridge_d_out = ( \".model gd dac_bridge(out_low = -1 out_high = {high})\" \
             \"ag%d [ %s ] [ %s ] gd\" 1 )"
        )
    };
    let (two, three) = (template("2"), template("3"));
    for (script, expected) in [
        (format!("pre_set {three}\nop"), 3.0),
        (format!("set {three}\nop"), 5.0),
        (format!("set {three}\nreset\nop"), 3.0),
        (format!("pre_set {three}\nunset auto_bridge_d_out\nop"), 3.0),
        (format!("pre_set {three}\nset {two}\nreset\nop"), 2.0),
        (
            format!("pre_set {three}\nunset auto_bridge_d_out\nreset\nop"),
            5.0,
        ),
        ("pre_set auto_bridge = 1\nop".into(), 5.0),
    ] {
        let (presented, error) = run_until_error(&format!(
            "bridges\n.param vcc=5\nrload mix 0 1k\n.model pull d_pullup\napull mix pull\n\
             .options auto_bridge=0\n.control\npre_set auto_bridge = 1\n{script}\n\
             print v(mix)\n.endc\n.end\n"
        ));
        assert_eq!(error, None, "{script}");
        let mixed = printed(presented.last().unwrap())[0].y.samples[0].re;
        assert!((mixed - expected).abs() < 1e-9, "{script}: {mixed}");
    }
}

/// The gates read `digital_delay_type` when an analysis starts, so the last
/// `set` before a run counts, and `unset` drops the deck's own value too. A
/// 3 ns pulse passes an inverter of 5 ns whose delay is transport, and an
/// inertial delay swallows it: ngspice-46 finds the same output low, 0 V or
/// 5 V, for each script.
#[test]
fn a_run_reads_the_delay_type_the_script_has_set_by_then() {
    const RUN: &str = "tran 0.1n 40n\nmeas tran low MIN v(out)\nprint low\n";
    for (inertial, option, script, expected) in [
        ("", "", "", 0.0),
        ("", "", "set digital_delay_type=1\n", 5.0),
        ("", "", "set digital_delay_type=3\n", 5.0),
        (" inertial_delay=true", "", "", 5.0),
        (
            " inertial_delay=true",
            "",
            "set digital_delay_type=2\n",
            0.0,
        ),
        ("", "", "pre_set digital_delay_type=1\n", 5.0),
        (
            "",
            "",
            "pre_set digital_delay_type=1\nunset digital_delay_type\n",
            0.0,
        ),
        ("", "1", "", 5.0),
        ("", "1", "set digital_delay_type=0\n", 0.0),
        ("", "1", "set digital_delay_type=2\n", 0.0),
        ("", "1", "unset digital_delay_type\n", 0.0),
        ("", "", &*format!("{RUN}set digital_delay_type=1\n"), 5.0),
        ("", "", "set digital_delay_type=1\nreset\n", 5.0),
    ] {
        let option = if option.is_empty() {
            String::new()
        } else {
            format!(".options digital_delay_type={option}\n")
        };
        let (presented, error) = run_until_error(&format!(
            "delay type\nv1 in 0 pulse(0 5 10n 0.1n 0.1n 3n 100n)\nabr [in] [ind] adc\n\
             .model adc adc_bridge(in_low=2 in_high=3)\nainv ind outd inv\n\
             .model inv d_inverter(rise_delay=5n fall_delay=5n{inertial})\n\
             abo [outd] [out] dac\n.model dac dac_bridge(out_low=0 out_high=5)\n\
             rl out 0 1k\n{option}.control\n{script}{RUN}.endc\n.end\n"
        ));
        assert_eq!(error, None, "{script}");
        let low = printed(presented.last().unwrap())[0].y.samples[0].re;
        assert!((low - expected).abs() < 1e-6, "{option}{script}: {low}");
    }
    let (_, error) = run_until_error(
        "delay type\nr1 1 0 1\n.control\nset digital_delay_type=yes\n.endc\n.end\n",
    );
    assert!(error.is_some_and(|error| error.contains("digital_delay_type")));
}

/// `xtrtol` is the TRTOL of an analysis of a circuit that places an `A`
/// device, cut to an integer, where TRTOL is above 1; ngspice-46 reports
/// `Override trtol to` for the same scripts and circuits.
#[test]
fn a_run_reads_the_trtol_the_script_has_set_for_a_devices() {
    let points = |device: &str, script: &str| {
        let (presented, error) = run_until_error(&format!(
            "trtol\nv1 in 0 sin(0 5 100k)\nr1 in out 1k\nc1 out 0 1n\n{device}\
             .control\n{script}tran 1u 40u\nprint length(time)\n.endc\n.end\n"
        ));
        assert_eq!(error, None, "{script}");
        printed(presented.last().unwrap())[0].y.samples[0].re
    };
    let bridge = "abr [out] [d] adc\n.model adc adc_bridge(in_low=2 in_high=3)\n";
    let [tight, loose] = [1, 7].map(|trtol| points(bridge, &format!("option trtol={trtol}\n")));
    let default = points(bridge, "");
    assert!(
        tight > default && default > loose,
        "{tight} {default} {loose}"
    );
    for (device, script, expected) in [
        (bridge, "set xtrtol=1.9\n", tight),
        (bridge, "pre_set xtrtol=1\n", tight),
        (bridge, "pre_set xtrtol=1\nunset xtrtol\n", default),
        (
            bridge,
            "option trtol=7\npre_set xtrtol=1\nunset xtrtol\n",
            loose,
        ),
        (bridge, "option trtol=5\nset xtrtol=1\n", tight),
        (bridge, "option trtol=1\nset xtrtol=7\n", tight),
        ("", "set xtrtol=1\n", points("", "")),
    ] {
        assert_eq!(points(device, script), expected, "{device}{script}");
    }
}

/// A variable another `set` names keeps its words: one that holds a space is
/// still one word, and a list gives its elements. ngspice-46 echoes these
/// counts for the same script.
#[test]
fn a_set_command_keeps_the_words_of_the_variables_it_names() {
    let (presented, error) = run_until_error(
        "words\nv1 1 0 1\nr1 1 0 1k\n.control\nset s = \"a b\"\nset x = $s\necho $x $#x\n\
         set l = ( \"p q\" r 3 )\nset m = ( $l )\necho $m $#m\nset t = \"$s c\"\necho $t $#t\n\
         set e = $l\necho $e $#e $?r\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    assert_eq!(
        texts(&presented),
        ["a b 1", "p q r 3 3", "a b c 1", "p q 1 1"]
    );
}

/// `pre_set` leaves the circuit's own options alone and `pre_option` does
/// nothing, since no circuit is loaded when they run. ngspice-46 prints `no
/// such variable` for `$reltol` here.
#[test]
fn a_pre_command_does_not_reach_the_circuits_options() {
    let (presented, error) = run_until_error(
        "early options\nv1 1 0 1\nr1 1 0 1k\n.control\npre_set reltol = 1e-9 mine = 4\n\
         pre_option reltol=1e-9\npre_op\necho $?reltol $mine\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    assert_eq!(texts(&presented), ["0 4"]);
    assert_eq!(presented.len(), 1);
}

#[test]
fn spot_noise_keeps_the_spectrum_current_and_leaves_the_next_plot_number_free() {
    let (presented, error) = run_until_error(
        "spot noise\nV1 in 0 dc 0 ac 1\nR1 in out 1k\nR2 out 0 1k\n.control\n\
         noise v(out) v1 lin 1 1k 1k\necho $curplot\n\
         noise v(out) v1 dec 2 1k 10k\necho $curplot\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    assert_eq!(texts(&presented), ["noise1", "noise3"]);
}

/// ngspice's noise makes the spectrum plot and the integrated-noise plot
/// (`noise2`), which becomes current (spicelib/analysis/noisean.c:285);
/// each source's density is integrated as a power law between frequencies
/// (ninteg.c:27). The listings and totals are ngspice-46's: a flat divider
/// (2.731159e-07 and 5.462318e-07 V) and an RC low-pass whose spectrum falls.
#[test]
fn noise_leaves_its_integrated_noise_in_a_second_plot() {
    let (presented, error) = run_until_error(
        "noise plots\nV1 in 0 dc 0 ac 1\nR1 in out 1k\nR2 out 0 1k\n.control\n\
         noise v(out) v1 dec 2 1k 10k\nsetplot\ndisplay\nprint onoise_total inoise_total\n\
         setplot noise1\necho $curplot\nnoise v(out) v1 dec 2 1k 10k\nsetplot\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    assert_eq!(
        texts(&presented),
        [
            "List of plots available:\n\nCurrent noise2\tnoise plots (Integrated Noise)\n\
             \tnoise1\tnoise plots (Noise Spectral Density Curves)\n\
             \tconst\tConstant values (constants)",
            "Here are the vectors currently active:\n\nTitle: noise plots\n\
             Name: noise2 (Integrated Noise)\n\n\
             \x20   inoise_total        : voltage, real, 1 long\n\
             \x20   onoise_total        : voltage, real, 1 long [default scale]",
            "noise1",
            "List of plots available:\n\nCurrent noise4\tnoise plots (Integrated Noise)\n\
             \tnoise3\tnoise plots (Noise Spectral Density Curves)\n\
             \tnoise2\tnoise plots (Integrated Noise)\n\
             \tnoise1\tnoise plots (Noise Spectral Density Curves)\n\
             \tconst\tConstant values (constants)",
        ]
    );
    let close = |request: &ControlPresentation, expected: [f64; 2]| {
        for (trace, expected) in printed(request).iter().zip(expected) {
            let actual = trace.y.samples[0].re;
            assert!(
                ((actual - expected) / expected).abs() < 2e-6,
                "{actual} != {expected}"
            );
        }
    };
    close(
        presented
            .iter()
            .find(|request| matches!(request.kind, ControlPresentationKind::Print(_)))
            .unwrap(),
        [2.731159e-07, 5.462318e-07],
    );
    let (presented, error) = run_until_error(
        "rc noise\nV1 in 0 dc 0 ac 1\nR1 in out 1k\nC1 out 0 1u\nR2 out 0 10k\n.control\n\
         noise v(out) v1 dec 5 1 100k\nprint onoise_total inoise_total\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    close(&presented[0], [6.393845e-08, 1.698928e-06]);
}

/// A bare `setplot` lists every plot newest first, the plots `setplot new`
/// made among the analyses' and the constants plot last
/// (frontend/vectors.c:902). These are ngspice-46's listings for the script.
#[test]
fn setplot_lists_every_plot_newest_first_as_ngspice_does() {
    let (presented, error) = run_until_error(
        "plots\nV1 in 0 dc 2\nR1 in out 1k\nR2 out 0 3k\n.control\nsetplot\n\
         dc v1 0 1 0.5\nsetplot new\nop\nsetplot\nsetplot unknown1\nsetplot\n\
         destroy all\nsetplot\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let constants = "\tconst\tConstant values (constants)";
    assert_eq!(
        texts(&presented),
        [
            "List of plots available:\n\nCurrent const\tConstant values (constants)".to_string(),
            format!(
                "List of plots available:\n\nCurrent op1\tplots (Operating Point)\n\
                 \tunknown1\tAnonymous (unknown)\n\
                 \tdc1\tplots (DC transfer characteristic)\n{constants}"
            ),
            format!(
                "List of plots available:\n\n\top1\tplots (Operating Point)\n\
                 Current unknown1\tAnonymous (unknown)\n\
                 \tdc1\tplots (DC transfer characteristic)\n{constants}"
            ),
            "List of plots available:\n\nCurrent const\tConstant values (constants)".to_string(),
        ]
    );
}

fn run_until_error(source: &str) -> (Vec<ControlPresentation>, Option<String>) {
    let engine = Engine::new(SimulationConfig::default());
    let program =
        ControlProgram::parse_deck_with_abort(source, ControlLimits::default(), &NoAbort).unwrap();
    let netlist = Netlist::parse(program.declarative_source()).unwrap();
    let mut session = program.start(netlist.params.clone());
    let mut circuit = ControlCircuit::new(netlist).unwrap();
    let mut presentation = Vec::new();
    loop {
        let command = match session.next_command(&mut circuit.evaluator(&engine), &NoAbort) {
            Ok(Some(command)) => command,
            Ok(None) => return (presentation, None),
            Err(error) => return (presentation, Some(error.to_string())),
        };
        match circuit.execute(&engine, &command, session.variables(), &NoAbort) {
            Ok(ControlCommandEffect::Presentation(request)) => presentation.push(request),
            Ok(_) => {}
            Err(error) => return (presentation, Some(error.to_string())),
        }
    }
}

fn printed(request: &ControlPresentation) -> &[rspice_core::engine::ControlTrace] {
    match &request.kind {
        ControlPresentationKind::Print(traces) => traces,
        other => panic!("expected a print, got {other:?}"),
    }
}

/// `print all`, `allv` and `alli` print the vectors of the current plot that
/// `display` lists (frontend/vectors.c:259 findvec_all), in its order. For 1 V
/// across a 1k-1k divider into an inductor to ground, ngspice-46 prints aa =
/// 0.000000e+00, bb = 5.000000e-01, l1#branch = 5.000000e-04, vz#branch =
/// -5.00000e-04 and zz = 1.000000e+00 after op; allv the three nodes and
/// alli the two branches. After the DC sweep the columns are the same five,
/// the scale shown once, and after noise from 1k to 10k Hz they are
/// inoise_total = 5.462318e-07 and onoise_total = 2.731159e-07.
#[test]
fn print_all_prints_the_vectors_of_the_current_plot() {
    let (presented, error) = run_until_error(
        "printall\nvz zz 0 dc 1 ac 1\nr1 zz bb 1k\nr2 bb aa 1k\nl1 aa 0 1u\n.control\nop\n\
         print all\nprint allv\nprint alli\ndc vz 0 1 0.5\nprint all\n\
         noise v(bb) vz dec 1 1k 10k\nprint all\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let listed = |request: &ControlPresentation| -> Vec<(String, f64)> {
        printed(request)
            .iter()
            .map(|trace| {
                let last = trace.y.samples.last().expect("a printed row");
                (trace.y.expression.clone(), last.re)
            })
            .collect()
    };
    let op = [
        ("aa", 0.0),
        ("bb", 0.5),
        ("l1#branch", 5e-4),
        ("vz#branch", -5e-4),
        ("zz", 1.0),
    ];
    let expected = [
        op.to_vec(),
        vec![op[0], op[1], op[4]],
        vec![op[2], op[3]],
        op.to_vec(),
        vec![("inoise_total", 5.462318e-7), ("onoise_total", 2.731159e-7)],
    ];
    assert_eq!(presented.len(), expected.len());
    for (request, expected) in presented.iter().zip(expected) {
        let listed = listed(request);
        let names: Vec<_> = listed.iter().map(|(name, _)| name.as_str()).collect();
        let expected_names: Vec<_> = expected.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, expected_names);
        for ((_, value), (_, expected)) in listed.iter().zip(&expected) {
            assert!(
                (value - expected).abs() <= 2e-6 * expected.abs().max(1e-6),
                "{listed:?}"
            );
        }
    }
}

/// `settype` takes every vector type ngspice names (frontend/typesdef.c:38);
/// ngspice's sp examples mark their dB and phase vectors `decibel` and
/// `phase`.
#[test]
fn settype_takes_every_ngspice_vector_type() {
    let types = [
        "notype",
        "time",
        "frequency",
        "voltage",
        "current",
        "voltage-density",
        "current-density",
        "voltage^2-density",
        "current^2-density",
        "voltage^2",
        "current^2",
        "pole",
        "zero",
        "s-param",
        "temp-sweep",
        "res-sweep",
        "impedance",
        "admittance",
        "power",
        "phase",
        "decibel",
        "capacitance",
        "charge",
        "temperature",
    ];
    let settypes: String = types
        .iter()
        .map(|name| format!("settype {name} v(in)\n"))
        .collect();
    let (presented, error) = run_until_error(&format!(
        "types\nV1 in 0 dc 0 ac 1\nR1 in 0 1k\n.control\nac lin 3 1k 3k\n{settypes}\
         settype decibel v(in)\nprint v(in)\n.endc\n.end\n"
    ));
    assert_eq!(error, None);
    assert_eq!(printed(presented.last().unwrap())[0].y.unit.symbol(), "dB");
}

/// com_stype sets the type of the vector it names, so a vector bound by
/// `let` carries it too: ngspice's Tschebyschef-LP example marks
/// `let S11db = db(s_1_1)` as decibel and its degree vectors as phase.
#[test]
fn settype_types_a_let_vector_as_ngspice_does() {
    let (presented, error) = run_until_error(
        "types\nV1 in 0 dc 0 ac 1\nR1 in 0 1k\n.control\nac lin 3 1k 3k\n\
         let g = db(v(in))\nlet p = ph(v(in))\nsettype decibel g\nsettype phase P\n\
         print g p\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let traces = printed(presented.last().unwrap());
    assert_eq!(traces[0].y.unit.symbol(), "dB");
    assert_eq!(traces[1].y.unit.symbol(), "rad");
}

/// ngspice com_let.c binds a vector in the current plot (vectors.c vec_get
/// reads the current plot, then the constants plot), with the source's scale;
/// evaluate.c doop pads the shorter operand with its last element.
#[test]
fn let_binds_vectors_per_plot_and_print_reads_them_as_ngspice_does() {
    let source = "let vectors\nV1 in 0 PULSE(2 4 1u 1u 1u 5u 20u)\nR1 in out 1k\n\
        R2 out 0 3k\nC1 out 0 1n\n.control\nlet a = 2*3\necho $a\nop\nlet x = v(out)\n\
        let y = i(v1) * a\nprint x y\nif x > 1.4\necho over\nend\ntran 0.1u 4u\n\
        let z = v(out) * 2 + v(in)\nlet q = op1.x + z\nprint z q v(out) v(in)\n\
        let x = op1.x - 1\nprint x op1.x\nlet a = 1\necho $a\nprint v(x)\n.endc\n.end\n";
    let (presented, error) = run_until_error(source);
    assert_eq!(error, None);
    let text = |index: usize| match &presented[index].kind {
        ControlPresentationKind::Text(text) => text.clone(),
        other => panic!("expected text, got {other:?}"),
    };
    // A `let` that reads no vector stays a session parameter, as before.
    assert_eq!(text(0), format!("{:.17e}\n", 6.0));
    let op = printed(&presented[1]);
    assert_eq!(op[0].y.expression, "x");
    assert_eq!(op[0].y.samples.len(), 1);
    assert!((op[0].y.samples[0].re - 1.5).abs() < 1e-9);
    assert_eq!(op[0].y.unit, SignalUnit::Volt);
    assert!((op[1].y.samples[0].re + 3e-3).abs() < 1e-12);
    assert_eq!(text(2), "over\n");
    let tran = printed(&presented[3]);
    let (z, q, vout, vin) = (&tran[0], &tran[1], &tran[2], &tran[3]);
    assert!(vout.y.samples.len() > 10);
    assert_eq!(z.y.samples.len(), vout.y.samples.len());
    assert_eq!(q.y.samples.len(), vout.y.samples.len());
    assert_eq!(z.x.expression, "time");
    assert_eq!(z.x.samples, vout.x.samples);
    assert_eq!(q.x.samples, vout.x.samples);
    for row in 0..vout.y.samples.len() {
        let expected = vout.y.samples[row] * 2.0 + vin.y.samples[row];
        assert!((z.y.samples[row] - expected).norm() < 1e-12, "z[{row}]");
        let padded = op[0].y.samples[0] + expected;
        assert!((q.y.samples[row] - padded).norm() < 1e-12, "q[{row}]");
    }
    // `x` was bound in op1; the new `x` belongs to tran1.
    let rebound = printed(&presented[4]);
    assert!((rebound[0].y.samples[0].re - 0.5).abs() < 1e-9);
    assert!((rebound[1].y.samples[0].re - 1.5).abs() < 1e-9);
    assert_eq!(text(5), format!("{:.17e}\n", 1.0));
    // ngspice reads v(x) as the vector x.
    assert_eq!(printed(&presented[6])[0].y.samples, rebound[0].y.samples);

    // A vector of another plot is not in scope, and a vector is not a shell
    // variable: `$y` cannot expand it.
    let base = "let scope\nV1 in 0 2\nR1 in 0 1k\n.control\nop\nlet y = v(in)\n";
    let (_, error) = run_until_error(&format!("{base}tran 1u 2u\nprint y\n.endc\n.end\n"));
    assert!(error.unwrap().contains("'Y' is unavailable"));
    let (_, error) = run_until_error(&format!("{base}echo $y\n.endc\n.end\n"));
    assert!(error.unwrap().contains("names a vector"));
    // A scalar `let` of the same name replaces the vector.
    let (presented, error) =
        run_until_error(&format!("{base}let y = 7\necho $y\nprint y\n.endc\n.end\n"));
    assert_eq!(error, None);
    assert!(
        matches!(&presented[0].kind, ControlPresentationKind::Text(text) if text.starts_with("7.0"))
    );
    assert_eq!(printed(&presented[1])[0].y.samples[0].re, 7.0);
    // A condition reads one element; a longer vector is no scalar.
    let (_, error) = run_until_error(
        "let long\nV1 in 0 2\nR1 in 0 1k\n.control\ntran 1u 4u\nlet w = v(in)\nif w > 1\n\
         end\n.endc\n.end\n",
    );
    assert!(error.unwrap().contains("where a scalar is required"));
}

/// ngspice com_define (frontend/define.c:41) binds a user function; a call
/// substitutes the argument trees for its formals (define.c:299 trcopy), and
/// a later definition of the name replaces it.
#[test]
fn define_binds_user_functions_for_scalars_conditions_and_vectors() {
    let source = "define\nV1 in 0 2\nR1 in out 1k\nR2 out 0 3k\n.control\n\
        define mismatch(a,b,err) abs(a-b)>err\ndefine sq(x) x*x\nop\nlet s = sq(3)\necho $s\n\
        let w = sq(v(out))\nprint w sq(v(out)) mismatch(v(out),1,0.1)\n\
        if mismatch(v(out), 1.5, 1e-9)\necho bad\nelse\necho good\nend\n\
        define sq ( x ) x*x*x\nprint sq(v(out))\n.endc\n.end\n";
    let (presented, error) = run_until_error(source);
    assert_eq!(error, None);
    let text = |index: usize| match &presented[index].kind {
        ControlPresentationKind::Text(text) => text.clone(),
        other => panic!("expected text, got {other:?}"),
    };
    // ngspice-46 prints s = 9, w = 2.25, sq(v(out)) = 2.25,
    // mismatch(v(out),1,0.1) = 1, then good, then sq(v(out)) = 3.375.
    // A call that reads no vector stays a session scalar.
    assert_eq!(text(0), format!("{:.17e}\n", 9.0));
    let values: Vec<_> = printed(&presented[1])
        .iter()
        .map(|trace| trace.y.samples[0].re)
        .collect();
    for (value, expected) in values.iter().zip([2.25, 2.25, 1.0]) {
        assert!((value - expected).abs() < 1e-9, "{values:?}");
    }
    assert_eq!(text(2), "good\n");
    assert!((printed(&presented[3])[0].y.samples[0].re - 3.375).abs() < 1e-9);

    for (definition, message) in [
        ("define abs(x) x", "predefined"),
        ("define f(x)", "body"),
        ("define f x", "body"),
        ("define f(1x) x", "invalid"),
    ] {
        let (_, error) = run_until_error(&format!(
            "bad define\nV1 in 0 1\nR1 in 0 1k\n.control\n{definition}\n.endc\n.end\n"
        ));
        let error = error.unwrap();
        assert!(error.contains(message), "{definition}: {error}");
    }
}

/// ngspice's whole-vector functions (maths/cmaths) and its predefined
/// functions and constants (frontend/cpitf.c), against ngspice-46 on this
/// script. ngspice prints seven significant digits, six for a negative
/// value; each value is checked at half a unit of its last printed digit,
/// with a relative 1e-9 for a value that rounds at the half.
#[test]
fn vector_functions_match_ngspice() {
    let source = "vector functions\nV1 in 0 dc 0 ac 1\nR1 in out 1k\nC1 out 0 1u\nR2 out 0 3k\n\
        .control\ndc v1 0 2 0.5\nlet y = v(out)*v(out)*v(out)\n\
        print deriv(y) deriv(v(out)*v(out))\nprint vecmax(y) vecmin(y) mean(y) length(y)\n\
        print vector(4) unitvec(3)\nlet s = sqrt(v(out) - 1)\nprint s\n\
        print floor(y) nint(y) pos(v(out) - 0.7)\nprint max(v(out), 0.6) min(v(out), 0.6)\n\
        print exp(v(out)) log(v(out)+1) log10(v(out)+1)\nac dec 2 10 1k\n\
        print db(v(out)) ph(v(out)) cph(v(out)) mag(v(out))\nprint vdb(out) vp(out) vm(out)\n\
        print j(v(out)) conj(v(out)) sqrt(v(out)) mean(v(out)) vecmax(v(out))\n\
        print log(v(out)) log10(v(out)) exp(v(out))\nprint pi e boltz i*2\n.endc\n.end\n";
    let (presented, error) = run_until_error(source);
    assert_eq!(error, None);
    let samples = |print: usize, trace: usize| printed(&presented[print])[trace].y.samples.clone();
    let close = |actual: f64, printed: &str| {
        let expected: f64 = printed.parse().unwrap();
        let tolerance = match printed.split_once('e') {
            Some((mantissa, exponent)) => {
                let decimals = mantissa.split_once('.').map_or(0, |(_, d)| d.len()) as i32;
                0.5 * 10f64.powi(exponent.parse::<i32>().unwrap() - decimals)
            }
            None => 1e-12,
        };
        (actual - expected).abs() <= tolerance + 1e-9 * expected.abs()
    };
    let check = |print: usize, trace: usize, expected: &[&str]| {
        let actual = samples(print, trace);
        assert_eq!(actual.len(), expected.len(), "print {print} trace {trace}");
        for (value, expected) in actual.iter().zip(expected) {
            let (re, im) = expected.split_once(',').unwrap_or((expected, "0"));
            assert!(
                close(value.re, re) && close(value.im, im),
                "print {print} trace {trace}: {actual:?} against {expected:?}"
            );
        }
    };
    check(
        0,
        0,
        &[
            "-2.10938e-01",
            "4.218750e-01",
            "1.371094e+00",
            "2.953125e+00",
            "4.851562e+00",
        ],
    );
    check(
        0,
        1,
        &[
            "0.000000e+00",
            "5.625000e-01",
            "1.125000e+00",
            "1.687500e+00",
            "2.250000e+00",
        ],
    );
    for (trace, expected) in [
        "3.375000e+00",
        "0.000000e+00",
        "1.054688e+00",
        "5.000000e+00",
    ]
    .into_iter()
    .enumerate()
    {
        check(1, trace, &[expected]);
    }
    check(2, 0, &["0", "1", "2", "3"]);
    check(2, 1, &["1", "1", "1"]);
    check(
        3,
        0,
        &[
            "0,1.000000e+00",
            "0,7.905694e-01",
            "0,5.000000e-01",
            "3.535534e-01,0",
            "7.071068e-01,0",
        ],
    );
    check(4, 0, &["0", "0", "0", "1", "3"]);
    check(4, 1, &["0", "0", "0", "1", "3"]);
    check(4, 2, &["0", "0", "1", "1", "1"]);
    check(
        5,
        0,
        &[
            "6.000000e-01",
            "6.000000e-01",
            "7.500000e-01",
            "1.125000e+00",
            "1.500000e+00",
        ],
    );
    check(
        5,
        1,
        &[
            "0",
            "3.750000e-01",
            "6.000000e-01",
            "6.000000e-01",
            "6.000000e-01",
        ],
    );
    assert!(close(samples(6, 0)[1].re, "1.454991e+00"));
    assert!(close(samples(6, 1)[1].re, "3.184537e-01"));
    assert!(close(samples(6, 2)[1].re, "1.383027e-01"));
    let db = [
        "-2.50841e+00",
        "-2.59416e+00",
        "-3.36972e+00",
        "-7.57822e+00",
        "-1.61549e+01",
    ];
    let ph = [
        "-4.70891e-02",
        "-1.47930e-01",
        "-4.40375e-01",
        "-9.79761e-01",
        "-1.36169e+00",
    ];
    let mag = [
        "7.491686e-01",
        "7.418087e-01",
        "6.784439e-01",
        "4.179158e-01",
        "1.556881e-01",
    ];
    for (print, traces) in [(7, [0, 1, 2, 3]), (8, [0, 1, 1, 2])] {
        check(print, traces[0], &db);
        check(print, traces[1], &ph);
        check(print, traces[2], &ph);
        check(print, traces[3], &mag);
    }
    assert_eq!(printed(&presented[7])[0].x.expression, "frequency");
    let first = |print: usize, trace: usize, expected: &str| {
        check_first(&samples(print, trace), expected, &close)
    };
    first(9, 0, "3.526461e-02,7.483382e-01");
    first(9, 1, "7.483382e-01,3.526461e-02");
    first(9, 2, "-8.65305e-01,2.037697e-02");
    first(9, 3, "4.721899e-01,-1.86625e-01");
    first(9, 4, "7.483382e-01,-3.52646e-02");
    first(10, 0, "-2.88791e-01,-4.70891e-02");
    first(10, 1, "-1.25420e-01,-4.70891e-02");
    first(10, 2, "2.112171e+00,-7.45158e-02");
    first(11, 0, "3.141593e+00,0");
    first(11, 1, "2.718282e+00,0");
    first(11, 2, "1.380649e-23,0");
    first(11, 3, "0,2.000000e+00");
}

fn check_first(
    samples: &[num_complex::Complex64],
    expected: &str,
    close: &dyn Fn(f64, &str) -> bool,
) {
    let (re, im) = expected.split_once(',').unwrap();
    assert!(
        close(samples[0].re, re) && close(samples[0].im, im),
        "{samples:?} against {expected}"
    );
}

/// ngspice com_compose (frontend/com_compose.c) and `setplot new`
/// (frontend/vectors.c:1164): ngspice-46 prints a = 1.5 3 7,
/// b = 1 1.5 2 2.5 3, c = 0 1/3 2/3 1, d = 1 3.162278 10 31.62278 100,
/// e = 1 2 4 8, y = 2 4 6 in plot unknown1, and a again in op1.
#[test]
fn compose_and_setplot_new_build_vectors_as_ngspice_does() {
    let source = "compose\nV1 in 0 2\nR1 in out 1k\nR2 out 0 3k\n.control\nop\n\
        compose a values v(out) 2*v(out) 7\ncompose b start=1 stop=3 step=0.5\n\
        compose c lin=4 start=0 stop=1\ncompose d dec=2 start=1 stop=100\n\
        compose e start=1 stop=8 log=4\nprint a b c d e\nsetplot new\n\
        compose x values 1 2 3\nlet y = x * 2\nprint y\nsetplot op1\nprint a unknown1.y\n\
        setplot unknown1\nprint x\n.endc\n.end\n";
    let (presented, error) = run_until_error(source);
    assert_eq!(error, None);
    let values = |print: usize, trace: usize| -> Vec<f64> {
        printed(&presented[print])[trace]
            .y
            .samples
            .iter()
            .map(|value| value.re)
            .collect()
    };
    let close = |actual: Vec<f64>, expected: &[f64]| {
        assert_eq!(actual.len(), expected.len(), "{actual:?}");
        for (actual, expected) in actual.iter().zip(expected) {
            assert!(
                (actual - expected).abs() <= 1e-9 * expected.abs().max(1.0),
                "{actual}"
            );
        }
    };
    close(values(0, 0), &[1.5, 3.0, 7.0]);
    close(values(0, 1), &[1.0, 1.5, 2.0, 2.5, 3.0]);
    close(values(0, 2), &[0.0, 1.0 / 3.0, 2.0 / 3.0, 1.0]);
    close(
        values(0, 3),
        &[1.0, 10f64.sqrt(), 10.0, 1000f64.sqrt(), 100.0],
    );
    close(values(0, 4), &[1.0, 2.0, 4.0, 8.0]);
    close(values(1, 0), &[2.0, 4.0, 6.0]);
    // The first vector of a new plot is its scale.
    assert_eq!(printed(&presented[1])[0].x.expression, "x");
    close(values(2, 0), &[1.5, 3.0, 7.0]);
    close(values(2, 1), &[2.0, 4.0, 6.0]);
    close(values(3, 0), &[1.0, 2.0, 3.0]);

    for (arguments, message) in [
        ("b start=1 stop=2", "must be given"),
        ("b lin=3 dec=2 start=1 stop=2", "at most one"),
        ("b start=1 stop=2 step=0", "step"),
        ("b dec=2 start=0 stop=2", "positive"),
        ("b values", "requires a value"),
    ] {
        let (_, error) = run_until_error(&format!(
            "bad compose\nV1 in 0 1\nR1 in 0 1k\n.control\nop\ncompose {arguments}\n.endc\n.end\n"
        ));
        let error = error.unwrap();
        assert!(error.contains(message), "{arguments}: {error}");
    }
}

fn texts(presented: &[ControlPresentation]) -> Vec<String> {
    presented
        .iter()
        .filter_map(|request| match &request.kind {
            ControlPresentationKind::Text(text) => Some(text.trim_end().to_owned()),
            _ => None,
        })
        .collect()
}

/// ngspice `$&name` reads a vector (frontend/options.c:132
/// `cp_enqvec_as_var`) and prints each element's real part `%G`, the list
/// as separate words (variable.c:36 `cp_varwl`). ngspice-46 prints these
/// lines for the same script, a scalar `let` among them.
#[test]
fn dollar_ampersand_expands_a_vector_as_ngspice_words() {
    let source = "dollar vectors\nV1 1 0 5\nR1 1 0 1k\n.control\nop\nlet foo = 5\n\
        let w = vector(4) * 0.5\nlet big = 1234567 + vector(2)\n\
        let tiny = vector(2) * 1.2345678e-5\necho \"v(1) = $&v(1)\"\necho $&w\necho $&big\n\
        echo $&tiny\nforeach x $&w\necho x $x\nend\necho $&op1.w\necho $&foo\n.endc\n.end\n";
    let (presented, error) = run_until_error(source);
    assert_eq!(error, None);
    assert_eq!(
        texts(&presented),
        [
            "v(1) = 5",
            "0 0.5 1 1.5",
            "1.23457E+06 1.23457E+06",
            "0 1.23457E-05",
            "x 0",
            "x 0.5",
            "x 1",
            "x 1.5",
            "0 0.5 1 1.5",
            "5",
        ]
    );
    let (_, error) = run_until_error(
        "no vector\nV1 1 0 5\nR1 1 0 1k\n.control\nop\necho $&v(nowhere)\n.endc\n.end\n",
    );
    assert!(error.unwrap().contains("names no vector"));
}

/// A scalar `let` is a one-element vector in ngspice, so `$&` reads it as a
/// real variable (frontend/options.c:153 `cp_enqvec_as_var`): its real
/// part, printed `%G`, or `%.*g` to `csnumprec` digits (variable.c:51
/// `cp_varwl`). ngspice-46 echoes these lines for the same script, which
/// misc/bugs-2.cir and the sensitivity decks print their results with
/// (`0 tests failed`).
#[test]
fn dollar_ampersand_reads_a_scalar_let_as_ngspice_prints_a_real() {
    let source = "dollar scalars\nV1 1 0 1\nR1 1 0 1k\n.control\nlet x = 0\n\
        echo $&x tests failed\nlet y = 1.23456789\necho $&y\nlet big = 1e20\necho $&big\n\
        let t = 1.2345678e-5\necho $&t\nlet n = -3\necho $&n\nlet h = 123456789\necho $&h\n\
        let z = 2 + j(3)\necho $&z\nlet d = 2*$&z\necho $&d\nset csnumprec=10\necho $&y $&t\n\
        unset csnumprec\necho $&y\n.endc\n.end\n";
    let (presented, error) = run_until_error(source);
    assert_eq!(error, None);
    assert_eq!(
        texts(&presented),
        [
            "0 tests failed",
            "1.23457",
            "1E+20",
            "1.23457E-05",
            "-3",
            "1.23457E+08",
            "2",
            "4",
            "1.23456789 1.2345678e-05",
            "1.23457",
        ]
    );
}

/// ngspice `x[i]` and `x[lo,hi]` (frontend/evaluate.c:697 `op_ind`): a bound
/// rounds to the nearest integer and is clamped into the vector, `hi < lo`
/// runs backwards, and indexing a scalar fails. ngspice-46 echoes
/// `4 2 4 6 6 4 2 8 0 4 -16` and `6` for the same script.
#[test]
fn indexing_selects_elements_and_ranges_as_ngspice_does() {
    let source = "index vectors\nV1 in 0 PULSE(0 1 0 1u 1u 1 2)\nR1 in out 1k\nC1 out 0 1n\n\
        .control\nlet w = vector(5) * 2\nlet a = w[2]\nlet b = w[1,3]\nlet c = w[3,1]\n\
        let d = w[7]\nlet e = w[-2]\nlet f = w[1.6]\nlet g = -w[2]^2\n\
        echo $&a $&b $&c $&d $&e $&f $&g\nlet n = 2\nlet h = w[n+1]\necho $&h\n\
        tran 0.1u 1u\nlet t = time[3]\nlet vo = v(out)[2,4]\nprint t vo time v(out)\n\
        .endc\n.end\n";
    let (presented, error) = run_until_error(source);
    assert_eq!(error, None);
    assert_eq!(texts(&presented), ["4 2 4 6 6 4 2 8 0 4 -16", "6"]);
    let traces = printed(presented.last().unwrap());
    let (t, vo, time, vout) = (&traces[0], &traces[1], &traces[2], &traces[3]);
    assert_eq!(t.y.samples, [time.y.samples[3]]);
    assert_eq!(vo.y.samples, vout.y.samples[2..=4]);
    // An indexed vector has no scale: it prints against its element index.
    assert_ne!(vo.x.expression, "time");

    let (_, error) = run_until_error(
        "scalar index\nV1 1 0 5\nR1 1 0 1k\n.control\nlet a = vector(1)\nlet s = a[0]\n\
         .endc\n.end\n",
    );
    assert!(error.unwrap().contains("indexing a scalar"));
    // ngspice's `$&` reads a vector by name only: `$&w[2]` is no vector.
    let (_, error) = run_until_error(
        "no index\nV1 1 0 5\nR1 1 0 1k\n.control\nlet w = vector(3)\necho $&w[2]\n.endc\n.end\n",
    );
    assert!(error.unwrap().contains("names no vector"));
}

/// ngspice ends a control line at a `;`, a `$ ` or a `//` outside quotes
/// (frontend/inpcom.c:3546 `inp_stripcomments_line`); ngspice-46 echoes
/// `x=3`, `a`, `c` and `g` for the same script.
#[test]
fn control_lines_end_at_ngspice_inline_comments() {
    let source = "inline comments\nV1 1 0 5\nR1 1 0 1k\n.control\nset x = 3   $ comment\n\
        echo x=$x\necho a $ b\necho c$ d ; e\necho g // h\n.endc\n.end\n";
    let (presented, error) = run_until_error(source);
    assert_eq!(error, None);
    assert_eq!(texts(&presented), ["x=3", "a", "c", "g"]);
}

/// A `$` that names no variable stays a `$` (frontend/variable.c:993
/// `vareval`); ngspice-46 echoes `e $ f` and `k$` for the same script.
#[test]
fn a_dollar_naming_no_variable_stays_as_ngspice_keeps_it() {
    let source = "dollar\nV1 1 0 5\nR1 1 0 1k\n.control\necho \"e $ f\"\necho k$\n.endc\n.end\n";
    let (presented, error) = run_until_error(source);
    assert_eq!(error, None);
    assert_eq!(texts(&presented), ["e $ f", "k$"]);
}

/// ngspice names a plot by its type and one `plot_num` for every type, which
/// only a live plot of the name advances and `destroy all` resets
/// (frontend/vectors.c:897 `plot_alloc`, postcoms.c:907). ngspice-46 echoes
/// these names for the same script.
#[test]
fn plots_are_named_with_ngspice_plot_numbers() {
    let source = "plot names\nV1 1 0 5\nR1 1 0 1k\n.control\nop\necho $curplot\ndestroy op1\nop\n\
        echo $curplot\nop\necho $curplot\ntran 1n 2n\necho $curplot\nsetplot new\necho $curplot\n\
        destroy all\nop\necho $curplot\nlet a = op1.v(1)\necho $&a\n.endc\n.end\n";
    let (presented, error) = run_until_error(source);
    assert_eq!(error, None);
    assert_eq!(
        texts(&presented),
        ["op1", "op1", "op2", "tran2", "unknown2", "op1", "5"]
    );
}

/// ngspice `set curplot = name` selects a plot as `setplot` does and keeps
/// no variable (frontend/options.c:377 `cp_usrset`); ngspice-46 echoes
/// `unknown1`, `op1` and `unknown1 0 1` for the same script.
#[test]
fn set_curplot_selects_the_plot_as_ngspice_does() {
    let source = "set curplot\nV1 1 0 5\nR1 1 0 1k\n.control\nset curplot = new\n\
        set curplottitle = \"results\"\nset out = $curplot\necho $out\nlet x = vector(2)\nop\n\
        echo $curplot\nset curplot = $out\necho $curplot $&x\n.endc\n.end\n";
    let (presented, error) = run_until_error(source);
    assert_eq!(error, None);
    assert_eq!(texts(&presented), ["unknown1", "op1", "unknown1 0 1"]);
    let (_, error) = run_until_error(
        "no plot\nV1 1 0 5\nR1 1 0 1k\n.control\nset curplot = nowhere\n.endc\n.end\n",
    );
    assert!(error.unwrap().contains("no plot named 'nowhere'"));
}

/// XSPICE `edisplay` and `eprint` (xspice/evt/evtprint.c:399, :101) list the
/// event nodes and print a row at each step where a named node has an
/// event; a source repeating a value records no event. ngspice-46 prints
/// exactly these lines for the same deck and stimulus, up to its
/// statistics, which count its own solver's load calls.
#[test]
fn eprint_and_edisplay_print_event_nodes_as_ngspice_does() {
    let directory = std::env::temp_dir().join(format!("rspice-eprint-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let stimulus = directory.join("stimulus.txt");
    std::fs::write(
        &stimulus,
        "0n 0s 1s\n1n 1s 1s\n2n 1s 0r\n3n Uz 0r\n4n 0s 1s\n",
    )
    .unwrap();
    let deck = |commands: &str| {
        format!(
            "event print\nvdummy dummy 0 DC=0\na_source [a b] src\n\
             .model src d_source(input_file=\"{}\")\na_inv a y inv\n\
             .model inv d_inverter(rise_delay=0.5n fall_delay=0.5n)\n.tran 0.1n 5n\n\
             .control\n{commands}\n.endc\n.end\n",
            stimulus.to_string_lossy().replace('\\', "/")
        )
    };
    let (presented, error) = run_until_error(&deck("run\nedisplay\neprint a b y"));
    let (_, early) = run_until_error(&deck("eprint a"));
    let (_, unknown) = run_until_error(&deck("run\neprint a z"));
    std::fs::remove_dir_all(&directory).ok();
    assert_eq!(error, None);
    assert_eq!(
        texts(&presented),
        [
            "\nList of event nodes in plot tran1\n    \
             node name           : type , number of events\n\n    \
             a                   : d    ,     4\n    \
             b                   : d    ,     3\n    \
             y                   : d    ,     4",
            "\n**** Results Data ****\n\nTime or Step\na\nb\ny\n\n\n\
             0.000000000e+00    0s    1s    1s\n\
             1.000000000e-09    1s    1s    1s\n\
             1.500000000e-09    1s    1s    0s\n\
             2.000000000e-09    1s    0r    0s\n\
             3.000000000e-09    Uz    0r    0s\n\
             3.500000000e-09    Uz    0r    Us\n\
             4.000000000e-09    0s    1s    Us\n\
             4.500000000e-09    0s    1s    1s\n\n\n\n\
             **** Messages ****",
        ]
    );
    assert!(early.unwrap().contains("no simulation has run"));
    assert!(unknown.unwrap().contains("node z is not an event node"));
}

/// XSPICE `eprvcd` (xspice/evt/evtprint.c:578) writes the named event nodes
/// as a VCD document: a `#time` in the timescale one decade finer than the
/// transient's step at each step where a printed value changes, and each
/// node's bit (`get_vcdval`, evtprint.c:461). For this deck and stimulus
/// ngspice-46 writes exactly these lines after its `$date` line, which this
/// host leaves out, with its own name and version.
#[test]
fn eprvcd_writes_event_nodes_as_vcd_as_ngspice_does() {
    let directory = std::env::temp_dir().join(format!("rspice-eprvcd-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let stimulus = directory.join("stimulus.txt");
    std::fs::write(
        &stimulus,
        "0n 0s 1s\n1n 1s 1s\n2n 1s 0r\n3n Uz 0r\n4n 0s 1s\n",
    )
    .unwrap();
    let deck = |commands: &str| {
        format!(
            "event vcd\nvdummy dummy 0 DC=0\na_source [a b] src\n\
             .model src d_source(input_file=\"{}\")\na_inv a y inv\n\
             .model inv d_inverter(rise_delay=0.5n fall_delay=0.5n)\n.tran 0.1n 5n\n\
             .control\n{commands}\n.endc\n.end\n",
            stimulus.to_string_lossy().replace('\\', "/")
        )
    };
    let (presented, error) = run_until_error(&deck("run\neprvcd a b y\neprvcd a b y > out.vcd"));
    let (_, option) = run_until_error(&deck("run\neprvcd -a a"));
    let (_, analog) = run_until_error(&deck("run\neprvcd a dummy"));
    std::fs::remove_dir_all(&directory).ok();
    assert_eq!(error, None);
    let expected = format!(
        "$version rspice {} $end\n$timescale 1 fs $end\n\
         $var wire 1 ! a $end\n$var wire 1 \" b $end\n$var wire 1 # y $end\n\
         $enddefinitions $end\n$dumpvars\n0!\n1\"\n1#\n$end\n\
         #1000000\n1!\n#1500000\n0#\n#2000000\n0\"\n#3000000\nz!\n#3500000\nx#\n\
         #4000000\n0!\n1\"\n#4500000\n1#\n\n\n",
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(texts(&presented), [expected.trim_end()]);
    assert_eq!(files(&presented), [("out.vcd".to_owned(), expected, false)]);
    assert!(
        option
            .unwrap()
            .contains("eprvcd option '-a' is not supported")
    );
    assert!(analog.unwrap().contains("node dummy is not an event node"));
}

/// ngspice `sp` (spicelib/analysis/span.c) leaves `S_i_j` in plot `sp1` over
/// the frequency scale. For a 50 ohm resistor between two 50 ohm ports
/// ngspice-46 prints s_1_1 = 1/3 and s_2_1 = 2/3 at 1k, 2k and 3k, and
/// `mag(s_2_1)` reads the same vector.
#[test]
fn sp_leaves_scattering_parameters_as_ngspice_does() {
    let (presented, error) = run_until_error(
        "sp\nV1 in 0 dc 0 ac 1 portnum 1 z0 50\nR1 in out 50\n\
         V2 out 0 dc 0 ac 0 portnum 2 z0 50\n.control\nsp lin 3 1k 3k 0\n\
         print s_1_1 s_2_1\nlet g = mag(s_2_1)\nprint g\necho $curplot\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let close = |actual: ComplexValue, expected: f64| {
        assert!(
            (actual.re - expected).abs() < 1e-9 && actual.im.abs() < 1e-9,
            "{actual} != {expected}"
        );
    };
    let traces = printed(&presented[0]);
    assert_eq!(traces.len(), 2);
    for (trace, expected) in traces.iter().zip([1.0 / 3.0, 2.0 / 3.0]) {
        let frequencies: Vec<f64> = trace.x.samples.iter().map(|x| x.re).collect();
        assert_eq!(frequencies, [1e3, 2e3, 3e3]);
        assert_eq!(trace.y.samples.len(), 3);
        for &sample in &trace.y.samples {
            close(sample, expected);
        }
    }
    for &sample in &printed(&presented[1])[0].y.samples {
        close(sample, 2.0 / 3.0);
    }
    assert_eq!(texts(&presented), ["sp1"]);
}

/// `meas` (measure.c:37, com_measure2.c:1623) measures the current plot and
/// prints get_measure2's line for it, then binds the result with `let` to
/// seven digits; a measurement that finds nothing prints ` meas ... failed!`
/// and binds nothing. Two vectors cross rising where their difference rises
/// (`texp`, as the triangle falls), and `10m` is a number. The lines are
/// ngspice-46's for a triangle from 0 to 1 V
/// and back over 2 ms, whose linear pieces every measurement reads exactly.
#[test]
fn meas_measures_the_current_plot_as_ngspice_does() {
    let (presented, error) = run_until_error(
        "meas\nV1 in 0 PWL(0 0 1m 1 2m 0)\nR1 in 0 1k\n.tran 10u 2m\n.control\nrun\n\
         meas tran TDelay TRIG v(in) VAL=0.5 RISE=1 TARG v(in) VAL=0.5 FALL=1\n\
         meas tran vmax MAX v(in)\nmeas tran vavg AVG v(in)\n\
         meas tran vint INTEG v(in) from=0 to=2m\nmeas tran vat FIND v(in) AT=0.25m\n\
         meas tran twhen WHEN v(in)=0.75 FALL=1\nlet half = 0.5\n\
         meas tran thalf WHEN v(in)= half RISE=1\nmeas tran bad WHEN v(in)=2 RISE=1\n\
         meas tran texp WHEN v(in)=2*v(in)-0.5 RISE=1\nmeas tran t10m WHEN v(in)=10m\n\
         meas tran vmaxat MAX_AT v(in)\nmeas tran inner max v(in) > inner.txt\n\
         let twice = tdelay*2\nprint twice\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    assert_eq!(
        texts(&presented),
        [
            "tdelay              =  1.00000e-03 targ=  1.50000e-03 trig=  5.00000e-04",
            "vmax                =  1.00000e+00 at=  1.00000e-03",
            "vavg                =  5.00000e-01 from=  0.00000e+00 to=  2.00000e-03",
            "vint                =  1.00000e-03 from=  0.00000e+00 to=  2.00000e-03",
            "vat                 =  2.50000e-01",
            "twhen               =  1.25000e-03",
            "thalf               =  5.00000e-04",
            " meas tran bad when v(in)=2 rise=1 failed!",
            "texp                =  1.50000e-03",
            "t10m                =  1.00000e-05",
            "vmaxat              =  1.00000e-03 with=  1.00000e+00",
        ]
    );
    assert!(presented.iter().any(|request| matches!(
        &request.kind,
        ControlPresentationKind::File { path, text, append: false }
            if path == "inner.txt" && text == "inner               =  1.00000e+00 at=  1.00000e-03\n"
    )));
    let twice = printed(presented.last().unwrap());
    assert_eq!(twice[0].y.samples[0].re, 2e-3);
}

/// A deck's `.meas` and a script's `meas` cross two vectors alike: both count
/// the RISE, FALL and CROSS of `WHEN v(a)=v(b)` by the slope of v(a) - v(b)
/// (com_measure2.c:563). v(a) - v(b) falls through zero at 0.5 s and 2.5 s
/// and rises through it at 1.5 s and 3.5 s, the crossings ngspice-46 prints
/// for this deck.
#[test]
fn a_decks_measures_and_a_scripts_meas_cross_two_vectors_alike() {
    let measures = [
        ("r1", "rise=1", 1.5),
        ("r2", "rise=2", 3.5),
        ("f1", "fall=1", 0.5),
        ("f2", "fall=2", 2.5),
        ("c3", "cross=3", 2.5),
    ];
    let mut deck = String::from(
        "two-signal when\nVa a 0 PWL(0 0 4 4)\nVb b 0 PWL(0 -1 1 2 2 1 3 4 4 3)\n\
         Ra a 0 1k\nRb b 0 1k\n.tran 1m 4 0 1m\n",
    );
    for (name, edge, _) in measures {
        deck += &format!(".meas tran {name} when v(a)=v(b) {edge}\n");
    }
    deck += ".control\nrun\n";
    for (name, edge, _) in measures {
        deck += &format!("meas tran s{name} when v(a)=v(b) {edge}\n");
    }
    deck += ".endc\n.end\n";

    let (presented, error) = run_until_error(&deck);
    assert_eq!(error, None);
    let script = texts(&presented);
    let program =
        ControlProgram::parse_deck_with_abort(&deck, ControlLimits::default(), &NoAbort).unwrap();
    let netlist = Netlist::parse(program.declarative_source()).unwrap();
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 4.0, 1e-3)
        .expect("transient runs");
    let from_deck = rspice_core::analysis::evaluate_tran_measurements(&netlist, &result);
    for (name, _, expected) in measures {
        let deck_value = from_deck
            .iter()
            .find(|measure| measure.name.eq_ignore_ascii_case(name))
            .and_then(|measure| measure.value)
            .unwrap_or_else(|| panic!("no deck {name} in {from_deck:?}"));
        let prefix = format!("s{name} ");
        let line = script
            .iter()
            .find(|line| line.starts_with(&prefix))
            .unwrap_or_else(|| panic!("no script s{name} in {script:?}"));
        let script_value: f64 = line
            .split('=')
            .nth(1)
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or_else(|| panic!("unreadable {line}"));
        assert!(
            (deck_value - expected).abs() <= 1e-9 * expected,
            "deck {name}: {deck_value}, expected {expected}"
        );
        assert!(
            (script_value - expected).abs() <= 1e-5 * expected,
            "script {line}, expected {expected}"
        );
    }
}

/// `wrdata` (com_gnuplot.c:44, gnuplot.c:684) writes each vector after its
/// scale in `% .8e` columns, a complex one as its real and imaginary parts.
/// `wr_vecnames` heads the columns, `wr_singlescale` writes the first scale
/// only, `wr_onespace` and `numdgt` narrow them, `appendwrite` appends, and
/// `vs` scales a vector by another, and a DC sweep's scale is `v-sweep`.
/// The files are ngspice-46's for a 1 kohm
/// divider with 1 uF across its foot.
#[test]
fn wrdata_writes_vectors_in_columns_as_ngspice_does() {
    let (presented, error) = run_until_error(
        "wrdata\nV1 in 0 DC 0 AC 1\nR1 in out 1k\nR2 out 0 1k\nC1 out 0 1u\n.control\n\
         dc V1 0 2 1\nset wr_vecnames\nwrdata dc.txt v(out) V(IN)*2\nac lin 3 1 1k\n\
         wrdata ac.txt v(out) mag(v(out))\nset wr_singlescale\nset appendwrite\n\
         wrdata ac.txt v(out) mag(v(out))\nset numdgt=3\nset wr_onespace\n\
         let x = vector(3)\nlet y = x*x\nwrdata ac.txt y vs x\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let files: Vec<_> = presented
        .iter()
        .filter_map(|request| match &request.kind {
            ControlPresentationKind::File { path, text, append } => {
                Some((path.as_str(), text.as_str(), *append))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        files,
        [
            (
                "dc.txt",
                " v-sweep         v(out)          v-sweep         v(IN)*2        \n\
                 \x200.00000000e+00  0.00000000e+00  0.00000000e+00  0.00000000e+00 \n\
                 \x201.00000000e+00  5.00000000e-01  1.00000000e+00  2.00000000e+00 \n\
                 \x202.00000000e+00  1.00000000e+00  2.00000000e+00  4.00000000e+00 \n",
                false
            ),
            (
                "ac.txt",
                " frequency       v(out)          v(out)          frequency       mag(v(out))    \n\
                 \x201.00000000e+00  4.99995065e-01 -1.57078082e-03  1.00000000e+00  4.99997533e-01 \n\
                 \x205.00500000e+02  1.43995183e-01 -2.26413292e-01  5.00500000e+02  2.68323670e-01 \n\
                 \x201.00000000e+03  4.59998342e-02 -1.44512741e-01  1.00000000e+03  1.51657236e-01 \n",
                false
            ),
            (
                "ac.txt",
                " frequency       v(out)          v(out)          mag(v(out))    \n\
                 \x201.00000000e+00  4.99995065e-01 -1.57078082e-03  4.99997533e-01 \n\
                 \x205.00500000e+02  1.43995183e-01 -2.26413292e-01  2.68323670e-01 \n\
                 \x201.00000000e+03  4.59998342e-02 -1.44512741e-01  1.51657236e-01 \n",
                true
            ),
            (
                "ac.txt",
                "x y \n 0.000e+00  0.000e+00 \n 1.000e+00  1.000e+00 \n 2.000e+00  4.000e+00 \n",
                true
            ),
        ]
    );
}

/// `unlet` (postcoms.c:54) drops a vector `let` bound and a scalar with
/// it, so a later read of either fails where ngspice-46 finds the vector
/// "not available"; the plot's own vectors stay, and a name no vector has
/// is nothing to remove.
#[test]
fn unlet_drops_the_vectors_let_bound() {
    for (read, missing) in [("print vint", "vint"), ("print one", "one")] {
        let (presented, error) = run_until_error(&format!(
            "unlet\nV1 in 0 PWL(0 0 1m 1)\nR1 in 0 1k\n.tran 0.5m 1m\n.control\nrun\n\
             let vint = 2*v(in)\nlet one = 1\nprint vint one\nunlet vint one none\n\
             print v(in)\n{read}\n.endc\n.end\n"
        ));
        let error = error
            .expect("a read after unlet fails")
            .to_ascii_lowercase();
        assert!(error.contains(missing), "{error}");
        // The print before unlet and `print v(in)` after it.
        assert_eq!(presented.len(), 2);
        assert!(matches!(
            &presented[1].kind,
            ControlPresentationKind::Print(traces) if traces[0].y.expression == "v(in)"
        ));
    }
}

/// `alter @m1[w]` changes a MOSFET's instance parameter for the analyses
/// after it, which set the instance up again for its new geometry. For a
/// level-1 NMOS of KP 100u in saturation, ngspice-46 prints i(vd) =
/// -3.20000e-04 at W/L = 10u/1u, then -6.40000e-04 at W = 20u, -3.20000e-04
/// at L = 2u and -9.60000e-04 at M = 3; a parameter MOSFETs lack is refused.
#[test]
fn alter_changes_a_mosfet_instance_parameter() {
    let (presented, error) = run_until_error(
        "alterw\nm1 d g 0 0 nch L=1u W=10u\nvg g 0 1.5\nvd d 0 1\n\
         .model nch nmos level=1 vto=0.7 kp=100u\n.control\nop\nprint i(vd)\n\
         alter @m1[w]=20u\nop\nprint i(vd)\nalter @m1[l]=2u\nop\nprint i(vd)\n\
         alter @m1[m]=3\nop\nprint i(vd)\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let currents: Vec<_> = presented
        .iter()
        .map(|request| printed(request)[0].y.samples[0].re)
        .collect();
    assert_eq!(currents.len(), 4);
    for (current, expected) in currents.iter().zip([-3.2e-4, -6.4e-4, -3.2e-4, -9.6e-4]) {
        assert!((current / expected - 1.0).abs() < 1e-6, "{currents:?}");
    }
    let (_, error) = run_until_error(
        "alterw\nm1 d g 0 0 nch L=1u W=10u\nvg g 0 1.5\nvd d 0 1\n\
         .model nch nmos level=1 vto=0.7 kp=100u\n.control\nalter @m1[bogus]=1\n.endc\n.end\n",
    );
    assert!(error.unwrap().contains("Unsupported MOSFET step parameter"));
}

/// `altermod` sets a model card's parameter, named through an instance of the
/// model or as the model itself, so every instance of the model changes. Two
/// level-1 NMOS of KP 100u share one model, and a resistor takes its value
/// from its model's `r`. ngspice-46 prints v(n2) = 5.000000e-01 and i(vd) =
/// -6.40000e-04, then 7.500000e-01 and -1.28000e-03 after `altermod R2 r =
/// 3k` and `altermod m1 kp=200u`, then 5.000000e-01 and -2.00000e-03 after
/// `altermod @rmod[r]=1k` and `altermod nch vto = 0.5`.
#[test]
fn altermod_changes_the_model_of_every_instance() {
    let deck = "altermod\nv1 n1 0 1\nr1 n1 n2 1k\nr2 n2 0 rmod\n.model rmod r (r=1k)\n\
                m1 d g 0 0 nch L=1u W=10u\nm2 d g 0 0 nch L=1u W=10u\nvg g 0 1.5\nvd d 0 1\n\
                .model nch nmos level=1 vto=0.7 kp=100u\n.control\nop\nprint v(n2) i(vd)\n\
                altermod R2 r = 3k\naltermod m1 kp=200u\nop\nprint v(n2) i(vd)\n\
                altermod @rmod[r]=1k\naltermod nch vto = 0.5\nop\nprint v(n2) i(vd)\n\
                .endc\n.end\n";
    let (presented, error) = run_until_error(deck);
    assert_eq!(error, None);
    let values: Vec<_> = presented
        .iter()
        .map(|request| {
            let traces = printed(request);
            (traces[0].y.samples[0].re, traces[1].y.samples[0].re)
        })
        .collect();
    assert_eq!(values.len(), 3);
    for ((voltage, current), (expected_voltage, expected_current)) in
        values
            .iter()
            .zip([(0.5, -6.4e-4), (0.75, -1.28e-3), (0.5, -2e-3)])
    {
        assert!(
            (voltage / expected_voltage - 1.0).abs() < 1e-9,
            "{values:?}"
        );
        assert!(
            (current / expected_current - 1.0).abs() < 1e-6,
            "{values:?}"
        );
    }
    let (_, error) = run_until_error(&deck.replace("altermod m1 kp", "altermod nothere kp"));
    assert!(error.unwrap().contains("'nothere' was not found"));
}

/// `wrs2p` (postcoms.c:624, rawfile.c:765) writes ports 1 and 2 of the sp
/// plot as Touchstone real and imaginary parts, labelled with `Rbase`. The
/// rows are ngspice-46's for a tee of 10 and 20 ohms and 1 uF between a 50
/// and a 75 ohm port.
#[test]
fn wrs2p_writes_the_two_port_touchstone_file_ngspice_writes() {
    let (presented, error) = run_until_error(
        "tee\nV1 in 0 dc 0 ac 1 portnum 1 z0 50\nR1 in mid 10\nR2 mid out 20\nC1 mid 0 1u\n\
         V2 out 0 dc 0 ac 0 portnum 2 z0 75\n.csparam Rbase=50\n.control\n\
         sp lin 3 1k 3k 0\nwrs2p tee.s2p\nwrs2p\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let file = |request: &ControlPresentation| match &request.kind {
        ControlPresentationKind::File { path, text, append } => {
            assert!(!append);
            (path.clone(), text.clone())
        }
        other => panic!("expected a file, got {other:?}"),
    };
    let (path, text) = file(&presented[0]);
    assert_eq!(path, "tee.s2p");
    assert_eq!(
        file(&presented[1]),
        ("s_param.s2p".to_owned(), text.clone())
    );
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 8);
    assert_eq!(&lines[..2], ["!2-port S-parameter file", "!Title: tee"]);
    assert!(lines[2].starts_with("!Generated by rspice "));
    assert_eq!(
        &lines[3..5],
        [
            "# Hz S RI R 50",
            "!freq           ReS11          ImS11          ReS21          ImS21          \
             ReS12          ImS12          ReS22          ImS22        ",
        ]
    );
    let ngspice = [
        " 1.000000e+03   3.030663e-01  -2.240656e-01   7.501108e-01  -1.733199e-01   \
         7.501108e-01  -1.733199e-01   1.280678e-03  -1.340670e-01  ",
        " 2.000000e+03   1.750809e-01  -3.889868e-01   6.511111e-01  -3.008903e-01   \
         6.511111e-01  -3.008903e-01  -7.529788e-02  -2.327456e-01  ",
        " 3.000000e+03   2.330906e-02  -4.782755e-01   5.337121e-01  -3.699571e-01   \
         5.337121e-01  -3.699571e-01  -1.661087e-01  -2.861704e-01  ",
    ];
    for (row, expected) in lines[5..].iter().zip(ngspice) {
        assert_eq!(row.len(), expected.len(), "{row}");
        let numbers = |row: &str| -> Vec<f64> {
            row.split_whitespace()
                .map(|word| word.parse().unwrap())
                .collect()
        };
        for (actual, expected) in numbers(row).into_iter().zip(numbers(expected)) {
            assert!(
                (actual - expected).abs() <= 1e-6 * expected.abs().max(1e-3),
                "{row}"
            );
        }
    }
}

/// span.c also leaves `Y_i_j` and `Z_i_j`, which cktspdum.c's
/// CKTspCalcSMatrix forms from S and each port's own z0. A tee of 10, 20 and
/// 30 ohms has Z = [[40, 30], [30, 50]] and Y = Z^-1 whatever the ports'
/// references; ngspice-46 prints these values with 50 and 75 ohm ports.
#[test]
fn sp_leaves_admittance_and_impedance_matrices_as_ngspice_does() {
    let (presented, error) = run_until_error(
        "tee\nV1 in 0 dc 0 ac 1 portnum 1 z0 50\nR1 in mid 10\nR2 mid out 20\n\
         R3 mid 0 30\nV2 out 0 dc 0 ac 0 portnum 2 z0 75\n.control\nsp lin 3 1k 3k 0\n\
         print z_1_1 Z_1_2 z_2_1 z_2_2 y_1_1 y_1_2 y_2_1 Y_2_2\ndisplay\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let traces = printed(&presented[0]);
    let expected = [40.0, 30.0, 30.0, 50.0]
        .into_iter()
        .chain([50.0, -30.0, -30.0, 40.0].map(|y| y / 1100.0));
    assert_eq!(traces.len(), 8);
    for (trace, expected) in traces.iter().zip(expected) {
        assert_eq!(trace.y.samples.len(), 3);
        for &sample in &trace.y.samples {
            assert!(
                (sample.re - expected).abs() < 1e-9 * expected.abs() && sample.im.abs() < 1e-12,
                "{}: {sample} != {expected}",
                trace.y.expression
            );
        }
    }
    let listing = texts(&presented).concat();
    for line in [
        "    S_2_2               : s-param, complex, 3 long\n",
        "    Y_1_2               : admittance, complex, 3 long\n",
        "    Z_2_1               : impedance, complex, 3 long\n",
    ] {
        assert!(listing.contains(line), "{listing}");
    }
}

/// ngspice sets `oscompiled` to the system it was built for
/// (frontend/init.c:40); the ngspice-46 Windows release echoes `8`, a Visual
/// Studio build, as this host's MSVC build does.
#[test]
fn oscompiled_names_the_build_system_as_ngspice_does() {
    let (presented, error) = run_until_error(
        "os\nV1 1 0 5\nR1 1 0 1k\n.control\necho $oscompiled\n\
         if $oscompiled = 1 | $oscompiled = 8\necho windows\nelse\necho other\nend\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let texts = texts(&presented);
    let code: u8 = texts[0].parse().unwrap();
    assert!(code <= 8);
    assert_eq!(texts[1], if cfg!(windows) { "windows" } else { "other" });
    if cfg!(all(windows, target_env = "msvc")) {
        assert_eq!(code, 8);
    }
}

fn files(presented: &[ControlPresentation]) -> Vec<(String, String, bool)> {
    presented
        .iter()
        .filter_map(|request| match &request.kind {
            ControlPresentationKind::File { path, text, append } => {
                Some((path.clone(), text.clone(), *append))
            }
            _ => None,
        })
        .collect()
}

/// ngspice `> file` and `>> file` send a command's output to a file, and the
/// words after the name stay the command's (frontend/streams.c:47
/// `cp_redirect`); a quoted `>` is text. For the same script ngspice-46
/// writes `a` to r1.txt, `b c` then `d` to r2.txt and `g` to r3.txt, and
/// echoes `e > f`.
#[test]
fn redirection_sends_a_commands_output_to_a_file_as_ngspice_does() {
    let (presented, error) = run_until_error(
        "redirect\nV1 1 0 1\nR1 1 0 1\n.control\necho a>r1.txt\necho b > r2.txt c\n\
         echo d >> r2.txt\necho \"e > f\"\necho g >& r3.txt\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    assert_eq!(texts(&presented), ["e > f"]);
    let file = |path: &str, text: &str, append| (path.to_owned(), text.to_owned(), append);
    assert_eq!(
        files(&presented),
        [
            file("r1.txt", "a\n", false),
            file("r2.txt", "b c\n", false),
            file("r2.txt", "d\n", true),
            file("r3.txt", "g\n", false),
        ]
    );
    for (line, message) in [
        ("echo x >", "missing name for output"),
        ("echo x > a > b", "ambiguous output redirect"),
    ] {
        let (_, error) = run_until_error(&format!(
            "redirect error\nV1 1 0 1\nR1 1 0 1\n.control\n{line}\n.endc\n.end\n"
        ));
        assert!(error.unwrap_or_default().contains(message), "{line}");
    }
}

/// ngspice `cd` moves the directory a relative file is written in
/// (frontend/com_chdir.c), and `$inputdir` is the deck's directory
/// (frontend/inp.c:589), which the presentation host names.
#[test]
fn cd_and_inputdir_place_redirected_files_as_ngspice_does() {
    let source = "cd\nV1 1 0 1\nR1 1 0 1\n.control\necho $inputdir\ncd sub\necho h > r4.txt\n\
                  cd $inputdir\necho i > r5.txt\n.endc\n.end\n";
    let program =
        ControlProgram::parse_deck_with_abort(source, ControlLimits::default(), &NoAbort).unwrap();
    let netlist = Netlist::parse(program.declarative_source()).unwrap();
    let mut session = program.start(netlist.params.clone());
    let mut circuit = ControlCircuit::new(netlist).unwrap();
    circuit.set_input_directory("decks".into());
    let engine = Engine::new(SimulationConfig::default());
    let mut presented = Vec::new();
    while let Some(command) = session
        .next_command(&mut circuit.evaluator(&engine), &NoAbort)
        .unwrap()
    {
        if let ControlCommandEffect::Presentation(request) = circuit
            .execute(&engine, &command, session.variables(), &NoAbort)
            .unwrap()
        {
            presented.push(request);
        }
    }
    assert_eq!(texts(&presented), ["decks"]);
    let joined = |directory: &str, file: &str| {
        std::path::Path::new(directory)
            .join(file)
            .to_string_lossy()
            .into_owned()
    };
    assert_eq!(
        files(&presented),
        [
            (joined("sub", "r4.txt"), "h\n".to_owned(), false),
            (
                joined(&joined("sub", "decks"), "r5.txt"),
                "i\n".to_owned(),
                false
            ),
        ]
    );
    let (_, error) = run_until_error("bare cd\nV1 1 0 1\nR1 1 0 1\n.control\ncd\n.endc\n.end\n");
    assert!(error.unwrap().contains("cd needs a directory"));
}

/// ngspice aliases `endif`, `endwhile`, `endforeach`, `endrepeat` and
/// `enddowhile` to `end`, and `begin` to `if 1` (frontend/cpitf.c:191). A
/// block the script never closes runs none of itself and nothing after it:
/// ngspice-46 echoes `before`, `batch`, `begun`, `after` for the first
/// script, only `before` for the second, nothing for the third, and exits 0
/// each time.
#[test]
fn block_aliases_close_blocks_and_an_unclosed_block_never_runs() {
    let (presented, error) = run_until_error(
        "aliases\nV1 1 0 1\nR1 1 0 1\n.control\necho before\nop\nif $?batchmode\necho batch\n\
         print v(1)\nelse\necho interactive\nendif\nbegin\necho begun\nend\nlet n = 0\n\
         while n < 2\nlet n = n + 1\nendwhile\necho after\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    assert_eq!(texts(&presented), ["before", "batch", "begun", "after"]);
    assert_eq!(
        printed(&presented[2])[0].y.samples,
        [ComplexValue::new(1.0, 0.0)]
    );

    let unclosed =
        "unclosed\nV1 1 0 1\nR1 1 0 1\n.control\necho before\nop\nIf 1\necho inside\n.endc\n.end\n";
    let (presented, error) = run_until_error(unclosed);
    assert_eq!(error, None);
    assert_eq!(texts(&presented), ["before"]);

    let nested = "nested\nV1 1 0 1\nR1 1 0 1\n.control\nop\nbegin\necho inside\nendwhatever\n\
                  echo after\nwhile 0\necho never\nendwhile\necho done\n.endc\n.end\n";
    let (presented, error) = run_until_error(nested);
    assert_eq!(error, None);
    assert!(texts(&presented).is_empty());

    let unclosed_block = |source: &str| {
        ControlProgram::parse_deck_with_abort(source, ControlLimits::default(), &NoAbort)
            .unwrap()
            .unclosed_block()
            .map(|(line, keyword)| (line, keyword.to_owned()))
    };
    assert_eq!(unclosed_block(unclosed), Some((7, "if".to_owned())));
    assert_eq!(unclosed_block(nested), Some((6, "begin".to_owned())));
    assert_eq!(
        unclosed_block("closed\nV1 1 0 1\n.control\nif 1\necho x\nendif\n.endc\n.end\n"),
        None
    );
}

/// ngspice `let name[index] = expression` (frontend/com_let.c:115) fills the
/// elements the index selects, which the values must fit exactly: an index
/// rounds to the nearest integer, a blank bound is the vector's end, and a
/// scalar `let` keeps its parameter in step. ngspice-46 echoes these lines
/// and prints `c` as `0`, `5`, `0+2j` for the same script.
#[test]
fn indexed_let_assigns_elements_as_ngspice_does() {
    let source = "indexed let\nV1 1 0 5\nR1 1 0 1k\n.control\nlet w = vector(5)\nlet w[2] = 10\n\
        echo $&w\nlet w[0:1] = vector(2) + 7\necho $&w\nlet w[3:] = vector(2) * 100\necho $&w\n\
        let w[:1] = vector(2) - 3\necho $&w\nlet n = 1\nlet w[n+3] = -1\nlet w[1.6] = 9\n\
        echo $&w\nlet w[ 0 ] = 42\necho $&w\nlet c = j(vector(3))\nlet c[1] = 5\nlet s = 4\n\
        let s[0] = 6\nlet t = s + unitvec(2)\necho $&const.s $&t\nop\nlet k = unitvec(3)\n\
        let k[2] = v(1)\necho $&k $&w\nprint c\n.endc\n.end\n";
    let (presented, error) = run_until_error(source);
    assert_eq!(error, None);
    assert_eq!(
        texts(&presented),
        [
            "0 1 10 3 4",
            "7 8 10 3 4",
            "7 8 10 0 100",
            "-3 -2 10 0 100",
            "-3 -2 9 0 -1",
            "42 -2 9 0 -1",
            "6 7 7",
            "1 1 5 42 -2 9 0 -1",
        ]
    );
    let c = &printed(presented.last().unwrap())[0];
    assert_eq!(
        c.y.samples,
        [
            ComplexValue::new(0.0, 0.0),
            ComplexValue::new(5.0, 0.0),
            ComplexValue::new(0.0, 2.0)
        ]
    );

    for (assignment, message) in [
        ("let z[0] = 1", "it cannot be indexed"),
        (
            "let w[0:9] = vector(10)",
            "high range (9) exceeds the maximum value (4)",
        ),
        (
            "let w[5] = 77",
            "high range (5) exceeds the maximum value (4)",
        ),
        ("let w[0:1] = 5", "required 2 elements, but 1 was supplied"),
        ("let w[0] = j(1)", "complex data cannot be used"),
        ("let w[-1] = 1", "negative index (-1) is not allowed"),
        ("let w[1][2] = 1", "too many dimensions"),
        ("let w[1,2] = 1", "too many dimensions"),
        (
            "let w[3:1] = vector(3)",
            "low range (3) is greater than high range (1)",
        ),
        ("let w[] = 1", "the index is empty"),
        ("let w[2]x = 1", "invalid text after the index"),
    ] {
        let (_, error) = run_until_error(&format!(
            "indexed let error\nV1 1 0 5\nR1 1 0 1k\n.control\nlet w = vector(5)\n{assignment}\n\
             .endc\n.end\n"
        ));
        let error = error.unwrap_or_default();
        assert!(error.contains(message), "{assignment}: {error}");
    }
}

/// ngspice binds a scalar `let` as a one-element vector of the current plot
/// (frontend/com_let.c:191 vec_new), so `plot.name` and `v(name)` read it.
/// ngspice-46 echoes `1000 3 6 3` and `1003` for the same script. A read
/// that names no plot keeps the session parameter, as before: `$&b` reads
/// it as ngspice prints a real, and `b` stays a parameter `$b` can expand.
#[test]
fn a_scalar_let_is_also_a_vector_of_its_plot() {
    let source = "scalar lets\nV1 in 0 2\nR1 in 0 1k\n.control\nsetplot new\nlet i1 = 1k\nop\n\
        let a = 3\nlet b = a * 2\necho $&unknown1.i1 $&op1.a $&b $&v(a)\n\
        print unknown1.i1 op1.a\nlet c = unknown1.i1 + op1.a\necho $&c $b\n.endc\n.end\n";
    let (presented, error) = run_until_error(source);
    assert_eq!(error, None);
    assert_eq!(
        texts(&presented),
        ["1000 3 6 3".to_owned(), format!("1003 {:.17e}", 6.0)]
    );
    let one = |value: f64| vec![num_complex::Complex64::from(value)];
    let qualified = printed(&presented[1]);
    assert_eq!(qualified[0].y.samples, one(1000.0));
    assert_eq!(qualified[1].y.samples, one(3.0));
    // In a plot `setplot new` made, ngspice-46 prints
    // `const.i1 = 1.000000e+03` and `op1.op1.v(in) = 2.000000e+00`.
    let (presented, error) = run_until_error(
        "user plot\nV1 in 0 2\nR1 in 0 1k\n.control\nlet i1 = 1k\nop\nsetplot new\n\
         print i1 op1.v(in)\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let traces = printed(&presented[0]);
    assert_eq!(traces[0].y.samples, one(1000.0));
    assert_eq!(traces[1].y.samples, one(2.0));
    // The plot copy follows a later scalar `let` of the name.
    let (presented, error) = run_until_error(
        "rebind\nV1 in 0 2\nR1 in 0 1k\n.control\nop\nlet a = 3\nlet a = a + 1\nprint op1.a\n\
         .endc\n.end\n",
    );
    assert_eq!(error, None);
    assert_eq!(printed(&presented[0])[0].y.samples, one(4.0));
}

/// ngspice shell variables (frontend/variable.c): `set` stores numbers
/// through ft_numparse, `$curplot` names the current plot, `strcmp` stores
/// the comparison, braces expand after substitution (parser/glob.c), `$#`
/// counts a list and `unset` removes a variable. ngspice-46 prints these
/// lines for the same script.
#[test]
fn shell_variables_expand_as_ngspice_does() {
    let source = "shell vars\nV1 in 0 2\nR1 in 0 1k\n.control\nsetplot new\nset gold = $curplot\n\
        let i1 = 1k\nop\nstrcmp flag $curplot $gold\nstrcmp same $gold unknown1\n\
        echo $gold $curplot $flag $same $?gold $?nothing $?batchmode\nset n = i1\n\
        set g = \"{$gold}.$n\"\necho $g\nif $g = 1000\necho equal\nend\n\
        set list = ( -4 2.50 x )\necho $list $#list\nforeach v $list\necho v $v\nend\n\
        set e = 1k f = 2.5 s = \"3\"\necho $e $f $s\nunset e\necho $?e\n.endc\n.end\n";
    let (presented, error) = run_until_error(source);
    assert_eq!(error, None);
    assert_eq!(
        texts(&presented),
        [
            "unknown1 op1 -1 0 1 0 1",
            "unknown1.i1",
            "equal",
            "-4 2.5 x 3",
            "v -4",
            "v 2.5",
            "v x",
            "1000 2.5 3",
            "0",
        ]
    );
    // A simulator option is not a shell variable: ngspice hands it to the
    // circuit, as `option` does, and an option `option` has no handler for
    // is refused rather than dropped.
    let (_, error) =
        run_until_error("option\nV1 in 0 2\nR1 in 0 1k\n.control\nset gmin=1e-12\n.endc\n.end\n");
    assert_eq!(error, None);
    let (_, error) =
        run_until_error("option\nV1 in 0 2\nR1 in 0 1k\n.control\nset rshunt=1e9\n.endc\n.end\n");
    assert!(error.unwrap().contains("RSHUNT"));
}

/// `set temp=100` sets the circuit's temperature for the analyses after it
/// (frontend/options.c:453), as `option temp=100` does: ngspice-46 prints
/// i(v1) = -1.00000e-03, then -5.78035e-04 through 1 kohm with TC1 = 0.01
/// at 100 C, then -1.00000e-03 again at 27 C.
#[test]
fn set_temp_sets_the_circuit_temperature() {
    let (presented, error) = run_until_error(
        "settemp\nV1 1 0 1\nR1 1 0 1k tc1=0.01\n.control\nop\nprint i(v1)\nset temp=100\n\
         op\nprint i(v1)\nset temp = 27\nop\nprint i(v1)\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    let currents: Vec<_> = presented
        .iter()
        .map(|request| printed(request)[0].y.samples[0].re)
        .collect();
    for (current, expected) in currents.iter().zip([-1e-3, -1.0 / 1730.0, -1e-3]) {
        assert!((current / expected - 1.0).abs() < 1e-9, "{currents:?}");
    }
    assert_eq!(currents.len(), 3);
}

/// ngspice `destroy` (frontend/postcoms.c:891) takes plots out of the plot
/// list: the newest remaining plot becomes current, and `destroy all` leaves
/// only the constants plot. ngspice-46 prints `v(out) = 1.500000e+00` of op1
/// and echoes `op1` then `const` for the same script.
#[test]
fn destroy_removes_plots_as_ngspice_does() {
    let source = "destroy\nV1 in 0 2\nR1 in out 1k\nR2 out 0 3k\n.control\ndestroy all\nop\n\
        tran 1u 2u\nlet a = v(out)\ndestroy tran1\nprint v(out)\nsetplot new\nlet b = 1\n\
        destroy unknown1\necho $curplot\ndestroy all\necho $curplot\n.endc\n.end\n";
    let (presented, error) = run_until_error(source);
    assert_eq!(error, None);
    let traces = printed(&presented[0]);
    assert_eq!(traces[0].y.samples.len(), 1);
    assert!((traces[0].y.samples[0].re - 1.5).abs() < 1e-9);
    assert_eq!(texts(&presented), ["op1", "const"]);
    for (script, message) in [
        ("op\ndestroy tran1", "no plot named 'tran1'"),
        ("op\ndestroy op1\nsetplot op1", "no plot named 'op1'"),
        (
            "op\ntran 1u 2u\nlet a = v(out)\ndestroy tran1\nprint tran1.a",
            "TRAN1.A",
        ),
        ("destroy", "constants plot"),
    ] {
        let (_, error) = run_until_error(&format!(
            "destroy\nV1 in 0 2\nR1 in out 1k\nR2 out 0 3k\n.control\n{script}\n.endc\n.end\n"
        ));
        let error = error.unwrap();
        assert!(error.contains(message), "{script}: {error}");
    }
}

/// ngspice `save` narrows what a later analysis keeps; every vector it
/// names stays readable here, as in ngspice-46, which prints
/// `v(out) = 1.500000e+00` for the same script.
#[test]
fn save_keeps_the_vectors_it_names_readable() {
    let (presented, error) = run_until_error(
        "save\nV1 in 0 2\nR1 in out 1k\nR2 out 0 3k\n.control\nsave out v(in)\nop\n\
         print v(out)\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    assert!((printed(&presented[0])[0].y.samples[0].re - 1.5).abs() < 1e-9);
}

/// ngspice names a source inside a subcircuit `v.x1.vs`; `print
/// v.x1.vs#branch` reads the -2 mA ngspice-46 prints for the same script.
#[test]
fn a_subcircuit_branch_reads_by_its_ngspice_flat_name() {
    let (presented, error) = run_until_error(
        "flat branch\nX1 1 0 sub\nR1 1 0 1k\n.subckt sub a b\nVs a b 2\n.ends\n\
         .control\nsave v.x1.vs#branch\nop\nprint v.x1.vs#branch\n.endc\n.end\n",
    );
    assert_eq!(error, None);
    assert!((printed(&presented[0])[0].y.samples[0].re + 2e-3).abs() < 1e-12);
}

// Reference measurements below use ngspice-46 with numdgt=14 and
// .options TEMP=27.000101878086923 TNOM=27.000101878086923.
// This matches kT/q at 27 °C with SI constants while keeping T/Tnom = 1.
const Q1_BIAS_GM: f64 = 2.298_095_589_325_25e-2;

/// Return the samples from each print in the bipolar deck.
fn device_quantities(script: &str) -> Vec<Vec<Vec<ComplexValue>>> {
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice));
    let source = format!(
        "device quantities\nVCC c 0 5\nVB b 0 dc 0.7 ac 1\nR1 c 0 1k\nQ1 c b 0 npn1\n\
         .model npn1 NPN(IS=1e-15 BF=100 VAF=20 VAR=30 IKF=10m RB=10 RC=1 RE=1 CJE=1p \
         CJC=1p TF=1n)\n.control\n{script}.endc\n.end\n"
    );
    let (_, presented) = drive(&source, &engine, |_| {});
    presented
        .iter()
        .map(|request| {
            printed(request)
                .iter()
                .map(|trace| trace.y.samples.clone())
                .collect()
        })
        .collect()
}

fn assert_quantity(column: &[ComplexValue], expected: &[f64], tolerance: f64) {
    assert_eq!(column.len(), expected.len(), "{column:?}");
    for (value, expected) in column.iter().zip(expected) {
        assert!(
            (value.re - expected).abs() <= tolerance * expected.abs(),
            "{} against {expected}",
            value.re
        );
    }
}

/// `@device[quantity]` after `op` is the device's value whether or not a
/// `save` named it. An instance parameter answers too.
#[test]
fn print_and_let_read_a_device_quantity_after_an_operating_point() {
    let quantities = [
        ("gm", Q1_BIAS_GM),
        ("go", 2.623_309_998_188_91e-5),
        ("gpi", 2.134_895_062_805_41e-4),
        ("gmu", 1.000_000_000_204_22e-12),
        ("ic", 6.252_192_642_296_92e-4),
        ("ib", 5.521_886_609_115_27e-6),
    ];
    let names = quantities
        .iter()
        .map(|(name, _)| format!("@q1[{name}]"))
        .collect::<Vec<_>>()
        .join(" ");
    for script in [
        format!("op\nprint {names}\n"),
        format!("save {names}\nop\nprint {names}\n"),
    ] {
        let printed = device_quantities(&script);
        for (column, (_, expected)) in printed[0].iter().zip(quantities) {
            assert_quantity(column, &[expected], 1.0e-6);
        }
    }
    let printed = device_quantities(
        "op\nlet x = @q1[gm]*2\nprint x\nprint @q1[gm]+@q1[go]\nprint @r1[resistance]\n\
         print @vcc[dc]\n",
    );
    assert_quantity(&printed[0][0], &[4.596_191_178_650_50e-2], 1.0e-6);
    assert_quantity(&printed[1][0], &[2.300_718_899_323_44e-2], 1.0e-6);
    assert_quantity(&printed[2][0], &[1000.0], 1.0e-12);
    assert_quantity(&printed[3][0], &[5.0], 1.0e-12);
}

/// A saved quantity is a vector of the plot; anything else is what the device
/// was left holding, one value long. ngspice-46 stops its sweep points
/// less tightly than the operating point, hence the wider tolerance.
#[test]
fn a_saved_quantity_is_a_vector_and_an_unsaved_one_the_last_state() {
    let printed = device_quantities("dc vb 0.6 0.8 0.1\nprint @q1[gm]\n");
    assert_quantity(&printed[0][0], &[2.757_930_268_248_78e-1], 5.0e-5);

    let printed = device_quantities(
        "save @q1[gm]\ndc vb 0.6 0.8 0.1\nprint @q1[gm]\nprint @q1[go]\nprint v(c)+@q1[go]\n",
    );
    assert_quantity(
        &printed[0][0],
        &[
            5.481_741_625_040_12e-4,
            2.298_046_745_825_44e-2,
            2.757_930_268_248_78e-1,
        ],
        5.0e-5,
    );
    assert_quantity(&printed[1][0], &[4.444_529_138_168_97e-4], 5.0e-5);
    assert_eq!(printed[2][0].len(), 3);

    // ngspice-46: unsaved after `tran` or `ac`, one bias value;
    // saved through a transient, a value per time point; saved through `ac`,
    // the one bias value, as complex data.
    for analysis in ["tran 0.1n 0.5n", "ac lin 2 1k 2k"] {
        let printed = device_quantities(&format!("{analysis}\nprint @q1[gm]\n"));
        assert_quantity(&printed[0][0], &[Q1_BIAS_GM], 1.0e-6);
    }
    let printed =
        device_quantities("save @q1[gm] v(c)\ntran 0.1n 0.5n\nprint @q1[gm]\nprint v(c)\n");
    assert!(printed[0][0].len() > 1);
    assert_eq!(printed[0][0].len(), printed[1][0].len());
    assert_quantity(
        &printed[0][0][printed[0][0].len() - 1..],
        &[Q1_BIAS_GM],
        1.0e-6,
    );
    let printed = device_quantities("save @q1[gm] v(c)\nac lin 2 1k 2k\nprint @q1[gm]\n");
    assert_quantity(&printed[0][0], &[Q1_BIAS_GM], 1.0e-6);
}

/// The state is the last analysis's whichever plot is current. After `op`
/// then the sweep, ngspice-46 prints 2.757943e-01 for `@q1[gm]` from op1 too.
#[test]
fn a_device_quantity_follows_the_last_analysis_not_the_current_plot() {
    let printed =
        device_quantities("op\ndc vb 0.6 0.8 0.1\nsetplot op1\nprint @q1[gm]\nprint op1.@q1[gm]\n");
    assert_quantity(&printed[0][0], &[2.757_930_268_248_78e-1], 5.0e-5);
    assert_quantity(&printed[1][0], &[2.757_930_268_248_78e-1], 5.0e-5);
}

#[test]
fn a_device_quantity_no_device_answers_is_refused_by_name() {
    let (_, error) = run_until_error(
        "unknown\nV1 1 0 1\nR1 1 0 1k\n.control\nop\nprint @r1[nope]\n.endc\n.end\n",
    );
    let error = error.expect("an unknown quantity refuses");
    assert!(error.contains("@R1[nope]"), "{error}");
}

/// One section of a raw file: its plot, flags, `name type` variables and
/// points, with each ASCII row's numbers.
#[derive(Debug, PartialEq)]
struct RawSection {
    plot: String,
    flags: String,
    variables: Vec<String>,
    points: usize,
    values: Vec<Vec<f64>>,
}

fn ascii_raw(text: &str) -> Vec<RawSection> {
    let mut sections: Vec<RawSection> = Vec::new();
    for line in text.lines() {
        if let Some(plot) = line.strip_prefix("Plotname: ") {
            sections.push(RawSection {
                plot: plot.into(),
                flags: String::new(),
                variables: Vec::new(),
                points: 0,
                values: Vec::new(),
            });
        }
        let Some(section) = sections.last_mut() else {
            continue;
        };
        if let Some(flags) = line.strip_prefix("Flags: ") {
            section.flags = flags.into();
        } else if let Some(points) = line.strip_prefix("No. Points: ") {
            section.points = points.parse().unwrap();
        } else if let Some(variable) = line
            .strip_prefix('\t')
            .filter(|_| section.values.is_empty())
            && let [_, name, kind, ..] = variable.split('\t').collect::<Vec<_>>()[..]
                .iter()
                .map(|field| field.split(' ').next().unwrap())
                .collect::<Vec<_>>()[..]
        {
            section.variables.push(format!("{name} {kind}"));
        } else if let Some((first, rest)) = line.trim_start().split_once('\t')
            && first.parse::<usize>().is_ok()
        {
            section.values.push(vec![rest.parse().unwrap()]);
        } else if let Some(value) = line.strip_prefix('\t') {
            section
                .values
                .last_mut()
                .unwrap()
                .push(value.parse().unwrap());
        }
    }
    sections
}

fn raw_files(presented: &[ControlPresentation]) -> Vec<(String, Vec<u8>, bool)> {
    presented
        .iter()
        .filter_map(|request| match &request.kind {
            ControlPresentationKind::RawFile {
                path,
                bytes,
                append,
            } => Some((path.clone(), bytes.clone(), *append)),
            _ => None,
        })
        .collect()
}

fn run_write(deck: &str, script: &str) -> Vec<(String, Vec<u8>, bool)> {
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Ngspice));
    let source = format!("{deck}.control\n{script}.endc\n.end\n");
    let (_, presented) = drive(&source, &engine, |_| {});
    raw_files(&presented)
}

fn names_of(section: &RawSection) -> Vec<&str> {
    section.variables.iter().map(String::as_str).collect()
}

/// A section lists the plot's scale first, then what was named; a node and a
/// branch are written `v(name)` and `i(name)`, and arithmetic has no type.
/// Each list here is the header ngspice-46 writes for the same `write`.
#[test]
fn write_names_an_operating_points_vectors_as_ngspice_does() {
    let deck = "* w op\nV1 a 0 1\nR1 a b 1k\nR2 b 0 1k\nL1 b c 1u\nR3 c 0 10\n";
    let files = run_write(
        deck,
        "set filetype=ascii\nop\nwrite\nwrite one.raw v(b)\n\
         write three.raw v(b)*2 v(a)-v(b) i(l1)+1\nwrite four.raw v(b) b c\nwrite five.raw 3\n",
    );
    let sections = |index: usize| ascii_raw(std::str::from_utf8(&files[index].1).unwrap());
    assert_eq!(files[0].0, "rawspice.raw");
    assert_eq!(
        names_of(&sections(0)[0]),
        [
            "v(a) voltage",
            "v(b) voltage",
            "v(c) voltage",
            "i(l1) current",
            "i(v1) current"
        ]
    );
    let one = sections(1);
    assert_eq!(names_of(&one[0]), ["v(a) voltage", "v(b) voltage"]);
    assert_eq!(one[0].plot, "Operating Point");
    assert_eq!(one[0].points, 1);
    assert!((one[0].values[0][1] - 9.803921568627e-3).abs() < 1e-12);
    assert_eq!(
        names_of(&sections(2)[0]),
        [
            "v(a) voltage",
            "v(b)*2 notype",
            "v(a)-v(b) notype",
            "i(l1)+1 notype"
        ]
    );
    assert_eq!(
        names_of(&sections(3)[0]),
        [
            "v(a) voltage",
            "v(b) voltage",
            "v(b) voltage",
            "v(c) voltage"
        ]
    );
    assert_eq!(names_of(&sections(4)[0]), ["v(a) voltage", "3 notype"]);
}

/// Vectors of two plots make two sections, in the order first named, and a
/// name that carries its plot keeps it: ngspice-46 writes `v(op1.v(b))`. A
/// let of arithmetic has no type, and a short vector is padded with zeros.
#[test]
fn write_makes_a_section_per_plot_as_ngspice_does() {
    let deck = "* w tran\nV1 a 0 PULSE(0 1 1n 1n 1n 5n 20n)\nR1 a b 1k\nR2 b 0 1k\nC1 b 0 1p\n";
    let files = run_write(
        deck,
        "set filetype=ascii\nop\ntran 1n 5n\nwrite both.raw op1.v(b) v(b) i(v1) op1.i(v1)\n\
         write all.raw\nlet w = v(b)*2\nwrite let.raw w\nwrite short.raw 3 v(b)\n\
         ac lin 3 1k 100k\nwrite ac.raw v(b)\n",
    );
    let both = ascii_raw(std::str::from_utf8(&files[0].1).unwrap());
    assert_eq!(both.len(), 2);
    assert_eq!(both[0].plot, "Operating Point");
    assert_eq!(
        names_of(&both[0]),
        [
            "v(a) voltage",
            "v(op1.v(b)) voltage",
            "i(op1.i(v1)) current"
        ]
    );
    assert_eq!(both[1].plot, "Transient Analysis");
    assert_eq!(
        names_of(&both[1]),
        ["time time", "v(b) voltage", "i(v1) current"]
    );
    assert_eq!(both[1].points, both[1].values.len());
    assert!(both[1].points > 1);

    let all = ascii_raw(std::str::from_utf8(&files[1].1).unwrap());
    assert_eq!(
        names_of(&all[0]),
        ["time time", "v(a) voltage", "v(b) voltage", "i(v1) current"]
    );
    let of_let = ascii_raw(std::str::from_utf8(&files[2].1).unwrap());
    assert_eq!(names_of(&of_let[0]), ["time time", "w notype"]);

    let short = std::str::from_utf8(&files[3].1).unwrap();
    assert!(short.contains("\t1\t3\tnotype dims=1\n"), "{short}");
    let short = ascii_raw(short);
    assert_eq!(short[0].values[0][1], 3.0);
    assert_eq!(short[0].values[1][1], 0.0);

    let ac = std::str::from_utf8(&files[4].1).unwrap();
    assert!(ac.contains("Flags: complex\n"), "{ac}");
    assert!(
        ac.contains(" 0\t1.000000000000000e+03,0.000000000000000e+00\n"),
        "{ac}"
    );
}

/// ngspice's default is binary: doubles after a `Binary:` line. `appendwrite`
/// asks the host to add to the file.
#[test]
fn write_defaults_to_binary_and_appendwrite_appends() {
    let deck = "* w bin\nV1 a 0 1\nR1 a b 1k\nR2 b 0 1k\n";
    let files = run_write(
        deck,
        "op\nwrite b.raw v(b)\nset appendwrite\nwrite b.raw v(a)\n",
    );
    assert!(!files[0].2);
    assert!(files[1].2);
    let bytes = &files[0].1;
    let values = bytes
        .windows(8)
        .position(|window| window == b"Binary:\n")
        .map(|start| &bytes[start + 8..])
        .expect("a binary section");
    assert_eq!(values.len(), 16);
    let b = f64::from_le_bytes(values[8..16].try_into().unwrap());
    assert!((b - 0.5).abs() < 1e-12, "{b}");
}

/// `write` with no list writes what `save` kept of a device; ngspice-46 lists
/// `v(c)`, then `@q1[gm]`, with the gm of the deck above.
#[test]
fn write_lists_a_saved_device_quantity() {
    let deck = "device\nVCC c 0 5\nVB b 0 dc 0.7\nR1 c 0 1k\nQ1 c b 0 npn1\n\
                .model npn1 NPN(IS=1e-15 BF=100 VAF=20 VAR=30 IKF=10m RB=10 RC=1 RE=1 CJE=1p \
                CJC=1p TF=1n)\n";
    let files = run_write(deck, "set filetype=ascii\nsave @q1[gm] c\nop\nwrite\n");
    let text = std::str::from_utf8(&files[0].1).unwrap();
    assert!(text.contains("\t@q1[gm]\tnotype\n"), "{text}");
    assert_eq!(ascii_raw(text)[0].variables[0], "v(c) voltage");
    assert!(
        ascii_raw(text)[0]
            .values
            .iter()
            .any(|row| row.iter().any(|value| (value - Q1_BIAS_GM).abs() < 1e-7))
    );
}

#[test]
fn a_save_command_narrows_the_vectors_a_later_analysis_keeps() {
    // ngspice `save` (frontend/breakp2.c:34) narrows what the next run keeps,
    // so `allv` after it names the saved voltage alone.
    let source = "* control save\n\
                  V1 in 0 PULSE(0 1 0 1n 1n 5n 10n)\n\
                  R1 in mid 1k\n\
                  R2 mid out 1k\n\
                  C1 out 0 1p\n\
                  .control\n\
                  save v(out)\n\
                  tran 0.1n 10n\n\
                  plot allv\n\
                  .endc\n\
                  .end\n";
    let engine = Engine::new(SimulationConfig::default());
    let (circuit, presentation) = drive(source, &engine, |_| {});
    let ControlAnalysisResult::Transient(result) = &circuit.datasets()[0].result else {
        panic!("expected transient data");
    };
    let kept = result
        .voltages
        .iter()
        .filter(|waveform| !waveform.is_empty())
        .count();
    assert_eq!(kept, 1);
    let [plot] = presentation.as_slice() else {
        panic!("expected one plot, got {}", presentation.len());
    };
    let ControlPresentationKind::Plot { traces, .. } = &plot.kind else {
        panic!("expected a plot");
    };
    let names: Vec<_> = traces
        .iter()
        .map(|trace| trace.y.expression.to_ascii_lowercase())
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(names[0].contains("out"), "{names:?}");
}
