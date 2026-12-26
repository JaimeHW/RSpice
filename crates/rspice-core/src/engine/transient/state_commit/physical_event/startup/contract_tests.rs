use super::*;
use crate::abort_signal::NoAbort;

fn fixture(
    source: &str,
) -> (
    Engine,
    crate::CircuitData,
    Option<AcceptedTransientOperatingPointContract>,
    charge_event::EventOptions,
) {
    let mut engine = Engine::default();
    engine.config.spice_dialect = SpiceDialect::Ngspice;
    engine.config.convergence_config.gmin_target = 0.0;
    engine.config.convergence_config.junction_gmin_target = 0.0;
    let deck = Netlist::parse(&format!(
        "OP contract\n{source}\nR1 n 0 1k\nC1 n 0 1p\n.end\n"
    ))
    .unwrap();
    let mut circuit = engine.build_circuit(&deck).unwrap();
    circuit.set_independent_source_context(
        crate::circuit::SourceTimeBasis {
            tstep: 1e-10,
            tstop: 1e-8,
        },
        SpiceDialect::Ngspice,
        engine.config.resource_limits,
    );
    let mut matrix = engine.build_matrix(&circuit).unwrap();
    circuit.link_indices(&matrix);
    let (_, _, contract) = engine
        .solve_transient_initial_solution(&deck, &mut circuit, &mut matrix, &NoAbort)
        .unwrap();
    let options = charge_event::EventOptions {
        limits: engine.config.resource_limits,
        solver: matrix.solver_options(),
        nodal_gmin: 0.0,
        iterations: 80,
        backtracks: 32,
        voltage_tolerance: 1e-11,
        current_tolerance: 1e-13,
        charge_tolerance: 1e-25,
        relative_tolerance: 1e-11,
        compiled: Default::default(),
    };
    (engine, circuit, contract, options)
}

#[test]
fn startup_op_contract_requires_unchanged_conditioning_and_no_released_ic() {
    let (engine, circuit, contract, mut options) = fixture("V1 n 0 1");
    assert!(
        engine
            .starts_from_operating_point(&circuit, contract, &options, &NoAbort)
            .unwrap()
    );
    options.nodal_gmin = 1e-12;
    assert!(
        !engine
            .starts_from_operating_point(&circuit, contract, &options, &NoAbort)
            .unwrap()
    );
    options.nodal_gmin = 0.0;
    let mut changed = contract.unwrap();
    changed.junction_gmin = Some(1e-12);
    assert!(
        !engine
            .starts_from_operating_point(&circuit, Some(changed), &options, &NoAbort)
            .unwrap()
    );
    changed = contract.unwrap();
    changed.linear_system = TransientOperatingPointLinearSystem::CurrentSeededInductors;
    assert!(
        !engine
            .starts_from_operating_point(&circuit, Some(changed), &options, &NoAbort)
            .unwrap()
    );
    assert!(
        !engine
            .starts_from_operating_point(&circuit, None, &options, &NoAbort)
            .unwrap()
    );
    let (engine, circuit, contract, options) = fixture(".ic V(n)=1");
    assert!(contract.is_none());
    assert!(
        !engine
            .starts_from_operating_point(&circuit, contract, &options, &NoAbort)
            .unwrap()
    );
}

#[test]
fn startup_op_contract_does_not_suppress_a_subtolerance_authored_source_jump() {
    let (engine, circuit, contract, options) = fixture("I1 0 n PWL(0 0 0 1e-20 1 1e-20)");
    assert!(contract.is_some());
    let source = &circuit.current_sources;
    let published = source.value_at_time_on_side(0, 0.0, SourceTimeSide::Published);
    let outgoing = source.value_at_time_on_side(0, 0.0, SourceTimeSide::RightLimit);
    assert_ne!(published, outgoing);
    assert!((published - outgoing).abs() < options.current_tolerance);
    assert!(
        !engine
            .starts_from_operating_point(&circuit, contract, &options, &NoAbort)
            .unwrap()
    );
}

#[test]
fn startup_op_contract_needs_smooth_behavioral_forcing() {
    for (source, expected) in [("V={1+time^2}", true), ("V={if(time>1,2,1)}", false)] {
        let (engine, circuit, contract, options) = fixture(&format!("B1 n 0 {source}"));
        assert_eq!(
            engine
                .starts_from_operating_point(&circuit, contract, &options, &NoAbort)
                .unwrap(),
            expected,
            "{source}"
        );
    }
}
