//! A transient checkpointed inside its window resumes onto the steps the uninterrupted run takes.
//!
//! The run keeps its own window and the integrator as it stood at the stop, including its
//! next proposal, order and histories. This mirrors ngspice's `resume` (dctran.c, CKTdelta,
//! CKTorder and the state vectors). Exercise both existing source corners and points the
//! adaptive controller reaches on its own.

use rspice_core::NoAbort;
use rspice_core::engine::{Engine, TransientResult, TransientStartupMode};
use rspice_core::netlist::Netlist;
use rspice_core::result_sink::VecSink;

/// An RC whose source has a second corner 20 ns after the one at the checkpoint, inside the
/// restart step the first one would take, and a diode rectifier and a CMOS inverter beside a
/// marker source whose corner is the checkpoint's time.
const DECKS: &[(&str, &str, f64, f64, f64)] = &[
    (
        "rc_close",
        "rc with a corner just after the checkpoint\nv1 in 0 pwl(0 0 10u 1 10.02u 0.5 20u 0)\n\
         r1 in out 1k\nc1 out 0 1n\n.tran 10n 20u 0 100n\n.end\n",
        10.0e-6,
        20.0e-6,
        100.0e-9,
    ),
    (
        "pwl_comparison",
        "repeating differential pulse\nvp p 0 pwl(0 0 1m 1.2 2m 0) r=0\n\
         vn n 0 pwl(0 0 1m .2 2m 0) r=0\n\
         b1 0 out i=if(v(p,n)>0.5001,if(v(p,n)<0.5005,1,0),0)\n\
         c1 out 0 1u\nr1 out 0 1meg\n.tran 10u 3m\n.end\n",
        2.0e-3,
        3.0e-3,
        10.0e-6,
    ),
    (
        "pulse_comparison",
        "pulse ramp comparison\nvp p 0 pulse(0 1 0 1m 1m 1m 4m)\n\
         b1 0 out i=if(v(p)>0.5001,if(v(p)<0.5005,1,0),0)\n\
         c1 out 0 1u\nr1 out 0 1meg\n.tran 10u 3m\n.end\n",
        2.0e-3,
        3.0e-3,
        10.0e-6,
    ),
    (
        "diode",
        "diode rectifier\nv1 in 0 sin(0 5 1k)\nd1 in out dmod\nr1 out 0 1k\nc1 out 0 10u\n\
         vb b 0 pwl(0 0 0.37m 1 2m 1)\nrb b 0 1k\n.model dmod d(is=1e-14 cjo=2p)\n\
         .tran 10u 2m 0 10u\n.end\n",
        0.37e-3,
        2.0e-3,
        10.0e-6,
    ),
    (
        "inverter",
        "cmos inverter\nvdd vdd 0 3.3\nvin in 0 pulse(0 3.3 0.1m 10u 10u 0.2m 0.5m)\n\
         m1 out in vdd vdd pmod w=20u l=1u\nm2 out in 0 0 nmod w=10u l=1u\ncl out 0 1p\n\
         vb m 0 pwl(0 0 0.37m 1 2m 1)\nrm m 0 1k\n\
         .model nmod nmos(level=1 vto=0.7 kp=100u)\n.model pmod pmos(level=1 vto=-0.7 kp=50u)\n\
         .tran 10u 2m 0 10u\n.end\n",
        0.37e-3,
        2.0e-3,
        10.0e-6,
    ),
];

/// The accepted times and the node voltages, to the bit.
fn bits(result: &TransientResult) -> Vec<Vec<u64>> {
    std::iter::once(&result.time)
        .chain(result.voltages.iter().filter(|column| !column.is_empty()))
        .map(|column| column.iter().map(|value| value.to_bits()).collect())
        .collect()
}

