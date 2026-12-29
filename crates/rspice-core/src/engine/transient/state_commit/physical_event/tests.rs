use super::*;

mod integration;
use crate::abort_signal::NoAbort;

mod transmission_line;

fn options() -> charge_event::EventOptions {
    charge_event::EventOptions {
        limits: crate::resource::ResourceLimits::default(),
        solver: crate::solver::SolverOptions::default(),
        nodal_gmin: 0.0,
        iterations: 80,
        backtracks: 32,
        voltage_tolerance: 1e-11,
        current_tolerance: 1e-13,
        charge_tolerance: 1e-25,
        relative_tolerance: 1e-11,
        compiled: Default::default(),
    }
}

fn close(actual: Value, expected: Value, absolute: Value) {
    assert!(
        (actual - expected).abs() <= absolute + 1e-10 * expected.abs(),
        "{actual:e} != {expected:e}"
    );
}

/// A restarted, constant-current epoch has no mutual inductive emf, regardless
/// of the companion chosen to inspect it. Restoring the same physical state
/// must not change that equation.
fn assert_flat_mutual_flux(circuit: &crate::CircuitData, solution: &[Value]) {
    let mut restored = circuit.clone();
    restored.restore_coupled_inductor_pair_state(solution);
    for coefficients in [
        CompanionCoefficients::backward_euler(),
        CompanionCoefficients::trapezoidal(),
        CompanionCoefficients::gear2_variable_step(0.2, 0.3),
    ] {
        for state in [circuit, &restored] {
            let mut residual = vec![0.0; state.matrix_size()];
            for pair in &state.coupled_inductor_pairs {
                pair.device
                    .add_transient_mutual_correction_rhs_with_current_map(
                        [
                            state.num_nodes() + pair.branch1_ordinal,
                            state.num_nodes() + pair.branch2_ordinal,
                        ],
                        &mut residual,
                        solution,
                        0.2,
                        &coefficients,
                        |_, currents| currents,
                    );
            }
            assert!(
                residual.iter().all(|value| value.abs() < 1e-14),
                "constant winding currents must produce zero mutual emf: {residual:?}"
            );
        }
    }
}

fn fixture(
    text: &str,
) -> (
    Engine,
    crate::CircuitData,
    crate::solver::StaticMatrix,
    Vec<Value>,
    BjtTransientHistory,
) {
    let deck = Netlist::parse(text).unwrap();
    let mut engine = Engine::default();
    let c = &mut engine.config.convergence_config;
    c.gmin_target = 0.0;
    c.junction_gmin_target = 0.0;
    c.voltage_reltol = 1e-11;
    c.voltage_abstol = 1e-11;
    c.current_abstol = 1e-13;
    c.residual_reltol = 1e-11;
    let mut circuit = engine.build_circuit(&deck).unwrap();
    let mut matrix = engine.build_matrix(&circuit).unwrap();
    circuit.link_indices(&matrix);
    let incoming = engine
        .solve_dc_operating_point(&deck, &mut circuit, &mut matrix)
        .unwrap();
    for (index, stamp) in circuit.capacitors.stamps.iter().enumerate() {
        let v = Engine::differential_voltage(&incoming, stamp.pp.row, stamp.nn.row);
        circuit.capacitors.v_prev[index] = v;
        circuit.capacitors.v_prev_prev[index] = v;
        circuit.capacitors.v_prev_prev_prev[index] = v;
    }
    let mut history =
        Engine::initialize_bjt_history(&circuit, &incoming, ReactiveHistorySeed::SolvedBias)
            .unwrap();
    Engine::initialize_bjt_excess_phase(&circuit, &mut history).unwrap();
    (engine, circuit, matrix, incoming, history)
}

