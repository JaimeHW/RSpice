use super::*;
use crate::abort_signal::CountingAbort;
use rspice_veriloga_runtime::transport_delay::{DelayBuffer, DelayConfiguration};

fn next(
    circuit: &crate::CircuitData,
    history: &BjtTransientHistory,
    time: Value,
    stop: Value,
    abort: &dyn AbortSignal,
) -> Result<Option<PhaseArrival>, SimulationError> {
    super::next(
        circuit,
        history,
        time,
        time,
        stop,
        IntegrationMethod::TrapGear,
        abort,
    )
}

fn fixture() -> (crate::CircuitData, BjtTransientHistory) {
    let deck = Netlist::parse(
        "phase arrival ownership\n\
         Qslow c b 0 slow\nQcorner c b 0 fast\nQjump c b 0 fast\nQordinary c b 0 ordinary\n\
         Rc c 0 1k\nRb b 0 1k\n\
         .model slow NPN(TF=2 PTF=180)\n.model fast NPN(TF=1 PTF=180)\n\
         .model ordinary NPN\n.end\n",
    )
    .unwrap();
    let engine = Engine::default();
    let circuit = engine.build_circuit(&deck).unwrap();
    let solution = vec![0.0; circuit.matrix_size()];
    let mut history =
        Engine::initialize_bjt_history(&circuit, &solution, ReactiveHistorySeed::SolvedBias)
            .unwrap();
    Engine::initialize_bjt_phase_history(&circuit, &mut history).unwrap();
    for (index, phase) in history.phase.iter_mut().enumerate() {
        if let Some(phase) = phase {
            let delay = circuit.bjts.devices[index].legacy_excess_phase_delay();
            *phase = DelayBuffer::new(0);
            let left = if index == 1 { 2.0 } else { 1.0 };
            phase
                .accept_discontinuity(0.0, left, 2.0, delay, None)
                .unwrap();
        }
    }
    advance(&circuit, &mut history, 0.5);
    (circuit, history)
}

fn advance(circuit: &crate::CircuitData, history: &mut BjtTransientHistory, time: Value) {
    for (bjt, phase) in circuit.bjts.devices.iter().zip(&mut history.phase) {
        if let Some(phase) = phase {
            phase
                .accept_sample(time, 2.0, bjt.legacy_excess_phase_delay(), None)
                .unwrap();
        }
    }
}