/// The first segment's rows, then the resumed segment's after its first, which repeats the
/// checkpoint's row.
fn joined(first: &TransientResult, resumed: &TransientResult) -> Vec<Vec<u64>> {
    assert_eq!(
        resumed.time.first().map(|time| time.to_bits()),
        first.time.last().map(|time| time.to_bits()),
        "the resumed run starts at the checkpoint's row"
    );
    bits(first)
        .into_iter()
        .zip(bits(resumed))
        .map(|(mut head, tail)| {
            head.extend_from_slice(&tail[1..]);
            head
        })
        .collect()
}

/// A run interrupted inside its window by its checkpoint, and resumed to its stop.
#[test]
fn a_run_checkpointed_inside_its_window_resumes_onto_the_uninterrupted_steps() {
    let engine = Engine::default();
    for &(label, deck, checkpoint_at, tstop, max_step) in DECKS {
        let netlist = Netlist::parse(deck).unwrap_or_else(|error| panic!("{label}: {error}"));
        let whole = engine
            .run_tran_with_startup_mode_and_abort(
                &netlist,
                tstop,
                max_step,
                TransientStartupMode::OperatingPoint,
                &NoAbort,
            )
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        let (first, end) = engine
            .run_tran_checkpointed_at_with_startup_mode_and_abort(
                &netlist,
                (tstop, max_step),
                checkpoint_at,
                TransientStartupMode::OperatingPoint,
                &NoAbort,
            )
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        assert_eq!(
            first.time.last().copied(),
            Some(checkpoint_at),
            "{label}: the run stops at its checkpoint"
        );
        let checkpoint = end
            .into_checkpoint()
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&netlist, &checkpoint, tstop, max_step, &NoAbort)
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        assert_eq!(
            joined(&first, &resumed),
            bits(&whole),
            "{label}: checkpointed and resumed, the run takes the uninterrupted steps"
        );
    }
}

/// A sink's accepted times and values, to the bit.
fn sink_bits(sink: &VecSink) -> Vec<Vec<u64>> {
    std::iter::once(sink.x())
        .chain(sink.columns().iter().map(Vec::as_slice))
        .map(|column| column.iter().map(|value| value.to_bits()).collect())
        .collect()
}

/// The first sink's rows, then the resumed sink's after its first, which repeats the checkpoint's
/// row.
fn joined_sinks(first: &VecSink, resumed: &VecSink) -> Vec<Vec<u64>> {
    assert_eq!(
        resumed.x().first().map(|time| time.to_bits()),
        first.x().last().map(|time| time.to_bits()),
        "the resumed run starts at the checkpoint's row"
    );
    sink_bits(first)
        .into_iter()
        .zip(sink_bits(resumed))
        .map(|(mut head, tail)| {
            head.extend_from_slice(&tail[1..]);
            head
        })
        .collect()
}