fn accept(
    engine: &Engine,
    circuit: &mut crate::CircuitData,
    matrix: &mut crate::solver::StaticMatrix,
    history: &mut BjtTransientHistory,
    point: &PreparedPhysicalEvent,
    solution: &mut [Value],
) -> Result<(crate::circuit::ModelDiscontinuity, Option<Vec<Value>>), SimulationError> {
    let coefficients = CompanionCoefficients::backward_euler();
    engine.accept_transient_models(
        &NoAbort,
        circuit,
        matrix,
        solution,
        point.time,
        point.dt,
        &coefficients,
        false,
        true,
        0.0,
        false,
        false,
        Some(acceptance::NativeHistoryAcceptance {
            histories: TransientDeviceHistories {
                bjt: history,
                jfet: &mut Default::default(),
                diode: &mut Default::default(),
                mosfet: &mut Default::default(),
                vdmos: &mut Default::default(),
                b3soi: &mut Default::default(),
                bsim3: &mut Default::default(),
                bsim4: &mut Default::default(),
            },
            bsim4_trnqs_coeff: &coefficients,
            snapshots: AcceptedReactiveSnapshots {
                physical_event: Some(point),
                xyce_one_step_order2: false,
                vbic_snapshots: None,
                capacitor_accepted_states: None,
                mosfet_caps: None,
                bsim4_charges: None,
                network_load: None,
                suppress_gate_charge_history: false,
                tline_dc_refs: &[],
                coupled_tline_refs: &[],
            },
            scheduling: ReactiveBreakpointScheduling {
                breakpoints: &mut BreakpointManager::new(),
                tstop: 2.0,
                voltage_reltol: 1e-11,
                current_abstol: 1e-13,
            },
            sink: DynamicBreakpointSink {
                pending_dynamic_breakpoints: &mut Vec::new(),
            },
        }),
    )
}

#[test]
fn physical_event_acceptance_keeps_finite_rlc_currents_separate_from_impulse() {
    let (engine, mut circuit, mut matrix, incoming, mut history) = fixture(
        "RLC physical acceptance\nV1 s 0 PWL(0 0 1 0 1 2 2 4)\nR1 s n 4\nL1 n 0 .5\nC1 s 0 3u\nI1 0 s PWL(0 0 1 0 1 .01 2 .02)\n.end\n",
    );
    let original_cap = circuit.capacitors.i_prev.clone();
    let point = engine
        .prepare_physical_event(
            &circuit,
            &history,
            PhysicalEventStep {
                diode_history: &EMPTY_DIODES,
                integration_coefficients: None,
                incoming: &incoming,
                time: 1.0,
                dt: 1e-3,
                causes: PhysicalEventCauses::PeriodBoundary,
            },
            &options(),
            1e-20,
            &NoAbort,
        )
        .unwrap();
    close(point.state.source_impulses[0], -6e-6, 1e-18);
    assert_eq!(circuit.capacitors.i_prev, original_cap);
    let mut solution = point.state().solution.clone();
    let (discontinuity, static_history) = accept(
        &engine,
        &mut circuit,
        &mut matrix,
        &mut history,
        &point,
        &mut solution,
    )
    .unwrap();
    assert_eq!(discontinuity, crate::circuit::ModelDiscontinuity::Step);
    assert!(static_history.is_some());
    close(circuit.capacitors.v_prev[0], 2.0, 1e-12);
    close(circuit.capacitors.i_prev[0], 6e-6, 1e-16);
    assert!((circuit.capacitors.i_prev[0] - 6e-6 / point.dt).abs() > 1e-3);
    close(circuit.inductors.i_prev[0], 0.0, 1e-14);
    close(circuit.inductors.v_prev[0], 2.0, 1e-12);
    let source = circuit.num_nodes() + circuit.voltage_sources.branch_indices[0] - 1;
    close(solution[source], 0.01 - 6e-6, 1e-14);
    assert_eq!(
        point.impulses().collect::<Vec<_>>(),
        vec![(source, point.state().source_impulses[0])]
    );
    close(static_history.unwrap()[source], 0.0, 1e-12);
}