#[test]
fn gp_phase_arrival_cutoff_preserves_later_rough_causes_and_read_only_history() {
    use rspice_veriloga_runtime::transport_delay::DelayEvent;
    let (circuit, mut history) = fixture();
    for (model, slot) in circuit.bjts.devices.iter().zip(&mut history.phase) {
        let Some(phase) = slot else { continue };
        let delay = model.legacy_excess_phase_delay();
        *phase = DelayBuffer::new(0);
        for (time, order) in [
            (0.0, DelayEventOrder::AtLeast(3)),
            (0.125, DelayEventOrder::AtLeast(8)),
            (0.25, DelayEventOrder::AtLeast(2)),
            (0.375, DelayEventOrder::Unknown),
        ] {
            phase
                .accept_event(
                    time,
                    DelayEvent {
                        left: 2.0,
                        right: 2.0,
                        order,
                    },
                    delay,
                    None,
                )
                .unwrap();
        }
        phase.accept_sample(0.5, 2.0, delay, None).unwrap();
    }
    let before = history.clone();
    let phase = history.phase[1].as_ref().unwrap();
    let smooth = phase.next_event_after(0.5).unwrap().unwrap();
    let rough = phase
        .next_event_after(smooth.time + 0.125)
        .unwrap()
        .unwrap();
    assert_eq!(smooth.order, DelayEventOrder::AtLeast(3));
    assert_eq!(rough.order, DelayEventOrder::AtLeast(2));
    for method in [
        IntegrationMethod::BackwardEuler,
        IntegrationMethod::Trapezoidal,
        IntegrationMethod::Gear2,
        IntegrationMethod::TrapGear,
    ] {
        assert_eq!(
            super::next(&circuit, &history, 0.5, 0.5, smooth.time, method, &NoAbort).unwrap(),
            None
        );
        let next = super::next(&circuit, &history, 0.5, 0.5, rough.time, method, &NoAbort)
            .unwrap()
            .unwrap();
        assert_eq!(next.time, rough.time);
        assert_eq!(next.order, DelayEventOrder::AtLeast(2));
    }
    let mut causes = Vec::new();
    visit_landed(
        &circuit,
        &history,
        0.5,
        rough.time,
        rough.time,
        &NoAbort,
        |arrival| {
            causes.push(arrival);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(causes.len(), 2);
    assert!(causes.iter().all(|cause| cause.time == rough.time));
    let abort = CountingAbort::new(1);
    assert!(matches!(
        next(&circuit, &history, 0.5, 20.0, &abort),
        Err(SimulationError::Aborted)
    ));
    assert_eq!(history, before);
    for phase in history.phase.iter_mut().flatten() {
        *phase = DelayBuffer::from_checkpoint(phase.checkpoint()).unwrap();
    }
    assert_eq!(history, before);
    advance(&circuit, &mut history, rough.time);
    assert_eq!(
        next(&circuit, &history, rough.time, 20.0, &NoAbort)
            .unwrap()
            .unwrap()
            .order,
        DelayEventOrder::Unknown
    );
}

#[test]
fn gp_phase_arrival_merges_event_orders_across_devices_and_checkpoint_restore() {
    use rspice_veriloga_runtime::transport_delay::DelayEvent;
    let (circuit, mut history) = fixture();
    for (index, order) in [(1, 3), (2, 1)] {
        let delay = circuit.bjts.devices[index].legacy_excess_phase_delay();
        let mut phase = DelayBuffer::new(0);
        phase
            .accept_event(
                0.0,
                DelayEvent {
                    left: 2.0,
                    right: 2.0,
                    order: DelayEventOrder::AtLeast(order),
                },
                delay,
                None,
            )
            .unwrap();
        phase.accept_sample(0.5, 2.0, delay, None).unwrap();
        history.phase[index] = Some(phase);
    }
    let before = history.clone();
    let event = next(&circuit, &history, 0.5, 20.0, &NoAbort)
        .unwrap()
        .unwrap();
    assert_eq!(
        event.time,
        circuit.bjts.devices[1].legacy_excess_phase_delay()
    );
    assert_eq!(event.device_index, 2);
    assert_eq!(event.order, DelayEventOrder::AtLeast(1));
    assert_eq!(history, before);
    for phase in history.phase.iter_mut().flatten() {
        *phase = DelayBuffer::from_checkpoint(phase.checkpoint()).unwrap();
    }
    assert_eq!(
        next(&circuit, &history, 0.5, 20.0, &NoAbort).unwrap(),
        Some(event)
    );
    let mut legacy = history.phase[2].as_ref().unwrap().checkpoint();
    legacy.event_orders.clear();
    history.phase[2] = Some(DelayBuffer::from_checkpoint(legacy).unwrap());
    assert_eq!(
        next(&circuit, &history, 0.5, 20.0, &NoAbort)
            .unwrap()
            .unwrap()
            .order,
        DelayEventOrder::Unknown
    );
}

#[test]
fn gp_phase_arrival_owns_earliest_corner_jump_ties_and_checkpoint_replay() {
    let (circuit, mut history) = fixture();
    let fast = circuit.bjts.devices[1].legacy_excess_phase_delay();
    let slow = circuit.bjts.devices[0].legacy_excess_phase_delay();
    let expected = Some(PhaseArrival {
        order: DelayEventOrder::Unknown,
        time: fast,
        device_index: 1,
    });
    let before = history.clone();
    for _rejected_trial in 0..3 {
        assert_eq!(
            next(&circuit, &history, 0.5, 20.0, &NoAbort).unwrap(),
            expected
        );
        assert_eq!(
            next(&circuit, &history, 0.5, fast.next_down(), &NoAbort).unwrap(),
            None
        );
        assert_eq!(
            next(&circuit, &history, 0.5, fast, &NoAbort).unwrap(),
            expected
        );
    }
    assert_eq!(history, before);
    for phase in history.phase.iter_mut().flatten() {
        *phase = DelayBuffer::from_checkpoint(phase.checkpoint()).unwrap();
    }
    assert_eq!(
        next(&circuit, &history, 0.5, 20.0, &NoAbort).unwrap(),
        expected
    );
    advance(&circuit, &mut history, fast);
    assert_eq!(
        next(&circuit, &history, fast, 20.0, &NoAbort).unwrap(),
        Some(PhaseArrival {
            order: DelayEventOrder::Unknown,
            time: slow,
            device_index: 0
        })
    );
    advance(&circuit, &mut history, slow);
    assert_eq!(
        next(&circuit, &history, slow, 20.0, &NoAbort).unwrap(),
        None
    );
    // Smooth accepted knots, even many delay widths apart, create no event.
    advance(&circuit, &mut history, 100.0);
    assert_eq!(
        next(&circuit, &history, 100.0, 1000.0, &NoAbort).unwrap(),
        None
    );
}

#[test]
fn gp_phase_arrival_refuses_misaligned_missing_and_mismatched_memory() {
    let (circuit, history) = fixture();
    for (time, stop) in [
        (Value::NAN, 1.0),
        (-1.0, 1.0),
        (0.5, Value::INFINITY),
        (0.5, 0.4),
    ] {
        assert!(next(&circuit, &history, time, stop, &NoAbort).is_err());
    }
    assert!(
        next(&circuit, &history, 0.5_f64.next_up(), 20.0, &NoAbort)
            .unwrap_err()
            .to_string()
            .contains(&circuit.bjts.devices[0].name)
    );
    let mut bad = history.clone();
    bad.phase.pop();
    assert!(
        next(&circuit, &bad, 0.5, 20.0, &NoAbort)
            .unwrap_err()
            .to_string()
            .contains("population")
    );
    let mut bad = history.clone();
    bad.phase[0] = None;
    assert!(
        next(&circuit, &bad, 0.5, 20.0, &NoAbort)
            .unwrap_err()
            .to_string()
            .contains("missing")
    );
    let mut bad = history.clone();
    let mut checkpoint = bad.phase[0].as_ref().unwrap().checkpoint();
    checkpoint.configuration = Some(DelayConfiguration::Fixed {
        delay: circuit.bjts.devices[0]
            .legacy_excess_phase_delay()
            .next_up(),
    });
    bad.phase[0] = Some(DelayBuffer::from_checkpoint(checkpoint).unwrap());
    assert!(
        next(&circuit, &bad, 0.5, 20.0, &NoAbort)
            .unwrap_err()
            .to_string()
            .contains("different nominal")
    );
    let mut bad = history.clone();
    bad.phase[3] = bad.phase[0].clone();
    assert!(
        next(&circuit, &bad, 0.5, 20.0, &NoAbort)
            .unwrap_err()
            .to_string()
            .contains(&circuit.bjts.devices[3].name)
    );
    let mut bad = history.clone();
    let delay = circuit.bjts.devices[0].legacy_excess_phase_delay();
    bad.phase[0]
        .as_mut()
        .unwrap()
        .eval_with_coefficients(1.0, 3.0, delay, None)
        .unwrap();
    assert!(
        next(&circuit, &bad, 0.5, 20.0, &NoAbort)
            .unwrap_err()
            .to_string()
            .contains("in-flight")
    );
    assert_eq!(history, fixture().1);
}

#[test]
fn gp_phase_arrival_cancellation_is_bounded_and_does_not_consume_events() {
    let (mut circuit, mut history) = fixture();
    let device = circuit.bjts.devices[0].clone();
    let phase = history.phase[0].clone();
    circuit.bjts.devices = vec![device; 512];
    history.phase = vec![phase; 512];
    let before = history.clone();
    for threshold in [0, 1, 2] {
        let abort = CountingAbort::new(threshold);
        assert!(matches!(
            next(&circuit, &history, 0.5, 20.0, &abort),
            Err(SimulationError::Aborted)
        ));
        assert_eq!(abort.count(), threshold + 1);
        assert_eq!(abort.polls_after_abort(), 0);
    }
    assert_eq!(history, before);
}

#[test]
fn gp_phase_arrival_preserves_sub_ulp_delays_and_exact_equation_clocks() {
    let deck = Netlist::parse(
        "tiny phase\nQ1 c b 0 m\nRc c 0 1k\nRb b 0 1k\n.model m NPN(TF=1e-20 PTF=180)\n.end\n",
    )
    .unwrap();
    let engine = Engine::default();
    let circuit = engine.build_circuit(&deck).unwrap();
    let mut history = Engine::initialize_bjt_history(
        &circuit,
        &vec![0.0; circuit.matrix_size()],
        ReactiveHistorySeed::SolvedBias,
    )
    .unwrap();
    Engine::initialize_bjt_phase_history(&circuit, &mut history).unwrap();
    let delay = circuit.bjts.devices[0].legacy_excess_phase_delay();
    assert!(delay > 0.0 && delay < Value::EPSILON);
    history.phase[0]
        .as_mut()
        .unwrap()
        .accept_discontinuity(1.0, 1.0, 2.0, delay, None)
        .unwrap();
    let arrival = next(&circuit, &history, 1.0, 2.0, &NoAbort)
        .unwrap()
        .unwrap();
    assert_eq!(arrival.time.to_bits(), 1.0_f64.next_up().to_bits());
    // At a large absolute clock, addition can reach the event even though
    // the integration width is less than its subtracted clock gap.
    let arrival = 1e12_f64.next_up();
    let width = (arrival - 1e12) * 0.75;
    assert_eq!(1e12 + width, arrival);
    let clock = canonical_transient_step_time_with_device_event(1e12, width, 2e12, Some(arrival));
    validate_clock(true, clock, arrival).unwrap();
    assert!(validate_clock(true, clock, clock.next_up()).is_err());
    validate_clock(false, clock, clock.next_up()).unwrap();
}

#[test]
fn gp_phase_arrival_preserves_an_exact_target_when_addition_misses_it() {
    // The fixed binary64 oracle misses the endpoint by one ULP without
    // retaining the absolute target independently from its integration width.
    let accepted = Value::from_bits(0x3e02_db21_7f74_4098);
    let target = Value::from_bits(0x3e42_ffcc_ca47_13bf);
    assert_ne!(accepted + (target - accepted), target);
    let width = target - accepted;
    let clock = canonical_transient_step_time_with_device_event(accepted, width, 2.0, Some(target));
    assert_eq!(clock.to_bits(), target.to_bits());
    validate_clock(true, clock, target).unwrap();
}

#[test]
fn gp_phase_arrival_groups_only_one_representable_clock_interval() {
    let deck = Netlist::parse(
        "grouped phase\nQ1 c b 0 m\nRc c 0 1k\nRb b 0 1k\n.model m NPN(TF=1e12 PTF=180)\n.end\n",
    )
    .unwrap();
    let engine = Engine::default();
    let circuit = engine.build_circuit(&deck).unwrap();
    let mut history = Engine::initialize_bjt_history(
        &circuit,
        &vec![0.0; circuit.matrix_size()],
        ReactiveHistorySeed::SolvedBias,
    )
    .unwrap();
    Engine::initialize_bjt_phase_history(&circuit, &mut history).unwrap();
    let delay = circuit.bjts.devices[0].legacy_excess_phase_delay();
    for (time, order) in [
        (1.0_f64.next_up(), DelayEventOrder::AtLeast(3)),
        (1.0_f64.next_up().next_up(), DelayEventOrder::Unknown),
    ] {
        history.phase[0]
            .as_mut()
            .unwrap()
            .accept_event(
                time,
                rspice_veriloga_runtime::transport_delay::DelayEvent {
                    left: 2.0,
                    right: 2.0,
                    order,
                },
                delay,
                None,
            )
            .unwrap();
    }
    advance(&circuit, &mut history, 2.0);
    let arrival = next(&circuit, &history, 2.0, 2.0 * delay, &NoAbort)
        .unwrap()
        .unwrap();
    assert_eq!(arrival.time, (delay + 1.0).next_up());
    assert_eq!(arrival.order, DelayEventOrder::Unknown);
    advance(&circuit, &mut history, arrival.time);
    assert_eq!(
        history.phase[0]
            .as_ref()
            .unwrap()
            .accepted_left_limits()
            .len(),
        2
    );
    assert_eq!(
        next(&circuit, &history, arrival.time, 2.0 * delay, &NoAbort).unwrap(),
        None
    );
}

/// A landing that also serves a later clock of its run lies past the device's
/// own arrival. The incoming side is still the one before that arrival: the
/// value before a jump, the slope before a corner. A continuous arrival keeps
/// the landing's own value, and so does a landing on the arrival itself.
#[test]
fn gp_phase_arrival_before_its_landing_keeps_its_incoming_side() {
    use rspice_veriloga_runtime::transport_delay::{DelayEvent, DelayTimeSide};
    let delay = 1.0;
    // The input rises at 2 per second to 1.0 at t = 0.5 and at 6 after it.
    let history = |right: Value, order| {
        let mut history = DelayBuffer::new(0);
        history.accept_sample(0.0, 0.0, delay, None).unwrap();
        history
            .accept_event(
                0.5,
                DelayEvent {
                    left: 1.0,
                    right,
                    order,
                },
                delay,
                None,
            )
            .unwrap();
        history
            .accept_sample(1.0, right + 3.0, delay, None)
            .unwrap();
        history
    };
    let arrival: Value = 1.5;
    let landing = arrival + 4.0 * Value::EPSILON;
    let read = |history: &DelayBuffer, from| {
        let clocks = incoming_clocks(history, from, landing).unwrap();
        let value = history
            .difference_before_arrival(clocks.value, 0.0, delay, None)
            .unwrap()
            .output;
        let slope = history
            .fixed_trajectory_slope(clocks.slope, 9.0, delay, DelayTimeSide::Incoming)
            .unwrap();
        (clocks, value, slope)
    };
    for order in [DelayEventOrder::AtLeast(0), DelayEventOrder::Unknown] {
        let (clocks, value, slope) = read(&history(3.0, order), arrival);
        assert_eq!((clocks.value, clocks.slope), (arrival, arrival));
        assert_eq!((value, slope), (1.0, 2.0), "the value before the jump");
    }
    let corner = history(1.0, DelayEventOrder::AtLeast(1));
    let (clocks, value, slope) = read(&corner, arrival);
    assert_eq!((clocks.value, clocks.slope), (landing, arrival));
    assert_eq!(slope, 2.0, "the slope before the corner");
    let outgoing = corner
        .difference_at_discontinuity(landing, 9.0, 0.0, delay, None)
        .unwrap()
        .output;
    assert_eq!(value, outgoing, "a corner has one value on both sides");
    // An arrival before the run was processed at its own landing.
    let (clocks, ..) = read(&corner, arrival.next_up());
    assert_eq!((clocks.value, clocks.slope), (landing, landing));
    let own = incoming_clocks(&corner, arrival, arrival).unwrap();
    assert_eq!((own.value, own.slope), (arrival, arrival));
}