/// The same runs written to result sinks: interrupted inside the window and resumed to the stop,
/// the two sinks hold the uninterrupted run's rows; and a run checkpointed at its stop and resumed
/// past it takes the steps the in-memory segments take.
#[test]
fn checkpointed_and_resumed_runs_write_the_same_rows_to_a_result_sink() {
    let engine = Engine::default();
    let mode = TransientStartupMode::OperatingPoint;
    for &(label, deck, checkpoint_at, tstop, max_step) in DECKS {
        let netlist = Netlist::parse(deck).unwrap_or_else(|error| panic!("{label}: {error}"));
        let fail = |error: rspice_core::SimulationError| -> ! { panic!("{label}: {error}") };
        let mut whole = VecSink::new();
        engine
            .run_tran_into_sink_with_startup_mode_and_abort(
                &netlist, tstop, max_step, mode, &NoAbort, &mut whole,
            )
            .unwrap_or_else(|error| fail(error));
        let mut first = VecSink::new();
        let (_, end) = engine
            .run_tran_checkpointed_at_into_sink_with_startup_mode_and_abort(
                &netlist,
                (tstop, max_step),
                checkpoint_at,
                mode,
                &NoAbort,
                &mut first,
            )
            .unwrap_or_else(|error| fail(error));
        let checkpoint = end.into_checkpoint().unwrap_or_else(|error| fail(error));
        let mut resumed = VecSink::new();
        engine
            .run_tran_resume_into_sink_with_abort(
                &netlist,
                &checkpoint,
                (tstop, max_step),
                &NoAbort,
                &mut resumed,
            )
            .unwrap_or_else(|error| fail(error));
        assert_eq!(
            joined_sinks(&first, &resumed),
            sink_bits(&whole),
            "{label}: interrupted and resumed into sinks, the run writes the uninterrupted rows"
        );

        // Checkpointed at its stop, then resumed past it: the sinks hold the times memory does.
        let (in_memory, end) = engine
            .run_tran_checkpointed_with_startup_mode_and_abort(
                &netlist, tstop, max_step, mode, &NoAbort,
            )
            .unwrap_or_else(|error| fail(error));
        let checkpoint = end.into_checkpoint().unwrap_or_else(|error| fail(error));
        let (in_memory_resumed, _) = engine
            .run_tran_resume_with_abort(&netlist, &checkpoint, 1.5 * tstop, max_step, &NoAbort)
            .unwrap_or_else(|error| fail(error));
        let mut first = VecSink::new();
        let (_, end) = engine
            .run_tran_checkpointed_into_sink_with_startup_mode_and_abort(
                &netlist,
                (tstop, max_step),
                mode,
                &NoAbort,
                &mut first,
            )
            .unwrap_or_else(|error| fail(error));
        let checkpoint = end.into_checkpoint().unwrap_or_else(|error| fail(error));
        let mut resumed = VecSink::new();
        engine
            .run_tran_resume_into_sink_with_abort(
                &netlist,
                &checkpoint,
                (1.5 * tstop, max_step),
                &NoAbort,
                &mut resumed,
            )
            .unwrap_or_else(|error| fail(error));
        assert_eq!(
            joined_sinks(&first, &resumed)[0],
            joined(&in_memory, &in_memory_resumed)[0],
            "{label}: checkpointed at its stop and resumed past it, the sinks take memory's steps"
        );
    }
}

/// The authored restart routes and the shared-state run write to a sink what they hold in memory:
/// a checkpoint schedule takes the same steps and the same checkpoints, a restart resumed from one
/// of them takes the same steps, and a run capturing states lands on the same times.
#[test]
fn restart_schedules_restart_resumes_and_state_captures_write_their_rows_to_a_sink() {
    let engine = Engine::default();
    let mode = TransientStartupMode::OperatingPoint;
    let netlist = Netlist::parse(
        "lossless line\nvin 1 0 pulse(0 5 0 0.1n 0.1n 5n 25n)\nrin 1 2 50\n\
         tline 2 0 3 0 z0=50 td=10n\nrl 3 0 50\n.tran 0.25n 20n\n.end\n",
    )
    .unwrap();
    let (tstop, max_step) = (20e-9, 20e-9 / 50.0);
    let times = [5e-9, 10e-9, 15e-9];
    let time_bits = |time: &[f64]| time.iter().map(|value| value.to_bits()).collect::<Vec<_>>();

    let (in_memory, checkpoints) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &netlist, tstop, max_step, mode, &times, &NoAbort,
        )
        .unwrap();
    let mut sink = VecSink::new();
    let (_, sunk) = engine
        .run_tran_checkpoint_schedule_into_sink_with_startup_mode_and_abort(
            &netlist,
            (tstop, max_step),
            mode,
            &times,
            &NoAbort,
            &mut sink,
        )
        .unwrap();
    assert_eq!(time_bits(sink.x()), time_bits(&in_memory.time));
    assert_eq!(
        sunk, checkpoints,
        "the schedule's checkpoints do not depend on the sink"
    );

    let checkpoint = &checkpoints[1].checkpoint;
    let (resumed, _) = engine
        .run_tran_restart_resume_with_abort(&netlist, checkpoint, tstop, max_step, &NoAbort)
        .unwrap();
    let mut sink = VecSink::new();
    engine
        .run_tran_restart_resume_into_sink_with_abort(
            &netlist,
            checkpoint,
            (tstop, max_step),
            &NoAbort,
            &mut sink,
        )
        .unwrap();
    assert_eq!(time_bits(sink.x()), time_bits(&resumed.time));

    let (captured, states) = engine
        .run_tran_capturing_states_to_stop(&netlist, tstop, max_step, mode, &times, &NoAbort)
        .unwrap();
    let mut sink = VecSink::new();
    let (_, sunk_states) = engine
        .run_tran_capturing_states_to_stop_into_sink(
            &netlist,
            (tstop, max_step),
            mode,
            &times,
            &NoAbort,
            &mut sink,
        )
        .unwrap();
    assert_eq!(time_bits(sink.x()), time_bits(&captured.time));
    assert_eq!(sunk_states.len(), states.len());
}