#[test]
fn physical_event_acceptance_binds_zero_resistor_and_voltage_source_impulses() {
    let (engine, mut circuit, mut matrix, incoming, mut history) = fixture(
        "series impulse ownership\nV1 a 0 PWL(0 0 1 0 1 2 2 4)\nR0 a b 0\nC1 b 0 3u\n.end\n",
    );
    let point = engine
        .prepare_physical_event(
            &circuit,
            &history,
            PhysicalEventStep {
                diode_history: &EMPTY_DIODES,
                integration_coefficients: None,
                incoming: &incoming,
                time: 1.0,
                dt: 1.0,
                causes: PhysicalEventCauses::PeriodBoundary,
            },
            &options(),
            1e-20,
            &NoAbort,
        )
        .unwrap();
    let v = circuit.num_nodes() + circuit.voltage_sources.branch_indices[0] - 1;
    let r = circuit.num_nodes() + circuit.resistor_branches.branch_indices[0] - 1;
    let impulses = point
        .impulses()
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(impulses.len(), 2);
    close(impulses[&v], -6e-6, 1e-18);
    close(impulses[&r], 6e-6, 1e-18);
    let mut solution = point.state().solution.clone();
    accept(
        &engine,
        &mut circuit,
        &mut matrix,
        &mut history,
        &point,
        &mut solution,
    )
    .unwrap();
    close(solution[r], 6e-6, 1e-16);
    close(solution[v], -6e-6, 1e-16);
    close(circuit.capacitors.i_prev[0], 6e-6, 1e-16);
}

#[test]
fn physical_event_acceptance_keeps_native_gp_charge_rates_and_total_lead_currents() {
    for (kind, polarity) in [("NPN", 1.0), ("PNP", -1.0)] {
        for rb in ["", "RB=100 RBM=20 IRB=1e-5", "RB=100 RBM=100"] {
            let (engine, mut circuit, mut matrix, incoming, mut history) = fixture(&format!(
                "GP physical acceptance\nVc c 0 {}\nVb b 0 DC {} PWL(0 {} 1 {} 1 {})\nVe e 0 0\nQ1 c b e qm\n.model qm {kind}(IS=1e-16 BF=100 BR=2 VAF=20 VAR=10 TF=1n PTF=30 CJE=1p CJC=.2p XCJC=.4 {rb})\n.end\n",
                2.0 * polarity,
                0.6 * polarity,
                0.6 * polarity,
                0.6 * polarity,
                0.64 * polarity
            ));
            let before = history.clone();
            let point = engine
                .prepare_physical_event(
                    &circuit,
                    &history,
                    PhysicalEventStep {
                        diode_history: &EMPTY_DIODES,
                        integration_coefficients: None,
                        incoming: &incoming,
                        time: 1.0,
                        dt: 1.0,
                        causes: PhysicalEventCauses::PeriodBoundary,
                    },
                    &options(),
                    1e-20,
                    &NoAbort,
                )
                .unwrap();
            assert_eq!(history, before);
            let expected_currents = point.bjt.values[0].currents;
            let expected_charges = point.bjt.values[0].charges;
            let mut solution = point.state.solution.clone();
            let (discontinuity, _) = accept(
                &engine,
                &mut circuit,
                &mut matrix,
                &mut history,
                &point,
                &mut solution,
            )
            .unwrap();
            assert_eq!(discontinuity, crate::circuit::ModelDiscontinuity::Step);
            assert_eq!(history.charge_q_prev[0], expected_charges);
            assert_eq!(history.charge_cq_prev[0], expected_currents);
            let terminal = history.accepted_terminal_currents[0].unwrap();
            for (index, name) in ["Vc", "Vb", "Ve"].iter().enumerate() {
                let source = circuit
                    .voltage_sources
                    .names
                    .iter()
                    .position(|source| source.eq_ignore_ascii_case(name))
                    .unwrap();
                let branch =
                    circuit.num_nodes() + circuit.voltage_sources.branch_indices[source] - 1;
                close(terminal[index], -solution[branch], 1e-11);
            }
            // Settled before the event, the network still holds the forward
            // current of 0.6 V; the event moved only what it is fed.
            let network = history.excess_phase[0].unwrap();
            let steady = before.excess_phase[0].unwrap().input;
            assert_eq!((network.time, network.states), (1.0, [steady; 2]));
            let rise = polarity * (network.input - steady);
            if rb.is_empty() {
                assert!(rise > 0.0);
            } else {
                // No charge crosses a base resistance within an event, so
                // the junction and its current stay. The event solves
                // voltages to 1e-11 V + 1e-11 of 0.6 V, 6e-10 of kT/q.
                assert!(rise.abs() <= 1e-9 * steady.abs(), "{kind} {rb}: {rise:e}");
            }
        }
    }
}

