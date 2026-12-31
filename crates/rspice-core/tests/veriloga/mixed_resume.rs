//! A mixed run resumed from a checkpoint takes the steps the run it continues
//! takes, bit for bit.
//!
//! Scheduled checkpoints and interruptions on the same accepted clock
//! continue the unmodified run. A forced landing can change the grid, so
//! its packed checkpoint must reproduce the original in-memory continuation.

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

/// A counter between a clock and a relay, all on event nets: only the relay
/// meets the analog side, so the counter takes no trial past time zero. Its
/// count and a delayed write of it cross the interruption.
const WATCHER: &str = "`timescale 1ns/1ps\n\
module gen(clk);\n\
  output clk; reg clk;\n\
  initial clk = 0;\n\
  always #37 clk = ~clk;\n\
endmodule\n\
module count(clk, q);\n\
  input clk; output q; reg q; reg [3:0] n;\n\
  initial begin n = 0; q = 0; end\n\
  always @(posedge clk) begin n = n + 1; q <= #160 n[1]; end\n\
endmodule\n\
module relay(q, y);\n\
  input q; output y;\n\
  assign y = q;\n\
endmodule\n";

const WATCHER_DECK: &str = "* a counter that only watches the clock\n\
.hdl \"{source}\"\n\
.param vcc=1.0\n\
xgen clk gen\n\
xcount clk q count\n\
xrelay q y relay\n\
r1 y f 10k\n\
c1 f 0 10p\n\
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
        assert_eq!(columns.len(), others.len(), "{kind} column count");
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
    same_events(whole, resumed, start, f64::to_bits)
}

