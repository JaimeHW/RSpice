//! A mixed run resumed from a checkpoint takes the steps the run it continues
//! takes, bit for bit.
//!
//! Two runs are continued. An uninterrupted run with a checkpoint scheduled
//! inside it: the resume from that checkpoint must produce the run's every
//! later point. And a run interrupted with `--tran-stop`, which lands on the
//! interruption as on a breakpoint (`engine/transient/checkpoint_stop.rs`):
//! the resume from its checkpoint must produce every later point of the
//! uninterrupted run with a breakpoint there.

use super::veriloga_source_fixture::Fixture;
use rspice_core::engine::{
    Engine, TransientCheckpoint, TransientCheckpointEncoding, TransientResult, TransientStartupMode,
};
use rspice_core::netlist::Netlist;

/// The audit's deck: a clock, a counter and a memory, an accumulator of the
/// analog input sampled on every rising edge, two `above` events on it, and a
/// transport-delayed write that crosses the interruption.
const ACCUMULATOR: &str = "`include \"disciplines.vams\"\n\
`timescale 1ns/1ps\n\
module ck(c, q, w);\n\
  input c; electrical c;\n\
  output q; reg q;\n\
  output w; wreal w;\n\
  reg clk; reg [7:0] cnt; reg [7:0] mem [0:3]; integer seed; real acc; event tick;\n\
  assign w = acc;\n\
  initial begin q = 1; clk = 0; cnt = 0; seed = 7; acc = 0; mem[0] = 1; mem[1] = 2; mem[2] = 3; mem[3] = 4; end\n\
  always #37 clk = ~clk;\n\
  always @(posedge clk) begin cnt <= cnt + 1; mem[cnt[1:0]] <= mem[cnt[1:0]] + cnt; acc = acc + V(c); -> tick; end\n\
  always @(above(V(c) - 0.75)) q = 0;\n\
  always @(above(0.25 - V(c))) q = 1;\n\
  initial #1500 q <= #400 1'bx;\n\
endmodule\n";

const ACCUMULATOR_DECK: &str = "* checkpoint with digital state\n\
.hdl \"{source}\"\n\
.param vcc=1.0\n\
xdut c q w ck\n\
r1 q c 10k\n\
c1 c 0 50p\n\
rw w 0 1k\n\
.ic v(c)=0.5\n\
.tran 1n 4u\n\
.end\n";

/// A counter whose low bit drives an RC through a converter: most clock
/// activations change nothing the analog side reads.
const COUNTER: &str = "`timescale 1ns/1ps\n\
module cnt16(q);\n\
  output q; reg clk; reg [15:0] cnt;\n\
  parameter integer BIT = 0;\n\
  assign q = cnt[BIT];\n\
  initial begin clk = 0; cnt = 0; end\n\
  always #50 clk = ~clk;\n\
  always @(posedge clk) cnt <= cnt + 1;\n\
endmodule\n";

const COUNTER_DECK: &str = "* counter bit into an RC\n\
.hdl \"{source}\"\n\
.param vcc=1.8\n\
xc q cnt16 BIT=2\n\
r1 q f 10k\n\
c1 f 0 10p\n\
.tran 1n 4u\n\
.end\n";

/// A sine through an A/D bridge into a design that counts its rising edges
/// and drives the count's low bit back out: crossings the analog side locates,
/// and edges it lands on.
const EDGE_COUNTER: &str = "`include \"disciplines.vams\"\n\
`timescale 1ns/1ps\n\
module edges(a, q);\n\
  input a; electrical a; output q; reg q;\n\
  integer n;\n\
  initial begin n = 0; q = 0; end\n\
  always @(cross(V(a) - 0.5, +1)) begin n = n + 1; q = n[1]; end\n\
endmodule\n";

const EDGE_COUNTER_DECK: &str = "* sine edges counted\n\
.hdl \"{source}\"\n\
.param vcc=1.0\n\
v1 a 0 sin(0.5 0.5 3meg)\n\
xe a q edges\n\
r1 q f 10k\n\
c1 f 0 5p\n\
.tran 1n 4u\n\
.end\n";

fn deck(fixture: &Fixture, name: &str, source: &str, deck: &str) -> Netlist {
    let path = fixture.write(name, source);
    let text = deck.replace("{source}", &path.display().to_string().replace('\\', "/"));
    Netlist::parse(&text).unwrap_or_else(|error| panic!("{error}\n{text}"))
}

fn packed(checkpoint: &TransientCheckpoint) -> TransientCheckpoint {
    let bytes = checkpoint
        .to_bytes(TransientCheckpointEncoding::Packed)
        .expect("the checkpoint packs");
    TransientCheckpoint::from_bytes(&bytes).expect("the packed checkpoint parses")
}