/// Interrupt at actual accepted points, with no artificial source corner
/// there. The next step must keep its original order and width.
fn check_adaptive_interruptions(deck: &str, window: (f64, f64), targets: &[f64]) {
    check_interruptions(deck, window, targets, TransientStartupMode::OperatingPoint);
}

fn check_interruptions(
    deck: &str,
    window: (f64, f64),
    targets: &[f64],
    mode: TransientStartupMode,
) {
    let netlist = Netlist::parse(deck).unwrap();
    let engine = Engine::default();
    let whole = engine
        .run_tran_with_startup_mode_and_abort(&netlist, window.0, window.1, mode, &NoAbort)
        .unwrap();
    for &target in targets {
        let stop = whole
            .time
            .iter()
            .copied()
            .min_by(|a, b| (a - target).abs().total_cmp(&(b - target).abs()))
            .unwrap();
        assert!(0.0 < stop && stop < window.0);
        let (first, end) = engine
            .run_tran_checkpointed_at_with_startup_mode_and_abort(
                &netlist, window, stop, mode, &NoAbort,
            )
            .unwrap();
        let checkpoint = end.into_checkpoint().unwrap();
        let (tail, _) = engine
            .run_tran_resume_with_abort(&netlist, &checkpoint, window.0, window.1, &NoAbort)
            .unwrap();
        assert_eq!(first.time.last(), Some(&stop));
        assert_eq!(tail.time.first(), Some(&stop));
        for (column, (got, want)) in joined(&first, &tail).iter().zip(bits(&whole)).enumerate() {
            assert_eq!(got.len(), want.len(), "stop {stop:e} column {column}");
            assert_eq!(
                got.iter().zip(want).position(|(&a, b)| a != b),
                None,
                "first different row at stop {stop:e} column {column}"
            );
        }
    }
}

/// Two corners separated by 101 fs survive the 100 fs merge tolerance.
/// An accepted point halfway between them must retain the second corner.
/// A pair only 8 fs apart remains a single breakpoint after a restart.
#[test]
fn an_interrupted_step_between_close_source_corners_keeps_the_later_one() {
    for offset in [101e-15, -101e-15, 8e-15] {
        let deck = format!(
            "* nearby pulse corners\nV1 n 0 PULSE(0 1 10m 1m 1m 2.5m 20m)\n\
             V2 m 0 PULSE(0 1 {:.17e} 1m 1m 2.5m 20m)\n.end\n",
            0.01 + offset
        );
        check_adaptive_interruptions(&deck, (0.015, 0.001), &[0.01 + offset * 0.5]);
    }
}

#[test]
fn an_interior_native_checkpoint_near_the_stop_keeps_its_proposal() {
    let first = 1e-15_f64;
    let width = 45_035_997. * (first.next_up() - first);
    let end = first + width;
    let stop = end + 16. * width;
    // All three points are distinct, even inside the absolute tolerance
    // that an authored Xyce restart schedule uses at the endpoint.
    let deck = format!(
        "checkpoint inside a short pulse\n\
         I1 0 v PWL(0 0 0 1 {width:e} 1 {width:e} 0) TD={first:e}\n\
         C1 v 0 {width:e}\nR1 v 0 1e18\n.end"
    );
    check_adaptive_interruptions(
        &deck,
        (stop, first / 8.),
        &[first, first + 0.5 * width, end],
    );
}

