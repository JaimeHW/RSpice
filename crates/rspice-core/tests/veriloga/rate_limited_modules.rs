//! Verilog-A modules whose output a `slew` limits, inside a circuit that
//! answers them: the solve has to find the narrow window in which such an
//! output follows its input.

use crate::rate_limited::{
    StopAfter, assert_no_zigzag, assert_resumes_onto_the_whole_run, step_bound,
};
use crate::veriloga_source_fixture::Fixture;
use rspice_core::engine::{Engine, TransientResult};
use rspice_core::netlist::Netlist;

const STOP: f64 = 400e-9;
const CEILING: f64 = STOP / 1024.0;
/// What the amplifier may slew at, in volts per second.
const RATE: f64 = 5e7;

const LIMITER: &str = "\
module limiter(d, x);
  input d; output x; electrical d, x;
  analog V(x) <+ slew(V(d), 5e7, -5e7);
endmodule
";

/// The limiter with a digital half beside it, whose clock its equations read
/// for another output.
const CLOCKED_LIMITER: &str = "\
`timescale 1ns/1ps
module limiter(d, x, beat);
  input d; output x, beat; electrical d, x, beat;
  reg tick;
  initial tick = 0;
  always #50 tick = ~tick;
  analog begin
    V(x) <+ slew(V(d), 5e7, -5e7);
    V(beat) <+ tick ? 1.0 : 0.0;
  end
endmodule
";

/// A resistive follower whose amplifier is `gain` times its input error
/// through a slew limit. `amplifier` is the line of the limiter, from `d` to
/// `x`, and what comes with it.
fn follower(files: &Fixture, module: &str, gain: f64, amplifier: &str) -> Netlist {
    let source = format!("`include \"disciplines.vams\"\n{module}");
    let path = files.write("limiter.va", &source);
    Netlist::parse(&format!(
        "\
* a feedback loop around a slew limit
.hdl \"{}\"
vin in 0 pulse(-3 3 20n 40n 40n 120n 400n)
bd d 0 v=v(out)+{gain}*(v(in)-v(out))
{amplifier}
r1 x out 80
r2 out 0 10k
.end
",
        path.display().to_string().replace('\\', "/")
    ))
    .expect("the deck parses")
}

/// The follower's output at `time`.
///
/// `out` is `DIVIDER * x`, so while nothing limits it `x` is `d`, which makes
/// `x = gain * in / (1 + (gain - 1) * DIVIDER)`. The input asks for 1.5e8 V/s
/// at its two ramps, three times the rate, so `x` leaves its level where the
/// ramp starts and moves at the rate until it reaches the other level.
fn exact(gain: f64, time: f64) -> f64 {
    const DIVIDER: f64 = 10_000.0 / 10_080.0;
    let level = gain * 3.0 / (1.0 + (gain - 1.0) * DIVIDER);
    let climbed = (RATE * (time - 20e-9)).clamp(0.0, 2.0 * level);
    let fallen = (RATE * (time - 180e-9)).clamp(0.0, 2.0 * level);
    DIVIDER * (climbed - fallen - level)
}

/// Runs the follower and holds its steps and its output to what the circuit
/// needs and is; `corners` counts what turns besides the four corners of the
/// input and the four of the output.
fn assert_follows(netlist: &Netlist, gain: f64, corners: usize) -> TransientResult {
    let engine = Engine::default();
    let result = engine
        .run_tran_with_abort(netlist, STOP, CEILING, &StopAfter::new(100_000))
        .expect("the run ends");
    let steps = result.time.len() - 1 + engine.convergence_quality().timestep_reductions;
    // The input of the limiter moves `gain` times as fast as the loop's
    // output, by the relative tolerance of 1 V in this time.
    let bound = step_bound(STOP, CEILING, 4 + 4 + corners, 1e-3 / (gain * RATE));
    assert!(steps <= bound, "{steps} steps, {bound} at most");
    assert_no_zigzag(&result);
    let index = result.node_index_named("out").expect("the node is saved");
    let out = result.try_voltage_waveform(index).expect("in range");
    for (&time, &value) in result.time.iter().zip(out) {
        let exact = exact(gain, time);
        // The solver's own voltage tolerance.
        let tolerance = 1e-3 * exact.abs() + 1e-6;
        assert!(
            (value - exact).abs() <= tolerance,
            "{value} V at {time:e} s is not {exact} V"
        );
    }
    result
}