/// Every point of `resumed` against the suffix of `whole` from `start`.
fn same_suffix(
    whole: &TransientResult,
    resumed: &TransientResult,
    start: f64,
) -> Result<(), String> {
    let from = whole
        .time
        .iter()
        .position(|time| time.to_bits() == start.to_bits())
        .ok_or_else(|| format!("{start:e} is not a point of the whole run"))?;
    let expected = &whole.time[from..];
    if let Some(row) = expected
        .iter()
        .zip(&resumed.time)
        .position(|(a, b)| a.to_bits() != b.to_bits())
    {
        return Err(format!(
            "the points part at row {row}: {:e} resumed against {:e} whole ({} against {} rows)",
            resumed.time[row],
            expected[row],
            resumed.time.len(),
            expected.len()
        ));
    }
    if expected.len() != resumed.time.len() {
        return Err(format!(
            "{} resumed rows against {} whole",
            resumed.time.len(),
            expected.len()
        ));
    }
    for (columns, others, kind) in [
        (&whole.voltages, &resumed.voltages, "voltage"),
        (&whole.branch_currents, &resumed.branch_currents, "current"),
    ] {
        for (column, (whole, resumed)) in columns.iter().zip(others).enumerate() {
            let whole = whole.get(from..).unwrap_or_default();
            if whole.len() != resumed.len() {
                return Err(format!(
                    "{kind} column {column}: {} resumed values against {}",
                    resumed.len(),
                    whole.len()
                ));
            }
            if let Some(row) = whole
                .iter()
                .zip(resumed)
                .position(|(a, b)| a.to_bits() != b.to_bits())
            {
                return Err(format!(
                    "{kind} column {column} parts at row {row}: {} against {}",
                    resumed[row], whole[row]
                ));
            }
        }
    }
    for trace in &whole.digital_traces {
        let after = |points: &[rspice_core::engine::DigitalTracePoint]| {
            points
                .iter()
                .filter(|point| point.time > start)
                .copied()
                .collect::<Vec<_>>()
        };
        let other = resumed
            .digital_traces
            .iter()
            .find(|other| other.node_name == trace.node_name)
            .ok_or_else(|| format!("the resumed run does not trace {}", trace.node_name))?;
        if after(&trace.points) != after(&other.points) {
            return Err(format!("the events on {} differ", trace.node_name));
        }
    }
    Ok(())
}

/// Resume `netlist` at `split` from the scheduled checkpoint, which must
/// continue the scheduled run, and from the one a run interrupted there
/// writes, which must continue the run that lands on `split`.
fn resumes_exactly(netlist: &Netlist, tstop: f64, step: f64, split: f64) -> Result<(), String> {
    let engine = Engine::default();
    let (whole, scheduled) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            netlist,
            tstop,
            step,
            TransientStartupMode::OperatingPoint,
            &[split],
            &rspice_core::NoAbort,
        )
        .map_err(|error| format!("the scheduled run: {error}"))?;
    let scheduled = packed(&scheduled[0].checkpoint);
    let (resumed, _) = engine
        .run_tran_resume_with_abort(netlist, &scheduled, tstop, step, &rspice_core::NoAbort)
        .map_err(|error| format!("the resume of the scheduled checkpoint: {error}"))?;
    same_suffix(&whole, &resumed, scheduled.time)
        .map_err(|error| format!("from the scheduled checkpoint: {error}"))?;
    let (_, end) = engine
        .run_tran_checkpointed_at_with_startup_mode_and_abort(
            netlist,
            (tstop, step),
            split,
            TransientStartupMode::OperatingPoint,
            &rspice_core::NoAbort,
        )
        .map_err(|error| format!("the interrupted run: {error}"))?;
    let interrupted = packed(&end.into_checkpoint().map_err(|error| error.to_string())?);
    let (landing, _) = engine
        .run_tran_capturing_states_to_stop(
            netlist,
            tstop,
            step,
            TransientStartupMode::OperatingPoint,
            &[split],
            &rspice_core::NoAbort,
        )
        .map_err(|error| format!("the run that lands on the interruption: {error}"))?;
    let (resumed, _) = engine
        .run_tran_resume_with_abort(netlist, &interrupted, tstop, step, &rspice_core::NoAbort)
        .map_err(|error| format!("the resume of the interrupted run: {error}"))?;
    same_suffix(&landing, &resumed, interrupted.time)
        .map_err(|error| format!("from the interrupted run: {error}"))
}

#[test]
fn a_resumed_mixed_run_takes_the_steps_of_the_run_it_continues() {
    let fixture = Fixture::new("mixed_resume");
    let cases = [
        (
            "accumulator",
            "ck.vams",
            ACCUMULATOR,
            ACCUMULATOR_DECK,
            1.7e-6,
        ),
        ("counter", "cnt16.v", COUNTER, COUNTER_DECK, 1.7e-6),
        (
            "edge counter",
            "edges.vams",
            EDGE_COUNTER,
            EDGE_COUNTER_DECK,
            1.7e-6,
        ),
    ];
    let mut failures = Vec::new();
    for (label, name, source, text, split) in cases {
        let netlist = deck(&fixture, name, source, text);
        if let Err(error) = resumes_exactly(&netlist, 4e-6, 1e-9, split) {
            failures.push(format!("{label}: {error}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn computed_event_baselines_survive_packed_checkpoint_while_selected_bit_is_high() {
    let fixture = Fixture::new("expression_resume");
    let netlist = deck(
        &fixture,
        "computed.vams",
        r#"`timescale 1ns/1ps
module computed(p);
 inout p; electrical p;
 reg [1:0] clk=0;
 real n=0;
 always #1 clk<=clk+1;
 analog begin
   @(negedge clk[1]) n=n+1;
   @(posedge (clk[0] && clk[1])) n=n+10;
   V(p)<+n;
 end
endmodule"#,
        "* expression checkpoint\n.hdl \"{source}\"\nX1 p computed\nRp p 0 1k\n.tran .1n 9n\n.end\n",
    );
    resumes_exactly(&netlist, 9e-9, 0.1e-9, 3.5e-9).unwrap();
}
