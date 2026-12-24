//! Decks whose outputs a code model limits in how fast they may change, and
//! what a run of one may cost.
//!
//! Included with `#[path]` rather than through `common/mod.rs`, because the
//! standalone and the Verilog tests live in different executables and each
//! needs only this file.

use rspice_core::abort_signal::AbortSignal;
use rspice_core::analysis::transient::TransientResult;
use rspice_core::engine::{
    Engine, TransientCheckpoint, TransientCheckpointEncoding, TransientStartupMode,
};
use rspice_core::netlist::Netlist;
use std::sync::atomic::{AtomicUsize, Ordering};

/// One bit of the 74HC00 adder ngspice ships as an example: nine NAND gates
/// that sense their wires and drive them through `bidi_bridge`s, with 10 kohm
/// and no capacitor on the driven wire. `gate` is the line that turns the
/// digital nets `d1` and `d2` into `dq`.
pub fn adder_bit(gate: &str) -> String {
    format!(
        "\
* one bit of an adder between bidirectional bridges
va a 0 pulse(0 3 0 5n 5n 20n 50n)
vb b 0 pulse(0 3 0 5n 5n 30n 100n)
x1 a b n7 nand2
x2 a n7 n8 nand2
x3 b n7 n9 nand2
x4 n8 n9 n10 nand2
x5 0 n10 n11 nand2
x6 0 n11 n12 nand2
x7 n10 n11 n13 nand2
x8 n12 n13 s nand2
x9 n11 n7 co nand2
.subckt nand2 in1 in2 out
ain [in1 in2] [d1 d2] null sense
{gate}
aout [dout] [dq] null drive
rout dout out 96
rload dout 0 10k
.ends
.model sense bidi_bridge(direction=1 in_low=1.5 in_high=1.5)
.model drive bidi_bridge(direction=0 out_high=3)
"
    )
}

/// The corners of the two sources of [`adder_bit`] before `stop`, and the
/// start and the end of every ramp its gates drove.
pub fn adder_corners(result: &TransientResult, stop: f64) -> usize {
    let source = [5e-9, 25e-9, 30e-9, 50e-9, 5e-9, 35e-9, 40e-9]
        .iter()
        .filter(|&&time| time < stop)
        .count();
    let edges: usize = result
        .digital_traces
        .iter()
        .filter(|trace| trace.node_name.to_ascii_lowercase().ends_with(".dq"))
        .map(|trace| {
            trace
                .points
                .windows(2)
                .filter(|pair| pair[0].value != pair[1].value)
                .count()
        })
        .sum();
    assert!(edges > 0, "the gates switch");
    source + 2 * edges
}

/// The steps, taken and refused, that a run made of straight ramps can need:
/// the ceiling step across the whole run, and at every corner one way down by
/// halves to `finest` and one way back.
pub fn step_bound(stop: f64, ceiling: f64, corners: usize, finest: f64) -> usize {
    let way = (ceiling / finest).log2().ceil() as usize;
    (stop / ceiling).ceil() as usize + corners * 2 * way
}

/// Fails when a node's voltage alternates from one accepted point to the next.
pub fn assert_no_zigzag(result: &TransientResult) {
    let mut analog = 0;
    for (name, values) in result.node_names.iter().zip(&result.voltages) {
        // A digital net has no voltage.
        if !values.is_empty() {
            analog += 1;
            assert_eq!(zigzag(&result.time, values), 0, "{name} alternates");
        }
    }
    assert!(analog > 0, "the deck has analog nodes");
}

/// How many accepted points of `values` lie on alternating sides of the line
/// through their neighbours, by more than the solver's absolute voltage
/// tolerance, four or more in a row.
fn zigzag(time: &[f64], values: &[f64]) -> usize {
    const VOLTAGE_TOLERANCE: f64 = 1e-6;
    let mut row = 0;
    let mut total = 0;
    let mut last = 0.0_f64;
    for at in 1..time.len().saturating_sub(1) {
        let part = (time[at] - time[at - 1]) / (time[at + 1] - time[at - 1]);
        let off = values[at] - (values[at - 1] + (values[at + 1] - values[at - 1]) * part);
        let alternates = off * last < 0.0 && off.abs().min(last.abs()) > VOLTAGE_TOLERANCE;
        row = if alternates { row + 1 } else { 0 };
        total += usize::from(row >= 4);
        last = off;
    }
    total
}

/// Fails unless a run stopped at `inside`, on a ramp that is over at `end`, and
/// resumed from its checkpoint takes the steps and has the values of the run
/// that went through, bit for bit.
pub fn assert_resumes_onto_the_whole_run(netlist: &Netlist, stop: f64, inside: f64, end: f64) {
    let ceiling = stop / 1024.0;
    let engine = Engine::default();
    let (whole, mut checkpoints) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            netlist,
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
        .run_tran_resume_with_abort(netlist, &image, stop, ceiling, &StopAfter::new(100_000))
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

/// Aborts a run that asks more than `limit` times whether to go on, which it
/// does at least once in every Newton iteration: a run that stalls then fails
/// its test instead of holding it up.
pub struct StopAfter {
    asked: AtomicUsize,
    limit: usize,
}

impl StopAfter {
    pub fn new(limit: usize) -> Self {
        Self {
            asked: AtomicUsize::new(0),
            limit,
        }
    }
}

impl AbortSignal for StopAfter {
    fn is_aborted(&self) -> bool {
        self.asked.fetch_add(1, Ordering::Relaxed) >= self.limit
    }
}
