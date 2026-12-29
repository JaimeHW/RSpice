use rspice_core::engine::Engine;
use rspice_core::netlist::{AnalysisCommand, Netlist, StepCommand, StepSweep, StepTarget};
use rspice_core::solver::SimulationResult;

fn step_values(step: &StepCommand) -> Vec<f64> {
    match &step.sweep {
        StepSweep::List(values) => values.clone(),
        other => panic!("test expects LIST sweep, got {other:?}"),
    }
}

fn branch_current(result: &SimulationResult, branch: &str) -> f64 {
    result
        .branch_current_named(branch)
        .unwrap_or_else(|| panic!("missing branch {branch} in {:?}", result.branch_names))
}

fn explicit_temp_deck(temp_c: f64) -> String {
    format!(
        "* diode temperature reference\n\
         .options temp={temp_c:.15}\n\
         v1 in 0 dc 0.7\n\
         d1 in 0 dmod\n\
         .model dmod d (is=1e-14 n=1 rs=0 cjo=0)\n\
         .op\n\
         .end\n"
    )
}

#[test]
fn dc_and_step_replay_eager_parameters_at_the_selected_temperature() {
    use rspice_core::{SimulationConfig, SimulationConfigOverrides};
    let deck = Netlist::parse(
        "Thermal replay\n.param p=1\n.options temp={p*75}\n.param x={TEMP}\n\
         I1 0 out .001\nR1 out 0 {1k*x}\n.end",
    )
    .unwrap();
    let pinned = Engine::try_new_for_netlist(
        SimulationConfig::default(),
        &deck,
        SimulationConfigOverrides {
            temperature_kelvin: Some(348.15),
            ..Default::default()
        },
    )
    .unwrap();
    for (engine, last) in [
        (Engine::default(), 150.),
        (
            Engine::new_with_resolved_config(pinned.config().clone()),
            75.,
        ),
        (pinned, 75.),
    ] {
        for rows in [
            engine.run_dc_sweep(&deck, "p", 1., 2., 1.).unwrap(),
            engine.run_step(&deck, "p", &[1., 2.]).unwrap(),
        ] {
            assert_eq!(rows.len(), 2);
            for ((_, op), expected) in rows.iter().zip([75., last]) {
                assert!((op.try_voltage_named("out").unwrap() - expected).abs() < 1e-10);
            }
        }
        assert!(engine.run_step(&deck, "missing", &[1.]).is_err());
        let coordinates = engine.run_dc_sweep(&deck, "TEMP", 25., 50., 25.).unwrap();
        assert_eq!(coordinates.len(), 2);
        for (temperature, op) in coordinates {
            assert!((op.try_voltage_named("out").unwrap() - temperature).abs() < 1e-10);
        }
    }
}

#[test]
fn unrepresentable_spacing_is_reported_by_both_step_planners_and_dc() {
    use rspice_core::ResourceLimits;
    use rspice_core::abort_signal::NoAbort;
    use rspice_core::engine::{StepPlanLimits, bounded_dc_sweep_points};
    use rspice_core::execution::{DeckPlan, DeckPlanError};
    use rspice_core::netlist::DcSweepSpec;

    let netlist = Netlist::parse(
        "unrepresentable sweep\n.param rval=1\nV1 in 0 1\nR1 in 0 {rval}\n.step param rval 1 2 1e-50\n.op\n.end\n",
    ).unwrap();
    let error = DeckPlan::from_netlist(&netlist, &ResourceLimits::default()).unwrap_err();
    assert!(
        matches!(error, DeckPlanError::UnrepresentableSweep { ref axis } if axis == "param:rval")
    );
    let steps = netlist
        .analyses
        .iter()
        .filter_map(|analysis| match analysis {
            AnalysisCommand::Step(step) => Some(step.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    let engine = Engine::default();
    let error = engine
        .plan_step_commands_with_abort(
            &netlist,
            &steps,
            StepPlanLimits::from_resource_limits(ResourceLimits::default()),
            &NoAbort,
        )
        .expect_err("STEP must reject duplicate generated points");
    assert!(
        error.to_string().contains("spacing cannot be represented"),
        "{error}"
    );
    let error = bounded_dc_sweep_points(&engine, &DcSweepSpec::linear(1.0, 2.0, 1e-50), &NoAbort)
        .unwrap_err();
    assert!(
        error.to_string().contains("spacing cannot be represented"),
        "{error}"
    );
}

#[test]
fn step_temp_list_rebuilds_operating_point_at_each_temperature() {
    let deck = "* .STEP TEMP should execute as temperature-configured OP runs\n\
                v1 in 0 dc 0.7\n\
                d1 in 0 dmod\n\
                .model dmod d (is=1e-14 n=1 rs=0 cjo=0)\n\
                .step temp list 25 100\n\
                .op\n\
                .end\n";
    let netlist = Netlist::parse(deck).expect(".STEP TEMP deck parses");
    let step = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Step(step) => Some(step),
            _ => None,
        })
        .expect(".STEP TEMP command captured");
    assert_eq!(step.target, StepTarget::Temp);

    let values = step_values(step);
    let engine = Engine::default();
    let stepped = engine
        .step_netlists_for_command(&netlist, step, &values)
        .and_then(|runs| {
            runs.into_iter()
                .map(|(value, run)| engine.run_dc_op(&run).map(|result| (value, result)))
                .collect::<Result<Vec<_>, _>>()
        })
        .expect(".STEP TEMP should execute OP runs at each requested temperature");

    assert_eq!(stepped.len(), 2, "both temperature points should solve");
    for ((temp_c, result), expected_temp) in stepped.iter().zip([25.0, 100.0]) {
        assert!(
            (*temp_c - expected_temp).abs() < 1.0e-12,
            "step result should preserve requested temperature, got {temp_c}"
        );

        let direct_netlist =
            Netlist::parse(&explicit_temp_deck(expected_temp)).expect("direct temp deck parses");
        let direct = Engine::default()
            .run_dc_op(&direct_netlist)
            .expect("direct temperature OP solves");
        let got = branch_current(result, "v1");
        let expected = branch_current(&direct, "v1");
        let abs = (got - expected).abs();
        let tol = 1.0e-12_f64.max(1.0e-10 * expected.abs());
        assert!(
            abs <= tol,
            ".STEP TEMP {expected_temp}C I(V1) mismatch: got {got:.12e}, expected {expected:.12e}, abs {abs:.3e} > {tol:.3e}"
        );
    }

    let low_temp_current = branch_current(&stepped[0].1, "v1");
    let high_temp_current = branch_current(&stepped[1].1, "v1");
    assert!(
        (low_temp_current - high_temp_current).abs() > 1.0e-9,
        "temperature-stepped diode current should visibly change: 25C={low_temp_current:.12e}, 100C={high_temp_current:.12e}"
    );
}
