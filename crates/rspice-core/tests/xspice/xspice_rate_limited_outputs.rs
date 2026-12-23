//! Outputs that a code model limits in how fast they may change, inside a
//! circuit that answers them: the solve has to find the narrow window in
//! which such an output follows its input.

use crate::rate_limited::{StopAfter, adder_bit, adder_corners, assert_no_zigzag, step_bound};
use rspice_core::engine::{
    Engine, TransientCheckpoint, TransientCheckpointEncoding, TransientResult, TransientStartupMode,
};
use rspice_core::netlist::Netlist;

/// The shortest step these runs may come down to at a corner.
const STEP_FLOOR: f64 = 1e-18;

/// A resistive follower whose amplifier may slew at 50 V/us at most.
const SLEW_LOOP: &str = "\
* a loop of gain 20 around a slew limit
vin in 0 pulse(-3 3 20n 40n 40n 120n 400n)
bd d 0 v=v(out)+20*(v(in)-v(out))
a1 d x sl
.model sl slew(rise_slope=5e7 fall_slope=5e7)
r1 x out 80
r2 out 0 10k
.end
";

fn gates() -> Netlist {
    let deck =
        adder_bit("ag [d1 d2] dq nd") + ".model nd d_nand(rise_delay=4.8n fall_delay=4.8n)\n.end\n";
    Netlist::parse(&deck).expect("the deck parses")
}

fn run(netlist: &Netlist, stop: f64, ceiling: f64) -> (TransientResult, usize) {
    let engine = Engine::default();
    let result = engine
        .run_tran_with_abort(netlist, stop, ceiling, &StopAfter::new(100_000))
        .expect("the run ends");
    let steps = result.time.len() - 1 + engine.convergence_quality().timestep_reductions;
    (result, steps)
}

fn node<'a>(result: &'a TransientResult, name: &str) -> &'a [f64] {
    let index = result.node_index_named(name).expect("the node is saved");
    result.try_voltage_waveform(index).expect("in range")
}

#[test]
fn gates_that_drive_resistors_take_the_steps_their_ramps_need() {
    let (stop, ceiling) = (40e-9, 40e-9 / 1024.0);
    let (result, steps) = run(&gates(), stop, ceiling);
    let bound = step_bound(stop, ceiling, adder_corners(&result, stop), STEP_FLOOR);
    assert!(steps <= bound, "{steps} steps, {bound} at most");
    assert_no_zigzag(&result);
}

/// The input makes each of its two ramps in 40 ns and the output follows in
/// 120 ns, so there are four corners of the input and four of the output.
#[test]
fn a_loop_around_a_slew_limit_takes_the_steps_its_ramps_need() {
    let (stop, ceiling) = (400e-9, 400e-9 / 1024.0);
    let (result, steps) = run(&Netlist::parse(SLEW_LOOP).unwrap(), stop, ceiling);
    // The amplifier's own output moves 20 times as fast as the loop's, by the
    // relative tolerance of 1 V in 1 ps.
    let bound = step_bound(stop, ceiling, 4 + 4, 1e-3 / (20.0 * 5e7));
    assert!(steps <= bound, "{steps} steps, {bound} at most");
    assert_no_zigzag(&result);
    // Between 80 and 100 ns the output slews, behind 80 ohm into 10 kohm.
    let out = node(&result, "out");
    let at = |time: f64| {
        let next = result.time.partition_point(|&t| t < time);
        let part = (time - result.time[next - 1]) / (result.time[next] - result.time[next - 1]);
        out[next - 1] + (out[next] - out[next - 1]) * part
    };
    let slope = (at(100e-9) - at(80e-9)) / 20e-9;
    let divider = 10_000.0 / 10_080.0;
    assert!((slope - 5e7 * divider).abs() < 1e-3 * 5e7, "{slope:e} V/s");
}

/// A run stopped half-way up a ramp and resumed takes the steps and has the
/// values of the run that went through, bit for bit.
#[test]
fn a_checkpoint_inside_a_ramp_resumes_onto_the_uninterrupted_run() {
    let slew = Netlist::parse(SLEW_LOOP).unwrap();
    // A bridge ramps from 8.3 to 9.3 ns, and the follower from 20 to 140 ns.
    for (netlist, stop, inside, end) in [
        (gates(), 40e-9, 8.7e-9, 9.3e-9),
        (slew, 400e-9, 90e-9, 140e-9),
    ] {
        let ceiling = stop / 1024.0;
        let engine = Engine::default();
        let (whole, mut checkpoints) = engine
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &netlist,
                stop,
                ceiling,
                TransientStartupMode::OperatingPoint,
                &[inside],
                &StopAfter::new(100_000),
            )
            .expect("the whole run");
        let bytes = checkpoints
            .pop()
            .expect("one checkpoint")
            .checkpoint
            .to_bytes(TransientCheckpointEncoding::Packed)
            .expect("the checkpoint is written");
        let image = TransientCheckpoint::from_bytes(&bytes).expect("and read");
        assert!(image.time < end, "{:e} s is after the ramp", image.time);
        let (rest, _) = engine
            .run_tran_resume_with_abort(&netlist, &image, stop, ceiling, &StopAfter::new(100_000))
            .expect("the resumed run");
        let start = whole
            .time
            .iter()
            .position(|&time| time == image.time)
            .expect("a checkpoint is taken at an accepted point");
        let bits = |values: &[f64]| values.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
        assert_eq!(bits(&rest.time), bits(&whole.time[start..]));
        for (name, (values, whole)) in whole
            .node_names
            .iter()
            .zip(rest.voltages.iter().zip(&whole.voltages))
        {
            let expected = whole.get(start..).unwrap_or_default();
            assert_eq!(bits(values), bits(expected), "{name}");
        }
    }
}