fn same_events(
    whole: &TransientResult,
    resumed: &TransientResult,
    start: f64,
    clock: impl Fn(f64) -> u64,
) -> Result<(), String> {
    assert_eq!(whole.digital_traces.len(), resumed.digital_traces.len());
    for trace in &whole.digital_traces {
        let after = |points: &[rspice_core::engine::DigitalTracePoint]| {
            points
                .iter()
                .filter(|point| point.time > start)
                .map(|point| (clock(point.time), point.value))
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
    let resume = |checkpoint: &TransientCheckpoint| {
        engine
            .run_tran_resume_with_abort(netlist, checkpoint, tstop, step, &rspice_core::NoAbort)
            .map(|(result, _)| result)
            .map_err(|error| format!("resume at {:e}: {error}", checkpoint.time))
    };
    let interrupt = |at| -> Result<TransientCheckpoint, String> {
        let (first, end) = engine
            .run_tran_checkpointed_at_with_startup_mode_and_abort(
                netlist,
                (tstop, step),
                at,
                TransientStartupMode::OperatingPoint,
                &rspice_core::NoAbort,
            )
            .map_err(|error| format!("interruption at {at:e}: {error}"))?;
        let checkpoint = end.into_checkpoint().map_err(|error| error.to_string())?;
        assert_eq!(first.time.last(), Some(&at));
        assert_eq!(checkpoint.time, at);
        Ok(checkpoint)
    };

    // Resuming either form of the same accepted clock must match every
    // analog sample and digital transition of the uninterrupted run.
    let scheduled = packed(&scheduled[0].checkpoint);
    same_suffix(&whole, &resume(&scheduled)?, scheduled.time)
        .map_err(|error| format!("from the scheduled checkpoint: {error}"))?;
    let natural = packed(&interrupt(scheduled.time)?);
    same_suffix(&whole, &resume(&natural)?, scheduled.time)
        .map_err(|error| format!("from a natural interruption: {error}"))?;

    // A live state capture preloads a hard breakpoint and changes earlier
    // proposals. A stop off the grid truncates only the overshooting trial.
    // Compare that continuation bitwise before and after packing.
    let forced = interrupt(split)?;
    let direct = resume(&forced)?;
    let resumed = resume(&packed(&forced))?;
    assert_eq!(resumed.time.last(), Some(&tstop));
    same_suffix(&direct, &resumed, split)
        .map_err(|error| format!("from the packed interruption: {error}"))?;
    // Across different adaptive grids an A/D crossing can be located at
    // different fractions of the same HDL tick. All fixtures use 1 ns/1 ps.
    // Check every event in order, including its strength, without merging.
    same_events(&whole, &resumed, split, |time| {
        (time / 1e-12).round() as u64
    })?;
    assert_eq!(whole.voltages.len(), resumed.voltages.len());
    for (reference, actual) in whole.voltages.iter().zip(&resumed.voltages) {
        if let Some(&expected) = reference.last() {
            let got = actual.last().expect("final node voltage");
            assert!((got - expected).abs() <= rspice_core::constants::VNTOL);
        }
    }
    Ok(())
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
        ("watcher", "watch.v", WATCHER, WATCHER_DECK, 1.7e-6),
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
fn checkpoint_binds_hdl_inputs_across_suspended_processes() {
    use rspice_core::config::{HdlDelaySelect, HdlOutputCollector, HdlRunConfig};
    use rspice_core::{NoAbort, SimulationConfig};
    let fixture = Fixture::new("hdl_inputs");
    let netlist = deck(
        &fixture,
        "sample.v",
        r#"`timescale 1ns/1ps
module sample(x);
 output reg x;
 integer first;
 initial begin
   first=$test$plusargs("drive");
   x=0;
   #10 x=(first!=$test$plusargs("drive"));
 end
endmodule"#,
        "* inputs\n.hdl \"{source}\"\nX1 x sample\nR1 x 0 1k\n.end\n",
    );
    let engine = Engine::default();
    let (_, saved) = engine
        .run_tran_checkpointed_with_abort(&netlist, 5e-9, 1e-10, &NoAbort)
        .unwrap();
    let saved = packed(&saved.into_checkpoint().unwrap());
    let resume = |config| {
        Engine::new(config).run_tran_resume_with_abort(&netlist, &saved, 15e-9, 1e-10, &NoAbort)
    };
    let mut config = SimulationConfig::default();
    config.hdl.output = Some(std::sync::Arc::new(HdlOutputCollector::new()));
    let (suffix, _) = resume(config.clone()).unwrap();
    assert!(
        suffix
            .try_voltage_waveform_named("x")
            .unwrap()
            .iter()
            .all(|v| v.abs() < 1e-12)
    );

    // Re-reading a changed plusarg after the delay would drive x high,
    // a state that neither uninterrupted run can reach.
    let changes: [fn(&mut HdlRunConfig); 8] = [
        |hdl| hdl.plusargs.push("+drive".into()),
        |hdl| hdl.seed ^= 1,
        |hdl| hdl.delay_select = HdlDelaySelect::Max,
        |hdl| hdl.path_delays = !hdl.path_delays,
        |hdl| hdl.timing_checks = !hdl.timing_checks,
        |hdl| hdl.run_directory = Some("other".into()),
        |hdl| hdl.deck_directory = Some("other".into()),
        |hdl| hdl.unrestricted_io = !hdl.unrestricted_io,
    ];
    for change in changes {
        let mut other = config.clone();
        change(&mut other.hdl);
        let error = resume(other).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("different resolved simulation configuration"),
            "{error}"
        );
    }
}

#[test]
fn pending_timer_controls_and_cross_brackets_survive_packed_interruptions() {
    let fixture = Fixture::new("event_resume");
    let netlist = deck(
        &fixture,
        "programmed.vams",
        r#"`timescale 1ps/1fs
module programmed(a,counts,stamp,history,observed);
 input a; output counts,stamp,history,observed;
 electrical a,counts,stamp,history,observed;
 integer seq=0,samples=0;
 reg armed=0;
 real first=455p, spacing=120p, fired, estimate;
 initial begin
   #452 armed=1;
   #100 begin first=611p; spacing=150p; end
 end
 always @(timer(first,spacing,0,armed)) seq=10*seq+1;
 always @(timer(451p,200p,0,armed)) seq=10*seq+2;
 always @(timer(452p,,,armed)) seq=10*seq+3;
 always @(absdelta(V(a),0.75-0.5*V(a),1p,1u)) samples=samples+1;
 analog begin
   @(cross(exp(8*V(a))-exp(8*0.434),1,1p,1u)) fired=$abstime;
   estimate=last_crossing(exp(8*V(a))-exp(8*0.434),1);
   V(counts)<+seq; V(stamp)<+fired*1e9;
   V(history)<+max(0,estimate)*1e9; V(observed)<+samples;
 end
endmodule"#,
        "* retargeted clocks\n.hdl \"{source}\"\nV1 a 0 PWL(0 0 1n 1)\nX1 a counts stamp history observed programmed\n.tran 20p 900p\n.end\n",
    );
    let engine = Engine::default();
    let step = 300e-12;
    let stop = 900e-12;
    let full = engine.run_tran(&netlist, stop, step).unwrap();
    let wave = |name: &str| {
        &full.voltages[full
            .node_names
            .iter()
            .position(|s| s.eq_ignore_ascii_case(name))
            .unwrap()]
    };
    // The 451 and 452 ps deadlines preceded the enable. A write at 552 ps
    // replaces the pending 575 ps deadline, preserving the other site's phase.
    let mut seams = Vec::new();
    for (ps, before, after) in [
        (455.0, 0, 1),
        (611.0, 1, 11),
        (651.0, 11, 112),
        (761.0, 112, 1121),
        (851.0, 1121, 11212),
    ] {
        let i = full
            .time
            .iter()
            .position(|t| (t * 1e12 - ps).abs() < 1e-9)
            .unwrap();
        assert_eq!(wave("counts")[i - 1], f64::from(before), "{ps} ps");
        assert_eq!(wave("counts")[i + 1], f64::from(after), "{ps} ps");
        seams.push(full.time[i]);
    }
    assert_eq!(wave("counts").last(), Some(&11212.0));
    assert_eq!(wave("observed").last(), Some(&3.0));
    let stamp = *wave("stamp").last().unwrap();
    assert!((0.434..=0.435).contains(&stamp), "{stamp}");
    assert!((*wave("history").last().unwrap() - 0.434).abs() < 1e-6);
    for ps in [452.0, 552.0] {
        let i = full
            .time
            .iter()
            .position(|t| (t * 1e12 - ps).abs() < 1e-9)
            .unwrap();
        seams.extend_from_slice(&full.time[i - 1..=i + 1]);
    }
    let root = full.time.partition_point(|t| *t < 434e-12);
    seams.extend_from_slice(&full.time[root - 1..=root + 1]);
    seams.sort_by(f64::total_cmp);
    seams.dedup();
    let resume = |state: &TransientCheckpoint| {
        engine
            .run_tran_resume_with_abort(&netlist, state, stop, step, &rspice_core::NoAbort)
            .unwrap()
            .0
    };
    // Xyce captures up to 4 fs early. Put the entrance to each
    // capture window at the intended point so sub-fs seams get
    // independent snapshots, even during a single root chase.
    let schedule: Vec<_> = seams
        .iter()
        .map(|at| (at + rspice_core::engine::XYCE_RESTART_SCHEDULE_TOLERANCE).next_down())
        .collect();
    let (whole, snapshots) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &netlist,
            stop,
            step,
            TransientStartupMode::OperatingPoint,
            &schedule,
            &rspice_core::NoAbort,
        )
        .unwrap();
    assert_eq!(whole.time, full.time);
    assert_eq!(whole.voltages, full.voltages);
    assert_eq!(snapshots.len(), seams.len());
    let mut bracket = false;
    for (entry, &at) in snapshots.into_iter().zip(&seams) {
        let restored = packed(&entry.checkpoint);
        assert_eq!(restored.time, at);
        bracket |= restored.to_text().lines().any(|line| {
            line.starts_with("event_restart ")
                && line
                    .split_whitespace()
                    .nth(2)
                    .and_then(|s| s.parse::<f64>().ok())
                    .is_some_and(|bound| at < 434e-12 && bound >= 434e-12)
        });
        same_suffix(&full, &resume(&restored), at)
            .unwrap_or_else(|error| panic!("scheduled at {at:e}: {error}"));
    }
    assert!(bracket, "must interrupt at least one open crossing bracket");

    for at in seams {
        let (prefix, end) = engine
            .run_tran_checkpointed_at_with_startup_mode_and_abort(
                &netlist,
                (stop, step),
                at,
                TransientStartupMode::OperatingPoint,
                &rspice_core::NoAbort,
            )
            .unwrap();
        assert_eq!(prefix.time.last(), Some(&at));
        let checkpoint = end.into_checkpoint().unwrap();
        let suffix = resume(&packed(&checkpoint));
        if at >= 452e-12 {
            // Every arm, retarget and timer landing here is intrinsic.
            assert_eq!(prefix.time, full.time[..prefix.time.len()]);
            same_suffix(&full, &suffix, at).unwrap_or_else(|error| panic!("at {at:e}: {error}"));
        } else {
            // A forced stop before the first deadline can prevent the
            // original overrun trial from ever opening a sign bracket.
            // Compare both encodings of that distinct adaptive history.
            same_suffix(&resume(&checkpoint), &suffix, at)
                .unwrap_or_else(|error| panic!("forced at {at:e}: {error}"));
            for name in ["counts", "observed"] {
                let i = full
                    .node_names
                    .iter()
                    .position(|s| s.eq_ignore_ascii_case(name))
                    .unwrap();
                assert_eq!(suffix.voltages[i].last(), wave(name).last());
            }
        }
    }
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