#[test]
fn native_source_limits_survive_interruptions_around_an_edge_and_burst_end() {
    check_adaptive_interruptions(
        "* coincident edges\nI1 0 a EXP(0 1m 100u 0.1n 100u 1.1n)\nC1 a 0 1p\nR1 a 0 100G\n.tran 0 1m\n.end",
        (1e-3, 1e-3 / 1024.0),
        // The first smooth step is followed by two charge retries. A stop
        // at either accepted time must not force a premature breakpoint.
        &[
            99.5e-6,
            100e-6,
            100e-6 + 4e-12,
            100e-6 + 7e-12,
            100e-6 + 1e-11,
        ],
    );
    check_adaptive_interruptions(
        "* burst end\nV1 a 0 SIN(0 1 1Meg 0 0 30 1)\nR1 a 0 1k\n.tran 10u 1m\n.end",
        (1e-3, 1e-3 / 1024.0),
        &[1e-6],
    );
}

#[test]
fn phase_proposal_restarts_from_the_accepted_storage_differences() {
    check_interruptions(
        "* LC\nC1 a 0 1n IC=1\nL1 a 0 1m IC=0\n.tran 0 100u UIC\n.end",
        (100e-6, 100e-6 / 1024.0),
        &[20e-6, 73e-6],
        TransientStartupMode::Uic,
    );
}

#[test]
fn interrupting_an_adaptive_ramp_preserves_the_accepted_grid() {
    check_adaptive_interruptions(
        "* ramp\nV1 in 0 PWL(0 0 100n 1)\nR1 in out 1k\nC1 out 0 5p\n.tran 1n 100n\n.end",
        (100e-9, 1e-9),
        &[20e-9, 60e-9],
    );
}

/// A formula's samples are landed on without a restart, and nothing about
/// them is saved: a resumed run finds them in the formula again. Interrupt
/// between two samples (13 ns after one), on one, and at the accepted point
/// that follows it, with and without a corner (at 1.03 us) in the formula.
#[test]
fn interrupting_a_formula_of_time_preserves_the_accepted_grid() {
    for gate in ["1", "if(time<1.03u,1,0.5)"] {
        let deck = format!(
            "* tank beside a mixer
Vin y 0 SIN(0 1 3meg)
Ry y 0 1k
B1 x 0 V=V(y)*{gate}*sin(2*pi*5meg*time)
Rx x 0 1k
Cx x 0 C={{1p*(1+0.1*exp(0-time/1u)*sin(2*pi*5meg*time))}}
L1 a 0 1u
C1 a 0 63.3p
R1 a 0 37k
Rc x a 1meg
.tran 1n 2u
.end"
        );
        let window = (2e-6, 40e-9);
        let whole = Engine::default()
            .run_tran_with_startup_mode_and_abort(
                &Netlist::parse(&deck).unwrap(),
                window.0,
                window.1,
                TransientStartupMode::OperatingPoint,
                &NoAbort,
            )
            .unwrap();
        let after = |time: f64| {
            let mut points = whole.time.iter().copied();
            points.find(|&point| point > time + 1e-15).unwrap()
        };
        check_adaptive_interruptions(
            &deck,
            window,
            &[0.763e-6, 0.8e-6, after(0.8e-6), 1.03e-6, after(1.03e-6)],
        );
    }
}