#[test]
fn a_loop_around_a_slew_takes_the_steps_its_ramps_need() {
    let files = Fixture::new("slew-loop");
    for gain in [20.0, 1000.0] {
        assert_follows(&follower(&files, LIMITER, gain, "x1 d x limiter"), gain, 0);
    }
}

/// With a Verilog design in the circuit the solver tries analog and digital
/// parts together, on another path than without.
#[test]
fn a_slew_beside_a_verilog_design_takes_the_steps_its_ramps_need() {
    let files = Fixture::new("slew-beside");
    let path = files.write(
        "inverter.v",
        "`timescale 1ns/1ps\nmodule inverter(a, y);\n input a; output y;\n \
         assign #1 y = ~a;\nendmodule\n",
    );
    let amplifier = format!(
        "x1 d x limiter\n.hdl \"{}\"\nx2 in y inverter\nr3 y 0 10k",
        path.display().to_string().replace('\\', "/")
    );
    // The inverter senses the two edges of the input and drives two of its own.
    assert_follows(&follower(&files, LIMITER, 20.0, &amplifier), 20.0, 8);
}

/// The analog half of a mixed module is evaluated by the module's own host.
#[test]
fn a_slew_in_a_mixed_module_takes_the_steps_its_ramps_need() {
    let files = Fixture::new("slew-mixed");
    let amplifier = "x1 d x beat limiter\nr3 beat 0 1k";
    // The clock ticks every 50 ns.
    let ticks = (STOP / 50e-9).round() as usize;
    let netlist = follower(&files, CLOCKED_LIMITER, 20.0, amplifier);
    assert_follows(&netlist, 20.0, ticks);
}

/// The input leaps to 3 V in 1 ns and falls from there through the rising
/// output, which then falls with it as fast as it may. An input that falls at
/// just that rate, or a little faster, is not met again.
#[test]
fn a_slew_meets_an_input_that_ramps_at_its_own_rate_once() {
    let files = Fixture::new("slew-ramp");
    let source = format!("`include \"disciplines.vams\"\n{LIMITER}");
    let path = files.write("limiter.va", &source);
    for ratio in [0.9, 0.999, 1.0, 1.001, 1.1] {
        let slope = ratio * RATE;
        let input = |time: f64| 3.0 - slope * (time - 1e-9);
        let netlist = Netlist::parse(&format!(
            "\
* a slew limit under a ramp
.hdl \"{}\"
vin in 0 pwl(0 0 1n 3 400n {:e})
x1 in x limiter
r1 x 0 1k
.end
",
            path.display().to_string().replace('\\', "/"),
            input(STOP)
        ))
        .expect("the deck parses");
        let engine = Engine::default();
        let result = engine
            .run_tran_with_abort(&netlist, STOP, CEILING, &StopAfter::new(100_000))
            .unwrap_or_else(|error| panic!("{ratio}: the run ends: {error}"));
        let steps = result.time.len() - 1 + engine.convergence_quality().timestep_reductions;
        // The corner of the input, the meeting, and where the input runs ahead
        // of the output after it, which one step cannot tell from a jump. The
        // output moves by the relative tolerance of 1 V in the last time.
        let bound = step_bound(STOP, CEILING, 3, 1e-3 / RATE);
        assert!(steps <= bound, "{ratio}: {steps} steps, {bound} at most");
        let meeting = (3.0 + slope * 1e-9) / (RATE + slope);
        assert!(
            result
                .time
                .iter()
                .any(|time| (time - meeting).abs() <= 1e-6 * meeting),
            "{ratio}: no point at {meeting:e} s"
        );
        let index = result.node_index_named("x").expect("the node is saved");
        let output = result.try_voltage_waveform(index).expect("in range");
        for (&time, &value) in result.time.iter().zip(output) {
            let exact = if time <= meeting {
                RATE * time
            } else {
                input(time).max(input(meeting) - RATE * (time - meeting))
            };
            // The solver's own voltage tolerance.
            assert!(
                (value - exact).abs() <= 1e-3 * exact.abs() + 1e-6,
                "{ratio}: {value} V at {time:e} s is not {exact} V"
            );
        }
    }
}

/// The output ramps from 20 to 141 ns, and 90 ns lies inside.
#[test]
fn a_checkpoint_inside_a_ramp_resumes_onto_the_uninterrupted_run() {
    let files = Fixture::new("slew-resume");
    let netlist = follower(&files, LIMITER, 20.0, "x1 d x limiter");
    assert_resumes_onto_the_whole_run(&netlist, STOP, 90e-9, 140e-9);
}