#[test]
fn physical_event_acceptance_rejects_incomplete_winding_history_before_rotation() {
    for damaged in 0..4 {
        let (engine, mut circuit, mut matrix, incoming, mut history) = fixture(
            "atomic winding event\nVc c 0 2\nVb b 0 DC .6 PWL(0 .6 1 .6 1 .64)\nQ1 c b 0 qm\nC1 b 0 1p\nR1 c l 10\nL1 l 0 .1\n.model qm NPN(IS=1e-16 TF=1n PTF=30 CJE=1p CJC=.2p)\n.end\n",
        );
        let point = engine
            .prepare_physical_event(
                &circuit,
                &history,
                PhysicalEventStep {
                    diode_history: &EMPTY_DIODES,
                    integration_coefficients: None,
                    incoming: &incoming,
                    time: 1.0,
                    dt: 1.0,
                    causes: PhysicalEventCauses::PeriodBoundary,
                },
                &options(),
                1e-20,
                &NoAbort,
            )
            .unwrap();
        match damaged {
            0 => circuit.inductors.i_prev.clear(),
            1 => circuit.inductors.i_prev_prev.clear(),
            2 => circuit.inductors.i_prev_prev_prev.clear(),
            3 => circuit.inductors.v_prev.clear(),
            _ => unreachable!(),
        }
        let mut solution = point.state.solution.clone();
        let before = format!(
            "{solution:?}{history:?}{:?}{:?}",
            circuit.capacitors, circuit.inductors
        );
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            accept(
                &engine,
                &mut circuit,
                &mut matrix,
                &mut history,
                &point,
                &mut solution,
            )
        }));
        assert!(
            outcome.is_ok(),
            "history {damaged} must be rejected without a panic"
        );
        assert!(
            outcome.unwrap().is_err(),
            "history {damaged} must be rejected"
        );
        assert_eq!(
            before,
            format!(
                "{solution:?}{history:?}{:?}{:?}",
                circuit.capacitors, circuit.inductors
            )
        );
    }
}

#[test]
fn physical_event_acceptance_rejects_a_stale_state_or_network_without_history_rotation() {
    let (engine, mut circuit, mut matrix, incoming, mut history) = fixture(
        "stale physical event\nVc c 0 2\nVb b 0 DC .6 PWL(0 .6 1 .6 1 .64)\nQ1 c b 0 qm\nC1 b 0 1p\n.model qm NPN(IS=1e-16 TF=1n PTF=30 CJE=1p CJC=.2p)\n.end\n",
    );
    let point = engine
        .prepare_physical_event(
            &circuit,
            &history,
            PhysicalEventStep {
                diode_history: &EMPTY_DIODES,
                integration_coefficients: None,
                incoming: &incoming,
                time: 1.0,
                dt: 1.0,
                causes: PhysicalEventCauses::PeriodBoundary,
            },
            &options(),
            1e-20,
            &NoAbort,
        )
        .unwrap();
    let mut solution = point.state.solution.clone();
    solution[0] += 0.01;
    let before = history.clone();
    let cap_before = circuit.capacitors.i_prev.clone();
    assert!(
        accept(
            &engine,
            &mut circuit,
            &mut matrix,
            &mut history,
            &point,
            &mut solution
        )
        .is_err()
    );
    assert_eq!(history, before);
    assert_eq!(circuit.capacitors.i_prev, cap_before);
    let network = history.excess_phase[0].unwrap();
    history.excess_phase[0] = Some(network.advanced(0.5, network.input).unwrap());
    let advanced = history.clone();
    solution.clone_from(&point.state.solution);
    assert!(
        accept(
            &engine,
            &mut circuit,
            &mut matrix,
            &mut history,
            &point,
            &mut solution
        )
        .is_err()
    );
    assert_eq!(history, advanced);
    assert_eq!(circuit.capacitors.i_prev, cap_before);
}