#[test]
fn interrupting_a_delayed_dac_preserves_the_accepted_grid() {
    check_adaptive_interruptions(
        "* inertial gate and RC load
Vin vin 0 PWL(0 0 0.5n 0 0.51n 1 0.7n 1 0.71n 0 1.5n 0 1.51n 1 6n 1 6.01n 0)
A1 [vin] [d] adc
A2 [d] [delayed] de
A3 [delayed] [q] dac
.model adc adc_bridge(in_low=0.4 in_high=0.6 rise_delay=40p fall_delay=50p)
.model de d_buffer(rise_delay=1n fall_delay=2n inertial_delay=true)
.model dac dac_bridge(out_low=0 out_high=1 t_rise=1n t_fall=700p)
R1 q out 200
C1 out 0 1p
.tran 50p 12n
.end",
        (12e-9, 50e-12),
        &[1.1e-9, 2.4e-9, 2.55e-9, 3.2e-9, 7e-9, 8.75e-9],
    );
}

#[test]
fn exact_checkpoint_does_not_use_the_authored_restart_due_tolerance() {
    // Several points fall inside the 4 fs tolerance for .OPTIONS RESTART.
    check_adaptive_interruptions(
        "* fast ramp\nV1 in 0 PWL(0 0 100f 1)\nR1 in out 1k\nC1 out 0 5e-18\n.tran 1f 100f\n.end",
        (100e-15, 1e-15),
        &[2e-15, 20e-15, 60e-15],
    );
}

#[test]
fn a_checkpoint_at_a_source_corner_allows_only_one_ulp_of_roundoff() {
    let deck =
        Netlist::parse("* jump\nV1 a 0 PWL(0 0 1n 0 1n 1 2n 1)\nR1 a 0 1k\n.tran 10p 2n\n.end")
            .unwrap();
    let engine = Engine::default();
    let run = |stop, sink: &mut VecSink| {
        engine.run_tran_checkpointed_at_into_sink_with_startup_mode_and_abort(
            &deck,
            (2e-9, 10e-12),
            stop,
            TransientStartupMode::OperatingPoint,
            &NoAbort,
            sink,
        )
    };
    let corner = 1.0e-9_f64;
    for stop in [corner, corner.next_down()] {
        let mut sink = VecSink::new();
        let (_, end) = run(stop, &mut sink).unwrap();
        assert_eq!(end.into_checkpoint().unwrap().time, corner);
        assert_eq!(sink.x().last(), Some(&corner));
    }

    // Two ULPs still fall inside the merge tolerance. Refuse this wider
    // collision before solving or exposing the later source event.
    let stop = corner.next_down().next_down();
    let mut sink = VecSink::new();
    let error = run(stop, &mut sink).expect_err("the clocks cannot be separated");
    assert!(
        error
            .to_string()
            .contains("cannot separate transient checkpoint")
    );
    assert!(!sink.x().is_empty() && sink.x().iter().all(|&time| time <= stop));
}

#[test]
fn resume_requires_the_same_shunt_charge_and_solver_controls() {
    let deck =
        Netlist::parse("shunt charge\nV1 in 0 PWL(0 0 1n 1 4u 1)\nR1 in out 1k\n.end\n").unwrap();
    let base = rspice_core::SimulationConfig {
        cshunt: Some(1e-9),
        ..Default::default()
    };
    let (_, end) = Engine::new(base.clone())
        .run_tran_checkpointed_with_abort(&deck, 1e-6, 1e-8, &NoAbort)
        .unwrap();
    let image = end.into_checkpoint().unwrap();
    let resume = |config| {
        Engine::new(config).run_tran_resume_with_abort(&deck, &image, 2e-6, 1e-8, &NoAbort)
    };
    resume(base.clone()).unwrap();
    let changes: [fn(&mut rspice_core::SimulationConfig); 6] = [
        |c| c.cshunt = Some(1e-8),
        |c| c.cshunt = None,
        |c| c.transient_max_iterations += 1,
        |c| c.min_timestep *= 2.0,
        |c| c.matrix_pivot_tolerance *= 0.5,
        |c| c.bypass_config.enabled = true,
    ];
    for change in changes {
        let mut config = base.clone();
        change(&mut config);
        let Err(error) = resume(config) else {
            panic!("mismatched state must be refused");
        };
        assert!(
            error
                .to_string()
                .contains("resolved simulation configuration"),
            "{error}"
        );
    }
}