mod causal;
mod startup;

#[test]
fn linear_descriptor_observations_prepare_atomically_and_refuse_replay() {
    use crate::abort_signal::CountingAbort;
    let text = "atomic linear event\nV1 in 0 PWL(0 0 1n 0 1n 1 2n 1)\nC1 in 0 2p\nH1 out 0 V1 3\nC2 out 0 5p\nR2 out 0 10\n.options GMIN=0\n.save all\n.end\n";
    let deck = Netlist::parse(text).unwrap();
    let (engine, circuit, _, incoming, history) = fixture(text);
    let point = engine
        .prepare_physical_event(
            &circuit,
            &history,
            PhysicalEventStep {
                diode_history: &EMPTY_DIODES,
                integration_coefficients: None,
                incoming: &incoming,
                time: 1e-9,
                dt: 1e-12,
                causes: PhysicalEventCauses::PeriodBoundary,
            },
            &options(),
            1e-20,
            &NoAbort,
        )
        .unwrap();
    let mut result = engine.run_tran(&deck, 0.5e-9, 1e-11).unwrap();
    result.current_impulses = None;
    result.voltage_impulses = None;
    let derived = Engine::derived_transient_branch_currents(
        &deck,
        &circuit,
        &circuit.branch_names_sorted(),
        &Default::default(),
    );
    let last = result.time.last().copied().unwrap_or(f64::INFINITY);
    let (plan, _) = crate::engine::transient::impulses::initialize(
        &mut result,
        last,
        &circuit,
        &derived,
        &options(),
        1e-20,
        0,
        &NoAbort,
    )
    .unwrap();
    let before = (
        result.current_impulses.clone(),
        result.voltage_impulses.clone(),
    );
    let census = CountingAbort::new(usize::MAX);
    drop(
        plan.prepare(&mut result, last, &point, 0, &options().limits, &census)
            .unwrap(),
    );
    for poll in 0..census.count() {
        let abort = CountingAbort::new(poll);
        assert!(matches!(
            plan.prepare(&mut result, last, &point, 0, &options().limits, &abort),
            Err(SimulationError::Aborted)
        ));
        assert_eq!(abort.polls_after_abort(), 0);
        assert_eq!(
            (&result.current_impulses, &result.voltage_impulses),
            (&before.0, &before.1)
        );
    }
    let tight =
        crate::resource::ResourceLimits::default().with(|limits| limits.max_result_values = 1);
    assert!(matches!(
        plan.prepare(&mut result, last, &point, 0, &tight, &NoAbort),
        Err(SimulationError::ResourceLimit(_))
    ));
    assert_eq!(
        (&result.current_impulses, &result.voltage_impulses),
        (&before.0, &before.1)
    );
    assert!(
        plan.prepare(&mut result, last, &point, 0, &options().limits, &NoAbort)
            .unwrap()
            .commit()
            > 0
    );
    let committed = (
        result.current_impulses.clone(),
        result.voltage_impulses.clone(),
    );
    assert!(
        plan.prepare(&mut result, last, &point, 0, &options().limits, &NoAbort)
            .is_err()
    );
    assert_eq!(
        (&result.current_impulses, &result.voltage_impulses),
        (&committed.0, &committed.1)
    );
}
