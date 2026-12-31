//! What a deck gets when it instantiates a mixed Verilog-AMS module.
//!
//! It gets a transient, and an operating point at the state its initial blocks
//! left. This file used to pin the opposite — that a `.va` whose
//! module carried both an analog block and a process was refused at code
//! generation, before a node was allocated — because nothing elaborated one
//! into `CircuitData` and running the analog equations alone would have been a
//! plausible curve for a circuit the deck did not describe. That door is the
//! one this file now goes through.
//!
//! # What the route is
//!
//! `.VERILOGA` compiles the file once, with `enable_ams` on, and the compiled
//! artifact's executable discrete content decides what the X-card builds:
//! without it, the `VerilogADevice` it has always been; with it, a mixed
//! analog host plus the circuit's shared digital runtime. Exact elaboration
//! constants alone do not select the mixed route. HDL-only
//! port bits join resolved event nets. Bits also used by continuous devices
//! keep A/D or D/A bridges, with supply-derived thresholds and output levels.
//!
//! # What the tests here are
//!
//! End-to-end properties, and the refusals that bound them:
//!
//! * an analog oscillator counted by a digital counter, where the count in
//!   `digital_traces` has to equal the number of times the recorded analog
//!   waveform crossed the bridge threshold going up;
//! * a digital clock divider driving an analog RC, where the analog node has to
//!   show the divided period and reach it through a ramp rather than a step;
//! * a run whose stepper rejects timepoints, whose digital trace has to equal
//!   the digital trace of a run that rejects none — a rejected trial commits
//!   nothing, at deck level;
//! * the analog-only module, which has to keep answering the way a plain
//!   resistor does, because nothing about this route may reach a deck that has
//!   no mixed module in it;
//! * the accepted-sample hook a live consumer watches, whose view of a bridge
//!   net has to be the history the finished result keeps — the deck-level
//!   statement of D5 lockstep for anything reading the run as it goes;
//! * a vector discrete port, bridged one net per bit and declared as one bus:
//!   the bits are co-timed because the discrete half publishes the whole
//!   vector at once, the declaration reaches the live hook and both
//!   interchange routes, and saving one member retains them all;
//! * a vector discrete port whose range is not anchored at zero — `[7:4]` and
//!   `[4:7]` — where a declared index is a name for a bit rather than an offset
//!   into the value, so the deck's first net for the port is whichever bit the
//!   left declared bound calls out.

use super::digital_trace_invariants;

use crate::model_outcome::RunWithOutcome;
use rspice_core::abort_signal::{AbortSignal, DigitalEventCode, TransientSample};
use rspice_core::engine::{DigitalBusSource, TransientResult};
use rspice_core::xspice::DigitalState as Logic;
use rspice_core::{Engine, Netlist, SimulationConfig};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

static MODEL_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A `.va` written to a unique path, deleted when the guard drops.
///
/// The deletion matters more than it looks: the engine's Verilog-A cache is
/// keyed by canonical path, so two tests sharing a filename would share a cache
/// entry, and a leaked file would let a later run resolve a model this run
/// compiled.
struct ModelFile(PathBuf);

impl ModelFile {
    fn new(name: &str, source: &str) -> Self {
        let sequence = MODEL_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let mut path = std::env::temp_dir();
        path.push(format!(
            "rspice_mixed_route_{name}_{}_{sequence}.va",
            std::process::id()
        ));
        let mut file = std::fs::File::create(&path).expect("create model file");
        file.write_all(source.as_bytes()).expect("write model");
        Self(path)
    }

    fn deck_path(&self) -> String {
        self.0.display().to_string().replace('\\', "/")
    }
}

impl Drop for ModelFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn mixed_internal_potentials_and_voltage_branch_unknowns_reach_both_domains() {
    let model = ModelFile::new(
        "internal_probe",
        r#"
module internal_probe(out, sampled);
    inout out; electrical out, inner;
    output sampled; reg sampled;
    initial begin sampled=0; #1 sampled=(V(inner)>1.5); end
    analog begin
        V(inner)<+2;
        V(out)<+3*V(inner);
    end
endmodule
"#,
    );
    let netlist = Netlist::parse(&format!(
        "* internal potential and voltage contributions\n.param vcc=3.3\nX1 out sampled internal_probe\nRsampled sampled 0 1k\n.va \"{}\" internal_probe\n.end\n",
        model.deck_path()
    )).unwrap();
    let result = Engine::default().run_tran(&netlist, 3e-9, 0.2e-9).unwrap();
    let out = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .unwrap();
    assert!(
        result.voltages[out]
            .iter()
            .all(|value| (*value - 6.0).abs() < 1e-10)
    );
    let sampled = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("sampled"))
        .unwrap();
    assert!(result.voltages[sampled][0].abs() < 1e-10);
    assert!((result.voltages[sampled].last().unwrap() - 3.3 / 1.02).abs() < 1e-6);
    let trace = result
        .digital_traces
        .iter()
        .find(|trace| trace.node_name.eq_ignore_ascii_case("sampled"))
        .unwrap();
    assert_eq!(trace.points.len(), 2);
    assert_eq!(trace.points[1].time, 1e-9);
}

#[test]
fn analog_initialization_finish_precedes_all_digital_process_execution() {
    use rspice_core::{ModelFinishPoint, NoAbort, SimulationOutcome};
    // This design is valid but never settles its first digital time slot.
    // Without a prior analog finish, the host must diagnose the loop, whose
    // only timing control is `#0`.
    let digital = "reg q; initial q=0; always #0 q=~q;";
    let engine = Engine::default();
    for placement in ["absent", "same", "before", "after"] {
        let initial = if placement == "same" {
            "analog initial $finish(0);"
        } else {
            ""
        };
        let mixed = ModelFile::new(
            "init_barrier",
            &format!(
                "module init_barrier(p,n); inout p,n; electrical p,n; {digital} {initial} analog I(p,n)<+V(p,n); endmodule"
            ),
        );
        let pure = ModelFile::new(
            "pure_finish",
            "module pure_finish(p,n); inout p,n; electrical p,n; analog initial $finish(0); analog I(p,n)<+V(p,n); endmodule",
        );
        let pure_card = format!(
            "Xfinish p 0 pure_finish\n.va \"{}\" pure_finish\n",
            pure.deck_path()
        );
        let mixed_card = format!(
            "Xmixed p 0 init_barrier\n.va \"{}\" init_barrier\n",
            mixed.deck_path()
        );
        let cards = match placement {
            "before" => format!("{pure_card}{mixed_card}"),
            "after" => format!("{mixed_card}{pure_card}"),
            _ => mixed_card,
        };
        let netlist = Netlist::parse(&format!(
            "* initialization barrier\nV1 p 0 1\n{cards}.end\n"
        ))
        .unwrap();
        let outcome = engine.run_with_outcome(&NoAbort, |engine, signal| {
            engine.run_tran_with_abort(&netlist, 1e-6, 1e-7, signal)
        });
        if placement == "absent" {
            let error = outcome.expect_err("the control design must execute its non-settling loop");
            assert!(
                error.to_string().contains("never advance past tick 0"),
                "{error}"
            );
        } else {
            let SimulationOutcome::Finished {
                result: None,
                finish,
            } = outcome.unwrap()
            else {
                panic!("{placement}: initialization finish must precede the digital loop");
            };
            assert_eq!(finish.point, ModelFinishPoint::Initialization);
            assert_eq!(
                finish.instance,
                if placement == "same" {
                    "Xmixed"
                } else {
                    "Xfinish"
                }
            );
        }
    }
}

#[test]
fn mixed_analog_initialization_uses_the_resolved_deck_temperature() {
    use rspice_core::{NoAbort, SimulationOutcome};
    let model = ModelFile::new(
        "mixed_temperature",
        "module mixed_temperature(p,n); inout p,n; electrical p,n; reg q; initial q=0; analog initial if ($temperature>350) $finish(0); analog I(p,n)<+V(p,n); endmodule",
    );
    let engine = Engine::default();
    for temperature in [27, 100] {
        let netlist = Netlist::parse(&format!(
            "* temperature at initialization\n.temp {temperature}\nV1 p 0 1\nX1 p 0 mixed_temperature\n.va \"{}\" mixed_temperature\n.end\n", model.deck_path()
        )).unwrap();
        let outcome = engine
            .run_with_outcome(&NoAbort, |engine, signal| {
                engine.run_tran_with_abort(&netlist, 1e-9, 1e-10, signal)
            })
            .unwrap();
        if temperature == 100 {
            assert!(matches!(
                outcome,
                SimulationOutcome::Finished { result: None, .. }
            ));
        } else {
            assert!(matches!(outcome, SimulationOutcome::Completed(_)));
        }
    }
}

#[test]
fn unsupported_analog_control_reaches_the_engine_as_a_refusal() {
    for discrete in ["", "reg started; initial started=1;"] {
        for (task, statement) in [
            // `$error` cannot stop a run that initialization has not started;
            // in the analog block itself it runs, as `$fatal` and `$stop` do.
            ("$error", "analog initial $error(\"invalid\");"),
        ] {
            let model = ModelFile::new(
                "control_refusal",
                &format!(
                    "module control_refusal(p,n); inout p,n; electrical p,n; {discrete}\n{statement}\nanalog I(p,n)<+V(p,n); endmodule"
                ),
            );
            let deck = format!(
                "* model control cannot disappear at loading\nV1 p 0 1\nX1 p 0 control_refusal\n.va \"{}\" control_refusal\n.end\n",
                model.deck_path()
            );
            let netlist = Netlist::parse(&deck).unwrap();
            let engine = Engine::default();
            // Repeating the load must not replace a failed compile with a
            // cached numerical model that has lost its control statements.
            for _ in 0..2 {
                let error = engine
                    .run_tran(&netlist, 1e-6, 1e-7)
                    .unwrap_err()
                    .to_string();
                assert!(
                    error.contains(task) && error.contains("must stop the run"),
                    "{error}"
                );
                if discrete.is_empty() {
                    let error = engine.run_dc_op(&netlist).unwrap_err().to_string();
                    assert!(
                        error.contains(task) && error.contains("must stop the run"),
                        "{error}"
                    );
                }
            }
        }
    }
}

fn run(deck: &str, tstop: f64, max_step: f64) -> TransientResult {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, tstop, max_step)
        .expect("the deck runs");
    digital_trace_invariants::assert_one_digital_value_per_instant(&result, deck);
    result
}

fn error_for(deck: &str, tstop: f64, max_step: f64) -> String {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    Engine::new(SimulationConfig::default())
        .run_tran(&netlist, tstop, max_step)
        .err()
        .map(|error| error.to_string())
        .unwrap_or_else(|| panic!("the deck was expected to be refused, and ran"))
}

/// How many changes a boundary net's digital trace records.
///
/// The trace opens with the value the net held at time zero and then carries
/// one point per change, so the number of changes is one fewer than the number
/// of points. A net with no trace at all has not been recorded, which is a
/// different failure from a net that never moved, so this refuses rather than
/// answering zero.
fn digital_transitions(result: &TransientResult, net: &str) -> usize {
    let points = result
        .digital_trace_named(net)
        .unwrap_or_else(|| panic!("net '{net}' has no digital trace"));
    points.len().saturating_sub(1)
}

fn waveform(result: &TransientResult, node: &str) -> Vec<f64> {
    let index = result
        .node_index_named(node)
        .unwrap_or_else(|| panic!("node '{node}' is not in the result"));
    result
        .try_voltage_waveform(index)
        .expect("node index in range")
        .to_vec()
}

/// How many times a recorded waveform crosses a level going up.
///
/// Strictly above, because that is the A/D bridge's own tie-break: it asks
/// `voltage <= low` before it asks `voltage >= high`, so a sample sitting
/// exactly on a threshold reads as zero. With `in_low` and `in_high` equal —
/// which is what a supply-derived auto-bridge gives — that makes the bit one
/// exactly when the voltage is strictly above. Counting with `>=` here would
/// disagree with the bridge on the one sample that matters, the sine's own
/// starting value.
fn upward_crossings(samples: &[f64], threshold: f64) -> usize {
    let mut crossings = 0;
    let mut above = samples.first().is_some_and(|value| *value > threshold);
    for &value in samples.iter().skip(1) {
        let now_above = value > threshold;
        if now_above && !above {
            crossings += 1;
        }
        above = now_above;
    }
    crossings
}

// ---------------------------------------------------------------------------
// (a) An analog oscillator counted by a digital counter
// ---------------------------------------------------------------------------

/// Both halves, wired to each other through the boundary. The `analog` block is
/// a 1 kilohm resistor between `p` and `n`; `clk` is read across an A/D bridge
/// and the two flip-flops are driven by it; `q0` and `q1` are driven back out
/// across D/A bridges. Executing only the first would be a different circuit,
/// and executing only the second would not be a circuit at all.
const OSC_COUNTER: &str = r#"
`include "disciplines.vams"
module osc_counter(p, n, clk, q0, q1);
    inout p, n;
    electrical p, n;
    input clk;
    output q0, q1;
    wire clk;
    reg q0, q1;
    initial q0 = 1'b0;
    initial q1 = 1'b0;
    always @(posedge clk) q0 <= ~q0;
    always @(posedge q0) q1 <= ~q1;
    analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
"#;

#[test]
fn an_analog_oscillator_is_counted_by_the_digital_half_it_drives() {
    let model = ModelFile::new("osc_counter", OSC_COUNTER);
    let deck = format!(
        "* an analog oscillator clocking a counter across an a2d boundary\n\
         vosc clk 0 sin(1.65 1.65 100meg)\n\
         rload p 0 10k\n\
         x1 p 0 clk q0 q1 osc_counter\n\
         .va \"{}\" osc_counter\n\
         .tran 0.2n 95n\n\
         .end\n",
        model.deck_path()
    );

    let result = run(&deck, 95.0e-9, 0.2e-9);
    assert!(!result.time.is_empty(), "the run produced no timepoints");

    // The deck's supply is the default 3.3 V, so the A/D bridge switches at
    // half of it. That is the same threshold `add_planned_xspice_auto_bridge`
    // gives an auto-bridged node, which is the point: the boundary is not a
    // second set of numbers.
    let clock = waveform(&result, "clk");
    let cycles = upward_crossings(&clock, 1.65);
    // A 100 MHz sine starting at its mean and rising crosses that mean upward
    // once per 10 ns period, so ten times in the 95 ns run: at the first
    // timepoint after zero and then every 10 ns to 90 ns.
    assert_eq!(
        cycles, 10,
        "the oscillator completes ten cycles above the bridge threshold in 95 ns"
    );

    // Every up-crossing of the analog waveform is one posedge of the module's
    // `clk`, and every posedge toggles `q0`. If a rejected trial had leaked, or
    // a timepoint had been delivered to the digital wheel twice, this would be
    // larger than the cycle count rather than equal to it.
    assert_eq!(
        digital_transitions(&result, "q0"),
        cycles,
        "the counter's first stage must toggle once per analog cycle"
    );
    // And the second stage divides the first, so it toggles on `q0`'s rising
    // edges alone.
    assert_eq!(
        digital_transitions(&result, "q1"),
        cycles.div_ceil(2),
        "the counter's second stage must toggle once per two first-stage toggles"
    );
}

// ---------------------------------------------------------------------------
// (b) A digital clock divider driving an analog RC
// ---------------------------------------------------------------------------

/// A clock the module generates for itself, so the deck route's breakpoint seam
/// is what makes this run correctly: `always #5` schedules an activation five
/// nanoseconds ahead, `MixedSignalHost::next_event_time` reports it, and the
/// transient's breakpoint manager is what makes the stepper land on it.
const CLOCK_DIVIDER: &str = r#"
`include "disciplines.vams"
module clock_divider(p, n, qdiv);
    inout p, n;
    electrical p, n;
    output qdiv;
    reg clk, qdiv;
    initial clk = 1'b0;
    initial qdiv = 1'b0;
    always #5 clk = ~clk;
    always @(posedge clk) qdiv <= ~qdiv;
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;

fn divider_deck(model: &ModelFile) -> String {
    format!(
        "* a digital clock divider driving an analog RC across a d2a boundary\n\
         x1 p 0 qdiv clock_divider\n\
         rp p 0 1meg\n\
         r1 qdiv out 1k\n\
         c1 out 0 10p\n\
         .va \"{}\" clock_divider\n\
         .tran 1n 200n\n\
         .end\n",
        model.deck_path()
    )
}

#[test]
fn a_digital_divider_drives_the_analog_side_at_the_divided_frequency() {
    let model = ModelFile::new("clock_divider", CLOCK_DIVIDER);
    let result = run(&divider_deck(&model), 200.0e-9, 1.0e-9);

    // `always #5` toggles the internal clock every 5 ns, so its period is
    // 10 ns; `qdiv` toggles once per rising edge of it, so `qdiv`'s period is
    // 20 ns. Over 200 ns that is ten full divided cycles, which is twenty
    // toggles.
    assert_eq!(
        digital_transitions(&result, "qdiv"),
        20,
        "the divider must toggle once per 10 ns clock period over 200 ns"
    );

    // The digital trace's own timing is the proof of the divided frequency:
    // consecutive toggles are exactly one clock period apart, and the stepper
    // landed on each because the module's next event time became a breakpoint.
    let points = result
        .digital_trace_named("qdiv")
        .expect("the divider output has a digital trace");
    for pair in points.windows(2).skip(1) {
        let interval = pair[1].time - pair[0].time;
        assert!(
            (interval - 10.0e-9).abs() < 1.0e-12,
            "divided-clock toggles must be one 10 ns clock period apart, saw {interval:e} s \
             between {:e} and {:e}",
            pair[0].time,
            pair[1].time
        );
    }

    // The D/A bridge drives through a source resistance into an RC whose time
    // constant is comparable with the half period, so the analog node ramps.
    // A bridge that stepped instead would put every sample at one rail or the
    // other.
    let out = waveform(&result, "out");
    let low = out.iter().copied().fold(f64::INFINITY, f64::min);
    let high = out.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    assert!(
        high - low > 1.0,
        "the divided output must actually swing, saw {low} to {high}"
    );
    let midband = out
        .iter()
        .filter(|value| **value > low + 0.15 * (high - low) && **value < high - 0.15 * (high - low))
        .count();
    assert!(
        midband >= 10,
        "the RC must be caught mid-transition on many samples if the edge is a ramp, saw \
         {midband} of {}",
        out.len()
    );

    // And the analog node follows the divided period, not the clock's: it
    // crosses the mid level once per divided cycle.
    let analog_cycles = upward_crossings(&out, low + 0.5 * (high - low));
    assert_eq!(
        analog_cycles, 10,
        "the analog waveform must show one cycle per 20 ns divided period over 200 ns"
    );
}

// ---------------------------------------------------------------------------
// (c) A rejected step commits nothing
// ---------------------------------------------------------------------------

/// One run of the divider deck, with the number of timepoints its step
/// controller rejected.
///
/// `ConvergenceQuality::timestep_reductions` counts every rejected attempt,
/// truncation-error rejects among them; `lte_rejections` counts those alone.
fn run_divider_with_rejection_count(deck: &str, max_step: f64) -> (TransientResult, usize) {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let result = engine
        .run_tran(&netlist, 200.0e-9, max_step)
        .expect("the run completes");
    let rejections = engine.convergence_quality().timestep_reductions;
    (result, rejections)
}

#[test]
fn rejected_timepoints_leave_the_digital_half_exactly_where_they_found_it() {
    let model = ModelFile::new("clock_divider_rollback", CLOCK_DIVIDER);
    let deck = divider_deck(&model);

    // Two runs of one deck whose step controllers do very different amounts of
    // work. The coarse ceiling makes the controller propose steps it then has
    // to throw away; the fine one leaves it little to reject. Neither changes
    // the circuit or the module.
    // Ideal D/A jumps restart integration directly. A 1 ns ceiling can now
    // accept every point; the larger ceiling makes RC curvature force retries.
    let (coarse, coarse_rejections) = run_divider_with_rejection_count(&deck, 4.0e-9);
    let (fine, fine_rejections) = run_divider_with_rejection_count(&deck, 2.0e-11);

    assert!(
        coarse_rejections > 0,
        "this test is vacuous unless the coarse run actually rejected timepoints"
    );
    assert!(
        coarse_rejections >= fine_rejections * 4,
        "the two runs must differ substantially in how much they rejected, saw {coarse_rejections} \
         against {fine_rejections}"
    );
    assert!(
        fine.time.len() >= coarse.time.len() * 4,
        "the two runs must also differ substantially in which timepoints they kept, saw {} \
         against {}",
        coarse.time.len(),
        fine.time.len()
    );

    // The digital half is driven by its own time wheel, whose activations are
    // breakpoints the stepper lands on exactly. Which analog candidates were
    // tried and thrown away is therefore invisible to it — unless a rejected
    // trial left something behind. It cannot: every trial the solver opens for
    // a Newton evaluation is a probe that is rolled back before the stamp
    // returns, so a rejected timepoint never reached the module at all. If one
    // had, the difference of tens of rejections between these two runs would
    // put the divider tens of toggles apart.
    let coarse_points = coarse
        .digital_trace_named("qdiv")
        .expect("the coarse run traced the divider output");
    let fine_points = fine
        .digital_trace_named("qdiv")
        .expect("the fine run traced the divider output");
    assert_eq!(
        coarse_points.len(),
        fine_points.len(),
        "a rejected timepoint must not add or drop a digital transition"
    );
    for (coarse_point, fine_point) in coarse_points.iter().zip(fine_points) {
        assert_eq!(
            coarse_point.value, fine_point.value,
            "a rejected timepoint must not change what the boundary settled to"
        );
        assert!(
            (coarse_point.time - fine_point.time).abs() < 1.0e-15,
            "a rejected timepoint must not move a digital transition: {:e} against {:e}",
            coarse_point.time,
            fine_point.time
        );
    }
}

/// A process that forks three threads every cycle and joins them, so that
/// forked threads are always alive when the step controller throws a
/// timepoint away.
const FORK_PULSES: &str = r#"
`include "disciplines.vams"
module fork_pulses(p, n, q);
    inout p, n;
    electrical p, n;
    output q;
    reg q;
    initial begin
        q = 1'b0;
        forever begin
            fork
                #7 q = 1'b1;
                #12 q = 1'b0;
                begin #3; #6; end
            join
        end
    end
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;

/// Rollback mid-fork: rejected timepoints land while the forked threads wait
/// at their delays, and the digital half must come out of every one exactly
/// as it went in. Icarus 13 runs the same process with `q` rising at 7, 19,
/// ..., 199 ns and falling at 12, 24, ..., 192 ns: 33 transitions in 200 ns.
#[test]
fn rejected_timepoints_leave_forked_threads_exactly_where_they_found_them() {
    let model = ModelFile::new("fork_pulses_rollback", FORK_PULSES);
    let deck = format!(
        "* forked digital threads driving an analog RC across a d2a boundary\n\
         x1 p 0 q fork_pulses\n\
         rp p 0 1meg\n\
         r1 q out 1k\n\
         c1 out 0 10p\n\
         .va \"{}\" fork_pulses\n\
         .tran 1n 200n\n\
         .end\n",
        model.deck_path()
    );
    let (coarse, coarse_rejections) = run_divider_with_rejection_count(&deck, 4.0e-9);
    let (fine, _) = run_divider_with_rejection_count(&deck, 2.0e-11);
    assert!(
        coarse_rejections > 0,
        "this test is vacuous unless the coarse run actually rejected timepoints"
    );
    let coarse_points = coarse
        .digital_trace_named("q")
        .expect("the coarse run traced q");
    let fine_points = fine
        .digital_trace_named("q")
        .expect("the fine run traced q");
    assert_eq!(digital_transitions(&coarse, "q"), 33);
    assert_eq!(
        coarse_points.len(),
        fine_points.len(),
        "a rejected timepoint must not add or drop a transition of a forked thread"
    );
    for (coarse_point, fine_point) in coarse_points.iter().zip(fine_points) {
        assert_eq!(coarse_point.value, fine_point.value);
        assert!(
            (coarse_point.time - fine_point.time).abs() < 1.0e-15,
            "a rejected timepoint must not move a forked thread's write: {:e} against {:e}",
            coarse_point.time,
            fine_point.time
        );
    }
}

// ---------------------------------------------------------------------------
// (d) The analog-only module is untouched by any of this
// ---------------------------------------------------------------------------

const ANALOG_ONLY: &str = r#"
`include "disciplines.vams"
module analog_deck_route(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
"#;

#[test]
fn the_same_deck_shape_still_runs_when_the_module_is_analog_only() {
    // The control, and the inertness pin. `enable_ams` is now on for every
    // `.VERILOGA` include, so this module compiles through a compiler option it
    // did not use to see; its whole effect on a module with no digital content
    // is to skip a check that module passes, and this is where that is
    // observable rather than argued. The module's analog block *is* a 1 kilohm
    // resistor, so the trajectory it produces has to be the trajectory the
    // resistor produces, sample for sample.
    let model = ModelFile::new("analog", ANALOG_ONLY);
    let module_deck = format!(
        "* analog module deck route\n\
         v1 in 0 pulse(0 1 1n 1n 1n 10n 20n)\n\
         x1 in mid analog_deck_route\n\
         c1 mid 0 1n\n\
         rmid mid 0 10k\n\
         .va \"{}\" analog_deck_route\n\
         .tran 1n 60n\n\
         .end\n",
        model.deck_path()
    );
    let resistor_deck = "* the same circuit with the module written out\n\
         v1 in 0 pulse(0 1 1n 1n 1n 10n 20n)\n\
         x1 in mid 1k\n\
         c1 mid 0 1n\n\
         rmid mid 0 10k\n\
         .tran 1n 60n\n\
         .end\n"
        .replace("x1 in mid 1k", "r1 in mid 1k");

    let module_result = run(&module_deck, 60.0e-9, 1.0e-9);
    let resistor_result = run(&resistor_deck, 60.0e-9, 1.0e-9);

    assert!(
        module_result.digital_traces.is_empty(),
        "an analog-only module must not open a digital trace channel"
    );
    // The same timepoints, to rounding rather than to the bit. A deck with an
    // ordinary capacitor solves transient Newton in correction form (since
    // faaf0e809), where each device's current enters the residual as that
    // device assembles it: the resistor through the conductance matrix, the
    // module through its own evaluated contribution. The two sums round
    // differently even when the module's equation is written with the
    // resistor's own conductance, so a time can land an ulp or two apart. A
    // 64-epsilon relative band is far below the controller's minimum step at
    // every time this run reaches, so it cannot hide a different timepoint.
    assert_eq!(
        module_result.time.len(),
        resistor_result.time.len(),
        "the analog-only module must accept as many timepoints as its equivalent resistor does"
    );
    for (index, (module_time, resistor_time)) in module_result
        .time
        .iter()
        .zip(&resistor_result.time)
        .enumerate()
    {
        assert!(
            (module_time - resistor_time).abs() <= 64.0 * f64::EPSILON * resistor_time.abs(),
            "timepoint {index}: the analog-only module accepted {module_time:e} s where its \
             equivalent resistor accepted {resistor_time:e} s"
        );
    }
    let module_mid = waveform(&module_result, "mid");
    let resistor_mid = waveform(&resistor_result, "mid");
    assert_eq!(module_mid.len(), resistor_mid.len());
    for (index, (module_value, resistor_value)) in module_mid.iter().zip(&resistor_mid).enumerate()
    {
        assert!(
            (module_value - resistor_value).abs() < 1.0e-12,
            "sample {index}: the analog-only module gave {module_value} where its equivalent \
             resistor gave {resistor_value}"
        );
    }
}

// ---------------------------------------------------------------------------
// (e) A process sampling its module's own continuous net
// ---------------------------------------------------------------------------

/// Verilog-AMS LRM 2.4 section 7.3.3's sampler, in a deck.
///
/// The clause's own example is `always @(posedge clk) out = V(in);`, and this
/// is it with a threshold: the process wakes on a clock edge that arrives
/// across an A/D bridge and reads the module's own analog terminal. Nothing
/// leaves the module to carry that value — there is no second X-card, no
/// bridge on `p`, and no deck node between the two halves. The coupling is the
/// language's.
const SAMPLER: &str = r#"
`include "disciplines.vams"
module tracker(p, n, clk, q);
    inout p, n;
    electrical p, n;
    input clk;
    output q;
    wire clk;
    reg q;
    initial q = 1'b0;
    always @(posedge clk) q <= (V(p, n) > 1.0);
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;

#[test]
fn a_process_samples_its_modules_own_analog_terminal_at_the_edge_that_woke_it() {
    let model = ModelFile::new("tracker", SAMPLER);
    // A ramp from 0 V to 2 V over 100 ns, so the 1 V threshold is at 50 ns,
    // and two clock edges that straddle it: one at 20 ns where the ramp is at
    // 0.4 V, one at 60 ns where it is at 1.2 V.
    let deck = format!(
        "* a process sampling its own module's analog terminal\n\
         vin p 0 pwl(0 0 100n 2.0)\n\
         vclk clk 0 pulse(0 3.3 20n 0.1n 0.1n 10n 40n)\n\
         x1 p 0 clk qs tracker\n\
         rq qs 0 10k\n\
         .va \"{}\" tracker\n\
         .tran 0.2n 100n\n\
         .end\n",
        model.deck_path()
    );

    let result = run(&deck, 100.0e-9, 0.2e-9);

    // One transition, and only one: the first edge sampled 0.4 V and wrote the
    // zero `q` already held, the second sampled 1.2 V and wrote one. A probe
    // that read a stale sample, or the same sample twice, would give a
    // different count — zero if it never crossed, two if it crossed back.
    assert_eq!(
        digital_transitions(&result, "qs"),
        1,
        "the sampler crosses its threshold exactly once between the two clock edges"
    );

    let points = result
        .digital_trace_named("qs")
        .expect("the sampled output has a digital trace");
    let transition = points.last().expect("the trace records the transition");

    // The value the process read is the converged solution at the timepoint
    // the edge was detected in, not the one before it — the host refreshes the
    // probe bank from the same candidate its A/D bridges sample, and does it
    // before publishing the transition that wakes the process. So the write
    // lands in the clock edge's own tick.
    //
    // The clock crosses the A/D threshold of 1.65 V half way up a 0.1 ns rise
    // that starts at 60 ns, so the edge is at 60.05 ns and its tick is 60 ns.
    // A sample taken from the *previous* accepted timepoint instead would put
    // this a whole clock period later, at 100 ns, which is what this bound
    // separates.
    assert!(
        (transition.time - 60.0e-9).abs() < 1.0e-9,
        "the sampled write must land at the clock edge that woke it, saw {:e} s",
        transition.time
    );
}

// ---------------------------------------------------------------------------
// What the route still refuses, and by name
// ---------------------------------------------------------------------------

const BIDIRECTIONAL: &str = r#"
`include "disciplines.vams"
module bidi_mixed(p, n, io);
    inout p, n;
    electrical p, n;
    inout io;
    reg io;
    initial io = 1'b0;
    always #5 io = ~io;
    analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
"#;

#[test]
fn a_bidirectional_variable_port_is_refused() {
    let model = ModelFile::new("bidi", BIDIRECTIONAL);
    let deck = format!(
        "* a bidirectional discrete boundary\n\
         x1 p 0 io bidi_mixed\n\
         rp p 0 1meg\n\
         rio io 0 1k\n\
         .va \"{}\" bidi_mixed\n\
         .tran 1n 20n\n\
         .end\n",
        model.deck_path()
    );
    let error = error_for(&deck, 20.0e-9, 1.0e-9);
    let lowered = error.to_lowercase();
    assert!(
        (lowered.contains("inout") || lowered.contains("bidirectional")) && lowered.contains("io"),
        "the refusal must name the shape and the port: {error}"
    );
}

const VECTOR_PORT: &str = r#"
`include "disciplines.vams"
module vector_mixed(p, n, count);
    inout p, n;
    electrical p, n;
    output [1:0] count;
    reg [1:0] count;
    initial count = 2'b00;
    always #5 count = count + 2'b01;
    analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
"#;

/// The deck a two-bit boundary port needs: one node per bit, declared MSB
/// first, which is the order `rspice-ui`'s netlister emits a vector pin's
/// formals in and the order the declaration lists its members in.
fn vector_deck(model: &ModelFile, saves: &str) -> String {
    format!(
        "* a two-bit discrete boundary, one deck node per bit\n\
         x1 p 0 count#1 count#0 vector_mixed\n\
         rp p 0 1meg\n\
         {saves}\
         .va \"{}\" vector_mixed\n\
         .tran 1n 40n\n\
         .end\n",
        model.deck_path()
    )
}

/// The times a boundary net's recorded history changes at, excluding the
/// opening point every trace carries.
fn change_times(result: &TransientResult, net: &str) -> Vec<f64> {
    result
        .digital_trace_named(net)
        .unwrap_or_else(|| panic!("net '{net}' has no digital trace"))
        .iter()
        .skip(1)
        .map(|point| point.time)
        .collect()
}

/// **A vector discrete port is one net per bit, and the declaration says the
/// bits are one word.**
///
/// The deck has no spelling for a vector: a node list is flat, so an N-bit
/// boundary is N nodes and each is its own recordable conductor. What would
/// otherwise be lost — that those N nodes are one port of one module, with the
/// range its author wrote — is exactly what the bus declaration carries, and
/// this pins both halves: the members are bridged and recorded, and the
/// declaration names them MSB first under the instance's own name.
#[test]
fn a_vector_discrete_port_bridges_one_net_per_bit() {
    let model = ModelFile::new("vector", VECTOR_PORT);
    let result = run(&vector_deck(&model, ""), 40.0e-9, 1.0e-9);

    assert_eq!(
        result.digital_buses.len(),
        1,
        "one vector boundary port declares one bus, saw {:?}",
        result.digital_buses
    );
    let bus = &result.digital_buses[0];
    assert_eq!(bus.name, "COUNT");
    assert_eq!((bus.msb, bus.lsb), (1, 0));
    assert_eq!(
        bus.members,
        vec!["COUNT#1".to_string(), "COUNT#0".to_string()],
        "members are the deck nodes, in the engine's own spelling, declared MSB first"
    );
    assert_eq!(bus.source, DigitalBusSource::Engine);

    // `always #5 count = count + 2'b01` steps the whole vector every five
    // nanoseconds, and a whole-vector step is one bus event: bit zero moves at
    // every step and bit one at every other one, so bit one's change times are
    // a subset of bit zero's and both land on the five-nanosecond grid.
    let low = change_times(&result, "count#0");
    let high = change_times(&result, "count#1");
    assert!(
        low.len() >= 6,
        "the counter must run for this to test anything, saw {low:?}"
    );
    for time in low.iter().chain(&high) {
        let ticks = time * 1.0e9 / 5.0;
        assert!(
            (ticks - ticks.round()).abs() < 1.0e-6,
            "a count transition landed at t={time:e}, off the #5 grid"
        );
    }
    for time in &high {
        assert!(
            low.iter()
                .any(|candidate| (candidate - time).abs() < 1.0e-15),
            "bit one changed at t={time:e} with no co-timed change of bit zero; a vector port \
             publishes as one transition, so every bit that moves moves at one instant"
        );
    }
    assert_eq!(
        high.len(),
        low.len() / 2,
        "bit one must carry every second step of the count: bit zero {low:?}, bit one {high:?}"
    );
}

const VECTOR_READER: &str = r#"
`include "disciplines.vams"
module vector_reader(p, n, mode);
    inout p, n;
    electrical p, n;
    input [1:0] mode;
    logic mode;
    analog I(p, n) <+ (1m + (mode[1] ? 2m : 0.0) + (mode[0] ? 1m : 0.0)) * V(p, n);
endmodule
"#;

/// **Two vector ports meeting on the same bits declare one bus.**
///
/// A bus is a net, not a port: the counter's `count[1:0]` and the reader's
/// `mode[1:0]` on the same two deck nodes are one word on one set of
/// conductors. A conductor in two declarations has no single bit order, and
/// every route that carries a bus table refuses one that claims a member
/// twice, so the run whose ports both declared it published no event history
/// at all on the prepared route and failed its VCD export. The first port in
/// instantiation order declares the bus; the bits keep their own traces.
#[test]
fn two_vector_ports_on_the_same_bits_declare_one_bus() {
    let counter = ModelFile::new("vector", VECTOR_PORT);
    let reader = ModelFile::new("vector_reader", VECTOR_READER);
    let deck = format!(
        "* a counter's two bits read by a second module's vector port\n\
         x1 p 0 count#1 count#0 vector_mixed\n\
         x2 q 0 count#1 count#0 vector_reader\n\
         rp p 0 1meg\n\
         vq a 0 1\n\
         rq a q 1k\n\
         .va \"{}\" vector_mixed\n\
         .va \"{}\" vector_reader\n\
         .tran 1n 20n\n\
         .end\n",
        counter.deck_path(),
        reader.deck_path()
    );
    let result = run(&deck, 20.0e-9, 1.0e-9);

    assert_eq!(
        result
            .digital_buses
            .iter()
            .map(|bus| (bus.name.as_str(), bus.members.clone()))
            .collect::<Vec<_>>(),
        [("COUNT", vec!["COUNT#1".to_string(), "COUNT#0".to_string()])],
        "one bus over the shared bits, declared by the first port"
    );
    rspice_core::engine::validate_digital_bus_table(
        &result.digital_buses,
        result
            .digital_traces
            .iter()
            .map(|trace| trace.node_name.as_str()),
    )
    .expect("the bus table a run publishes is one every route accepts");
    assert!(change_times(&result, "count#0").len() >= 3);
    assert!(!change_times(&result, "count#1").is_empty());
}

/// An analog net bus on a port takes one deck node per member, leading index
/// first, as a vector port does (IEEE 1364-2005 section 12.3.9: the port's
/// MSB meets the connection's first position). `p[1]` is 2k to ground and
/// `p[0]` 1k, so behind a 1k upper leg the first node reads 2/3 and the second
/// 1/2; a swapped or dropped member reads otherwise. The same holds with a
/// discrete half added, and for a child whose bus port its parent connects by
/// concatenation.
#[test]
fn an_analog_bus_port_takes_one_deck_node_per_member() {
    const LAWS: &str = "analog begin I(p[0], n) <+ k * V(p[0], n) / 1k; \
                        I(p[1], n) <+ k * V(p[1], n) / 2k; end";
    let analog = format!(
        "`include \"disciplines.vams\"\n\
         module bus(p, n); inout [1:0] p; inout n; electrical [1:0] p; electrical n;\n\
         \x20 localparam real k = 1.0;\n  {LAWS}\nendmodule\n"
    );
    let mixed = format!(
        "`include \"disciplines.vams\"\n\
         module bus(p, n); inout [1:0] p; inout n; electrical [1:0] p; electrical n;\n\
         \x20 integer k; initial k = 1;\n  {LAWS}\nendmodule\n"
    );
    let nested = format!(
        "`include \"disciplines.vams\"\n\
         module leaf(p, n); inout [1:0] p; inout n; electrical [1:0] p; electrical n;\n\
         \x20 localparam real k = 1.0;\n  {LAWS}\nendmodule\n\
         module bus(a, b, n); inout a, b, n; electrical a, b, n; leaf u({{a, b}}, n); endmodule\n"
    );
    for (label, source) in [("analog", analog), ("mixed", mixed), ("nested", nested)] {
        let model = ModelFile::new(&format!("bus_{label}"), &source);
        let deck = format!(
            "* an analog bus port\nv1 in 0 dc 1\nr1 in a 1k\nr2 in b 1k\nx1 a b 0 bus\n\
             .va \"{}\" module=bus\n.op\n.end\n",
            model.deck_path()
        );
        let netlist = Netlist::parse(&deck).expect("the deck parses");
        let result = Engine::new(SimulationConfig::default())
            .run_dc_op(&netlist)
            .unwrap_or_else(|error| panic!("{label}: the operating point must solve: {error}"));
        for (node, expected) in [("a", 2.0 / 3.0), ("b", 0.5)] {
            let voltage = result
                .try_voltage_named(node)
                .unwrap_or_else(|| panic!("{label}: node {node} is absent"));
            assert!(
                (voltage - expected).abs() < 1e-9,
                "{label}: V({node}) is {voltage}, expected {expected}"
            );
        }
    }
}

#[test]
fn a_named_block_counter_keeps_its_state_through_the_engine_route() {
    let local_source = VECTOR_PORT.replace(
        "always #5 count = count + 2'b01;",
        "always #5 begin : accumulator\n\
         reg [1:0] saved = 2'b00;\n\
         saved = saved + 2'b01;\n\
         count = saved;\n\
         end",
    );
    let reference = ModelFile::new("module_counter", VECTOR_PORT);
    let local = ModelFile::new("block_counter", &local_source);
    let expected = run(&vector_deck(&reference, ""), 40.0e-9, 1.0e-9);
    for max_step in [1.0e-9, 0.2e-9] {
        let actual = run(&vector_deck(&local, ""), 40.0e-9, max_step);
        for net in ["count#0", "count#1"] {
            let trace = |result: &TransientResult| {
                result
                    .digital_trace_named(net)
                    .expect("counter trace")
                    .iter()
                    .map(|point| (point.time, point.value))
                    .collect::<Vec<_>>()
            };
            assert_eq!(trace(&actual), trace(&expected), "{net}, step {max_step}");
        }
    }
}

#[test]
fn a_vector_discrete_port_refuses_a_deck_that_names_one_node_for_it() {
    let model = ModelFile::new("vector_short", VECTOR_PORT);
    let deck = format!(
        "* a two-bit discrete boundary onto a single deck node\n\
         x1 p 0 count vector_mixed\n\
         rp p 0 1meg\n\
         .va \"{}\" vector_mixed\n\
         .tran 1n 20n\n\
         .end\n",
        model.deck_path()
    );
    let error = error_for(&deck, 20.0e-9, 1.0e-9);
    let lowered = error.to_lowercase();
    assert!(
        lowered.contains("needing 4 nodes") && lowered.contains("one net per bit"),
        "the refusal must say how many nodes the boundary needs and why: {error}"
    );
}

/// An `input` port its module drives is coerced to `inout` (IEEE 1364-2005
/// section 12.3.8), and a deck node would put a one-way converter on it: the
/// boundary refuses it by name rather than convert it one way.
#[test]
fn a_coerced_input_port_on_a_deck_node_is_refused() {
    let model = ModelFile::new(
        "coerced_input",
        r#"
`include "disciplines.vams"
module coerced_mixed(p, n, d);
    inout p, n;
    electrical p, n;
    input d;
    wire d;
    assign d = 1'b1;
    analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
"#,
    );
    let deck = format!(
        "* an input port its module drives, on a deck node\n\
         x1 p 0 d coerced_mixed\n\
         rp p 0 1meg\n\
         rd d 0 1k\n\
         .va \"{}\" coerced_mixed\n\
         .tran 1n 20n\n\
         .end\n",
        model.deck_path()
    );
    let error = error_for(&deck, 20.0e-9, 1.0e-9);
    assert!(
        error.contains("`input` port 'd'")
            && error.contains("12.3.8")
            && error.contains("bidirectional converter"),
        "{error}"
    );
}

/// **Selecting one member retains the whole bus.**
///
/// A declaration whose member has no trace cannot say what the bus held, so
/// retention is per bus rather than per node — the rule `TransientCapturePlan`
/// applies, seen from a deck.
#[test]
fn saving_one_bus_member_retains_every_member() {
    let model = ModelFile::new("vector_save", VECTOR_PORT);
    let result = run(&vector_deck(&model, ".save count#0\n"), 40.0e-9, 1.0e-9);
    assert_eq!(
        result.digital_buses.len(),
        1,
        "the saved member's bus must still be declared, saw {:?}",
        result.digital_buses
    );
    assert!(
        result.digital_trace_named("count#1").is_some(),
        "'.save count#0' selected one member; the other must be retained with it, traces are {:?}",
        result
            .digital_traces
            .iter()
            .map(|trace| trace.node_name.as_str())
            .collect::<Vec<_>>()
    );
}

/// The value `points` holds at `at`: the last event at or before it.
fn state_at(points: &[rspice_core::engine::DigitalTracePoint], at: f64) -> Logic {
    points
        .iter()
        .rev()
        .find(|point| point.time <= at)
        .map(|point| point.value.state)
        .expect("a value at the time")
}

/// The voltage `node` holds at `at`: the last accepted point at or before it.
fn volts_at(result: &TransientResult, node: &str, at: f64) -> f64 {
    let index = result.time.iter().rposition(|time| *time <= at).unwrap();
    waveform(result, node)[index]
}

/// The divider's `qdiv` drives a net that a `d_inverter` reads and a 1k
/// resistor loads. The net splits: the inverter stays on the digital segment
/// and reads the divider itself, and one D/A in front of the resistor serves
/// the analog side. The divider toggles `qdiv` at 5, 15 and 25 ns from 0, so
/// the inverter answers exactly its 1 ns delay later, and the resistor sits
/// at the D/A's high level, supply * 1000 / 1020, while `qdiv` is One and at
/// 0 V while it is Zero. Card order changes none of it.
#[test]
fn a_module_output_on_a_net_a_code_model_and_a_resistor_read_splits_the_net() {
    use rspice_core::circuit::ConverterKind;

    let model = ModelFile::new("split_event_net", CLOCK_DIVIDER);
    let mut previous: Option<Vec<f64>> = None;
    for mixed_first in [false, true] {
        let mixed = "x1 p 0 qdiv clock_divider";
        let inverter = "a_inv qdiv qbar inv";
        let cards = if mixed_first {
            format!("{mixed}\n{inverter}")
        } else {
            format!("{inverter}\n{mixed}")
        };
        let deck = format!(
            "* a module output that a code model and a resistor read\n\
             {cards}\n\
             .model inv d_inverter (rise_delay=1n fall_delay=1n)\n\
             rp p 0 1meg\n\
             rqdiv qdiv 0 1k\n\
             .va \"{}\" clock_divider\n\
             .end\n",
            model.deck_path()
        );
        let netlist = Netlist::parse(&deck).unwrap();
        let circuit = Engine::default()
            .build_circuit(&netlist)
            .unwrap_or_else(|error| panic!("the net splits: {error}"));
        let insertions = circuit.converter_insertions();
        assert_eq!(insertions.len(), 1, "one converter: {insertions:?}");
        assert_eq!(insertions[0].kind, ConverterKind::D2a, "{insertions:?}");
        let high = insertions[0].supply.as_ref().expect("a supply").level * 1000.0 / 1020.0;

        let result = run(&deck, 40.0e-9, 0.1e-9);
        let qbar = result
            .digital_trace_named("qbar")
            .expect("the inverter output has a trace");
        let mut volts = Vec::new();
        for (at, divider) in [
            (10.0e-9, Logic::One),
            (20.0e-9, Logic::Zero),
            (30.0e-9, Logic::One),
        ] {
            let inverted = match divider {
                Logic::One => Logic::Zero,
                _ => Logic::One,
            };
            let value = volts_at(&result, "qdiv", at);
            println!(
                "ATTRIBUTE mixed_first={mixed_first} at={at:e} qbar={:?} v(qdiv)={value:.9}",
                state_at(qbar, at)
            );
            assert_eq!(
                state_at(qbar, at),
                inverted,
                "the inverter reads qdiv at {at:e}"
            );
            let level = if divider == Logic::One { high } else { 0.0 };
            assert!(
                (value - level).abs() < 1.0e-6,
                "the D/A holds the resistor at {level} V at {at:e}, got {value}"
            );
            volts.push(value);
        }
        // Each toggle of the divider at 5 + 10k ns reaches the inverter's
        // output exactly its 1 ns delay later: it reads the segment, not the
        // converter's ramp and a threshold.
        for (index, point) in qbar.iter().filter(|point| point.time > 0.0).enumerate() {
            let expected = 6.0e-9 + 10.0e-9 * index as f64;
            assert!(
                (point.time - expected).abs() < 1.0e-15,
                "the inverter's edge {index} lands at {expected:e}, got {:e}",
                point.time
            );
        }
        if let Some(previous) = &previous {
            assert_eq!(previous, &volts, "card order changes nothing");
        }
        previous = Some(volts);
    }
}

/// A module that only reads the net: an `adc_bridge` drives `d` from a 1 V
/// step, a 1k resistor loads it, and the module's `q` follows `d` with no
/// delay. The code model is the segment's only driver, so the D/A in front of
/// the resistor reads it, and the module reads it on the segment: `q`'s
/// edges are `d`'s edges, and both resistors sit at the D/A's high level once
/// the bridge reads the step.
#[test]
fn a_module_input_on_a_net_a_code_model_drives_and_a_resistor_reads_splits_the_net() {
    let model = ModelFile::new(
        "split_follower",
        r#"
`include "disciplines.vams"
module follower(d, q);
    input d;
    output q;
    reg q;
    initial q = 1'b0;
    always @(d) q = d;
endmodule
"#,
    );
    let deck = format!(
        "* a code model drives a net a module and a resistor read\n\
         vin in 0 pulse(0 1 10n 1n 1n 20n 60n)\n\
         a_adc [in] [d] adc\n\
         .model adc adc_bridge (in_low=0.4 in_high=0.6)\n\
         x1 d q follower\n\
         rd d 0 1k\n\
         rq q 0 1k\n\
         .va \"{}\" follower\n\
         .end\n",
        model.deck_path()
    );
    let netlist = Netlist::parse(&deck).unwrap();
    let circuit = Engine::default()
        .build_circuit(&netlist)
        .unwrap_or_else(|error| panic!("the net splits: {error}"));
    let insertions = circuit.converter_insertions();
    println!("ATTRIBUTE insertions={insertions:?}");
    assert_eq!(insertions.len(), 2, "one D/A per net: {insertions:?}");
    let high = insertions[0].supply.as_ref().expect("a supply").level * 1000.0 / 1020.0;

    let result = run(&deck, 50.0e-9, 0.1e-9);
    let d = result.digital_trace_named("d").expect("d has a trace");
    let q = result.digital_trace_named("q").expect("q has a trace");
    let changes = |points: &[rspice_core::engine::DigitalTracePoint]| {
        let mut changes = Vec::new();
        let mut last = None;
        for point in points {
            if last != Some(point.value.state) {
                changes.push((point.time, point.value.state));
            }
            last = Some(point.value.state);
        }
        changes
    };
    println!("ATTRIBUTE d={:?} q={:?}", changes(d), changes(q));
    let rises: Vec<f64> = changes(d)
        .into_iter()
        .filter(|(time, state)| *time > 0.0 && *state == Logic::One)
        .map(|(time, _)| time)
        .collect();
    assert_eq!(
        rises.len(),
        1,
        "the bridge reads one rising step: {:?}",
        changes(d)
    );
    assert_eq!(
        changes(d)
            .into_iter()
            .filter(|(time, _)| *time > 0.0)
            .collect::<Vec<_>>(),
        changes(q)
            .into_iter()
            .filter(|(time, _)| *time > 0.0)
            .collect::<Vec<_>>(),
        "the module reads d on the segment, so q changes when d does"
    );
    for node in ["d", "q"] {
        let value = volts_at(&result, node, 25.0e-9);
        println!("ATTRIBUTE v({node})@25ns={value:.9}");
        assert!(
            (value - high).abs() < 1.0e-6,
            "the D/A holds {node}'s resistor at {high} V, got {value}"
        );
    }
}

/// A net that the divider and an `adc_bridge` both drive, a `d_inverter`
/// reads and a 1k resistor loads. Verilog-AMS resolves the drivers on the
/// digital segment first (IEEE 1364-2005 table 4-1: a strong 0 against a
/// strong 1 is `x`), and the one D/A in front of the resistor converts the
/// resolved value. The divider toggles `qdiv` at 5, 15, 25 and 35 ns from 0;
/// the bridge reads a step that crosses its `in_high` at 18.6 ns. So the net
/// is 0, x, 0, x, 1, x over those intervals: the inverter reads the same
/// value (`x` reads as `x`), and the resistor sits at 0 V, the D/A's `vx`
/// (midway, behind its strong resistance) and its high level. Card order
/// changes none of it. The net's trace holds the resolved value too; the
/// divider's `qdiv` is a `reg`, which keeps its own.
#[test]
fn a_net_a_module_and_a_code_model_both_drive_resolves_before_its_converter() {
    use rspice_core::circuit::ConverterKind;

    let model = ModelFile::new("shared_event_net", CLOCK_DIVIDER);
    let mut previous: Option<Vec<f64>> = None;
    for mixed_first in [false, true] {
        let mixed = "x1 p 0 qdiv clock_divider";
        let adc = "a_adc [in] [qdiv] adc";
        let cards = if mixed_first {
            format!("{mixed}\n{adc}")
        } else {
            format!("{adc}\n{mixed}")
        };
        let deck = format!(
            "* a module and a code model drive one loaded net\n\
             vin in 0 pulse(0 1 18n 1n 1n 100n 200n)\n\
             r1 in 0 1k\n\
             {cards}\n\
             a_inv qdiv qbar inv\n\
             .model adc adc_bridge (in_low=0.4 in_high=0.6)\n\
             .model inv d_inverter (rise_delay=1n fall_delay=1n)\n\
             rp p 0 1meg\n\
             rqdiv qdiv 0 1k\n\
             .va \"{}\" clock_divider\n\
             .end\n",
            model.deck_path()
        );
        let netlist = Netlist::parse(&deck).unwrap();
        let circuit = Engine::default()
            .build_circuit(&netlist)
            .unwrap_or_else(|error| panic!("the net resolves before its converter: {error}"));
        let insertions = circuit.converter_insertions();
        assert_eq!(insertions.len(), 1, "one converter: {insertions:?}");
        assert_eq!(insertions[0].kind, ConverterKind::D2a, "{insertions:?}");
        let supply = insertions[0].supply.as_ref().expect("a supply").level;
        let high = supply * 1000.0 / 1020.0;

        let result = run(&deck, 40.0e-9, 0.1e-9);
        let qbar = result
            .digital_trace_named("qbar")
            .expect("the inverter output has a trace");
        let net_trace = result
            .digital_trace_named("qdiv")
            .expect("the shared net has a trace");
        let mut volts = Vec::new();
        for (at, net) in [
            (3.0e-9, Logic::Zero),
            (10.0e-9, Logic::Unknown),
            (17.0e-9, Logic::Zero),
            (22.0e-9, Logic::Unknown),
            (30.0e-9, Logic::One),
            (38.0e-9, Logic::Unknown),
        ] {
            let value = volts_at(&result, "qdiv", at);
            println!(
                "ATTRIBUTE mixed_first={mixed_first} at={at:e} qbar={:?} v(qdiv)={value:.9}",
                state_at(qbar, at)
            );
            assert_eq!(
                state_at(net_trace, at),
                net,
                "the net's trace holds its resolved value, not the divider's reg, at {at:e}"
            );
            let inverted = match net {
                Logic::Zero => Logic::One,
                Logic::One => Logic::Zero,
                _ => Logic::Unknown,
            };
            assert_eq!(
                state_at(qbar, at),
                inverted,
                "the inverter reads the resolved net at {at:e}"
            );
            let level = match net {
                Logic::Zero => 0.0,
                Logic::One => high,
                _ => high / 2.0,
            };
            assert!(
                (value - level).abs() < 1.0e-6,
                "the D/A converts the resolved {net:?} into {level} V at {at:e}, got {value}"
            );
            volts.push(value);
        }
        if let Some(previous) = &previous {
            assert_eq!(previous, &volts, "card order changes nothing");
        }
        previous = Some(volts);
    }
}

/// An inout port the module releases and drives, on a net an `adc_bridge`
/// also drives and a 1k pull-up to 2 V loads, converted against a 3.3 V
/// `vcc` so a driven 1 and a released net differ. The bidirectional converter's
/// driving half converts every other driver of the net resolved together:
/// the bridge alone while the port is released, the contention `x` while
/// both drive opposite values, and the agreed 1 once they agree. The port
/// releases until 10 ns, drives 1 until 20 ns, 0 until 30 ns and releases
/// again; the bridge reads a step crossing its `in_high` at 16.6 ns.
#[test]
fn an_inout_port_on_a_net_a_code_model_drives_converts_the_resolved_net() {
    use rspice_core::circuit::ConverterKind;

    let model = ModelFile::new(
        "split_pad",
        r#"
`include "disciplines.vams"
module pad(io);
    inout io;
    reg d;
    assign io = d;
    initial begin
        d = 1'bz;
        #10 d = 1'b1;
        #10 d = 1'b0;
        #10 d = 1'bz;
    end
endmodule
"#,
    );
    let deck = format!(
        "* an inout port and a code model drive one loaded net\n\
         vin in 0 pulse(0 1 16n 1n 1n 100n 200n)\n\
         r1 in 0 1k\n\
         a_adc [in] [io] adc\n\
         .model adc adc_bridge (in_low=0.4 in_high=0.6)\n\
         x1 io pad\n\
         vpu pu 0 2\n\
         rio io pu 1k\n\
         .param vcc=3.3\n\
         .va \"{}\" pad\n\
         .end\n",
        model.deck_path()
    );
    let netlist = Netlist::parse(&deck).unwrap();
    let circuit = Engine::default()
        .build_circuit(&netlist)
        .unwrap_or_else(|error| panic!("the net resolves before its converter: {error}"));
    let insertions = circuit.converter_insertions();
    assert_eq!(insertions.len(), 1, "one converter: {insertions:?}");
    assert_eq!(insertions[0].kind, ConverterKind::Bidir, "{insertions:?}");
    let supply = insertions[0].supply.as_ref().expect("a supply").level;
    // The converter's strong 20 ohm against the 1k pull-up to 2 V.
    let behind = |level: f64| (level * 1000.0 + 2.0 * 20.0) / 1020.0;

    let result = run(&deck, 40.0e-9, 0.1e-9);
    for (at, net) in [
        (5.0e-9, Logic::Zero),
        (13.0e-9, Logic::Unknown),
        (18.5e-9, Logic::One),
        (25.0e-9, Logic::Unknown),
        (35.0e-9, Logic::One),
    ] {
        let value = volts_at(&result, "io", at);
        println!("ATTRIBUTE at={at:e} v(io)={value:.9}");
        let level = match net {
            Logic::Zero => behind(0.0),
            Logic::One => behind(supply),
            _ => behind(supply / 2.0),
        };
        assert!(
            (value - level).abs() < 1.0e-6,
            "the converter drives the resolved {net:?} as {level} V at {at:e}, got {value}"
        );
    }
}

/// The one split a loaded net cannot take: the module's port is four-state
/// and the code model on the net reads real values, so the net holds no one
/// value a converter could carry. The refusal names the instance, the port,
/// the node, both domains and why, the same in either card order.
#[test]
fn a_discrete_port_meeting_unlike_event_domains_on_a_loaded_net_is_refused() {
    let model = ModelFile::new("shared_event_net", CLOCK_DIVIDER);
    let mut previous_error = None;
    for mixed_first in [false, true] {
        let mixed = "x1 p 0 qdiv clock_divider";
        let real = "a_real qdiv observed rg";
        let cards = if mixed_first {
            format!("{mixed}\n{real}")
        } else {
            format!("{real}\n{mixed}")
        };
        let deck = format!(
            "* unlike event domains on a loaded net\n\
             vin in 0 dc 1\n\
             r1 in 0 1k\n\
             {cards}\n\
             .model rg real_gain\n\
             rp p 0 1meg\n\
             rqdiv qdiv 0 1k\n\
             .va \"{}\" clock_divider\n\
             .end\n",
            model.deck_path()
        );
        let netlist = Netlist::parse(&deck).unwrap();
        let error = Engine::default()
            .build_circuit(&netlist)
            .unwrap_err()
            .to_string();
        let lowered = error.to_lowercase();
        for fragment in [
            "'x1'",
            "'qdiv'",
            "four-state",
            "real-valued event-driven",
            "unlike event domains",
        ] {
            assert!(
                lowered.contains(fragment),
                "the refusal names {fragment}: {error}"
            );
        }
        // The refusal is located at the X card, whose line moves with the
        // card order; everything after the location is the contract.
        let (located, contract) = error
            .split_once(": ")
            .expect("an elaboration refusal has a location prefix");
        assert!(
            located.starts_with("Elaboration error at "),
            "the refusal names the card that wrote x1: {error}"
        );
        let contract = contract.to_owned();
        if let Some(previous) = previous_error {
            assert_eq!(
                contract, previous,
                "card order must not change the connection contract"
            );
        }
        previous_error = Some(contract);
    }
}

#[test]
fn a_digital_only_module_drives_its_analog_boundary() {
    let model = ModelFile::new(
        "digital_only",
        "module digital_only(q); output q; reg q; initial q=1'b1; endmodule",
    );
    let netlist = Netlist::parse(&format!(
        "* digital-only Verilog device\n.param vcc=3.3\nX1 out digital_only\nR1 out 0 1k\n.va \"{}\" digital_only\n.end\n",
        model.deck_path(),
    )).unwrap();
    let result = Engine::default().run_tran(&netlist, 2e-9, 1e-10).unwrap();
    let output = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .unwrap();
    let expected = 3.3 * 1000.0 / (1000.0 + 20.0);
    assert!(!result.time.is_empty());
    for &voltage in &result.voltages[output] {
        assert!(
            (voltage - expected).abs() < 1e-9,
            "the 20-ohm D/A source must drive the 1-kohm load: {voltage}"
        );
    }
}

/// The same boundary with nothing on it at all.
///
/// A load is a load, not a licence: the D/A source is the net's only driver in
/// both decks, so removing the divider must move the answer from the divided
/// level to the open-circuit one and nowhere else. This is the twin that the
/// unloaded-output defect failed — the net lost its bridge, kept its row, and
/// read 0 V — so it is the one that says the deck's load no longer decides
/// whether the boundary exists.
#[test]
fn an_unloaded_digital_only_module_drives_its_analog_boundary() {
    let model = ModelFile::new(
        "digital_only_open",
        "module digital_only_open(q); output q; reg q; initial q=1'b1; endmodule",
    );
    let netlist = Netlist::parse(&format!(
        "* unloaded digital-only Verilog device\n.param vcc=3.3\nX1 out digital_only_open\n.va \"{}\" digital_only_open\n.end\n",
        model.deck_path(),
    )).unwrap();
    let result = Engine::default().run_tran(&netlist, 2e-9, 1e-10).unwrap();
    let output = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .unwrap();
    assert!(!result.time.is_empty());
    for &voltage in &result.voltages[output] {
        assert!(
            (voltage - 3.3).abs() < 1e-9,
            "an unloaded D/A source must drive its own supply level: {voltage}"
        );
    }
}

/// Every digital net of the design is recorded by default, under its own
/// name, and `.esave` can name each of them.
///
/// Two kinds of net carry a digital trace here. `q` joins two modules and
/// nothing else, so it is an event net with no converter and no voltage. `a`
/// drives a resistor, so it is converted: it keeps its voltage and also
/// carries the bit the module drove, under the deck's name. The converter's
/// own endpoint, `x1.a__event_0`, exists only because the converter does —
/// `q` has none, and a reader that looked for one would find nothing. It
/// carries the same bit as `a`, so it is recorded only when `.esave` names
/// it: by default it was a second, internally named column beside `a`.
///
/// `.esave` is the one selection over these traces, so a net the run
/// records by default has to be one it can keep: refusing `a` as "not an
/// event node" left a recorded net that no selection could name.
#[test]
fn every_digital_net_is_recorded_and_esave_names_each_one() {
    let drive = ModelFile::new(
        "esave_drive",
        "`timescale 1ns/1ps\n\
         module esave_drive(q, a); output q, a; reg q, a;\n\
         initial begin q = 1'b0; a = 1'b0; end\n\
         always #2 q = ~q;\n\
         always #3 a = ~a;\n\
         endmodule\n",
    );
    let watch = ModelFile::new(
        "esave_watch",
        "`timescale 1ns/1ps\n\
         module esave_watch(d); input d; reg seen;\n\
         initial seen = 1'b0;\n\
         always @(d) seen = d;\n\
         endmodule\n",
    );
    let run = |esave: &str| {
        let netlist = Netlist::parse(&format!(
            "* digital nets of a mixed design\n.param vcc=1.8\n\
             X1 q a esave_drive\nX2 q esave_watch\nR1 a 0 1k\n\
             .va \"{}\" esave_drive\n.va \"{}\" esave_watch\n{esave}\n.end\n",
            drive.deck_path(),
            watch.deck_path(),
        ))
        .unwrap();
        Engine::default().run_tran(&netlist, 10e-9, 1e-10)
    };
    let traced = |result: &TransientResult| {
        let mut names: Vec<String> = result
            .digital_traces
            .iter()
            .map(|trace| trace.node_name.to_ascii_lowercase())
            .collect();
        names.sort();
        names
    };
    let rises = |result: &TransientResult, net: &str| -> Vec<f64> {
        result
            .digital_trace_named(net)
            .unwrap_or_else(|| panic!("net '{net}' has no digital trace"))
            .iter()
            .filter(|point| format!("{:?}", point.value.state) == "One")
            .map(|point| point.time)
            .collect()
    };

    let all = run("").unwrap();
    assert_eq!(traced(&all), ["a", "q"]);
    let q = rises(&all, "q");
    assert!(q.len() >= 2, "q rises at 2 and 6 ns: {q:?}");
    for (rise, expected) in q.iter().zip([2e-9, 6e-9]) {
        assert!((rise - expected).abs() < 1e-15, "{q:?}");
    }
    let both = run(".esave a x1.a__event_0").unwrap();
    assert_eq!(traced(&both), ["a", "x1.a__event_0"]);
    assert_eq!(
        rises(&both, "a"),
        rises(&both, "x1.a__event_0"),
        "the net and its converter endpoint carry the bit the module drove"
    );
    assert_eq!(rises(&all, "a"), rises(&both, "a"));
    assert!(
        all.node_names
            .iter()
            .any(|name| name.eq_ignore_ascii_case("a")),
        "a converted net keeps its voltage"
    );

    assert_eq!(traced(&run(".esave a").unwrap()), ["a"]);
    assert_eq!(traced(&run(".esave q").unwrap()), ["q"]);
    assert_eq!(
        traced(&run(".esave q x1.a__event_0").unwrap()),
        ["q", "x1.a__event_0"]
    );
    assert!(traced(&run(".esave none").unwrap()).is_empty());
    let error = run(".esave nosuch")
        .expect_err("a name that is no digital net is refused")
        .to_string()
        .to_ascii_lowercase();
    assert!(error.contains("'nosuch' is not an event node"), "{error}");
}

/// A built-in D/A converter's edge lands at the instant the module drove it.
///
/// The converter's edges take no time, and the edge's own timepoint keeps the
/// level from before it (the left limit). The new level is solved at the next
/// accepted point, so that point has to come with the edge rather than
/// wherever the step leaving the edge would have gone: on this deck, with a
/// 10 ns maximum step, that was the restart step after the edge's breakpoint,
/// a tenth of the step before it, so the level arrived that much late. The
/// edge completes 1 ps after its instant, the shortest edge the bridge law
/// admits, and that completion is a breakpoint, so the new level is solved
/// within 1 ps of the instant the module drove it.
///
/// The reference is ngspice-46 solving the same divider driven by a PWL
/// source with 1 ps edges at 10, 30 and 50 ns, which crosses half the high
/// level at 10.0005, 30.0005 and 50.0005 ns. The converter's edge is a step
/// inside that picosecond, so its crossing lies within half a picosecond of
/// the twin's. (ngspice's own `dac_bridge` with `t_rise = 1p` is not a
/// reference here: it requests no completion point for a transition that
/// starts at the analog point itself, and crosses at 10.32, 30.40 and
/// 50.50 ns.)
#[test]
fn a_built_in_converter_edge_lands_at_the_instant_the_module_drove_it() {
    let model = ModelFile::new(
        "edge_instant",
        "`timescale 1ns/1ps\n\
         module edge_instant(q); output q; reg q;\n\
         initial begin q = 1'b0; #10 q = 1'b1; #20 q = 1'b0; #20 q = 1'b1; end\n\
         endmodule\n",
    );
    let netlist = Netlist::parse(&format!(
        "* built-in D/A edge times\n.param vcc=1.8\nX1 out edge_instant\nR1 out 0 1k\n\
         .va \"{}\" edge_instant\n.end\n",
        model.deck_path(),
    ))
    .unwrap();
    let result = Engine::default().run_tran(&netlist, 1e-6, 10e-9).unwrap();
    let out = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .unwrap();
    let half = 0.5 * 1.8 * 1000.0 / 1020.0;
    let crossings: Vec<f64> = result
        .time
        .windows(2)
        .zip(result.voltages[out].windows(2))
        .filter(|(_, v)| (v[0] - half) * (v[1] - half) < 0.0)
        .map(|(t, v)| t[0] + (half - v[0]) / (v[1] - v[0]) * (t[1] - t[0]))
        .collect();
    assert_eq!(crossings.len(), 3, "three edges: {crossings:?}");
    for (crossing, (edge, twin)) in crossings.iter().zip([
        (10e-9, 10.0005e-9),
        (30e-9, 30.0005e-9),
        (50e-9, 50.0005e-9),
    ]) {
        assert!(
            *crossing > edge && *crossing <= edge + 1.0e-12 * (1.0 + 1.0e-9),
            "an edge must cross half the level inside the picosecond after it was driven, \
             where the 1 ps PWL twin crosses at {twin:.7e} s: {crossing:.7e} s ({crossings:?})"
        );
        assert!((crossing - twin).abs() <= 0.5e-12 * (1.0 + 1.0e-9));
    }
}

#[test]
fn a_portless_mixed_initializer_finishes_without_contribution_equations() {
    use rspice_core::{ModelFinishPoint, NoAbort, SimulationOutcome};
    let model = ModelFile::new(
        "portless_init",
        "module portless_init; reg q; initial q=0; always #0 q=~q; analog initial $finish(0); endmodule",
    );
    let netlist = Netlist::parse(&format!(
        "* procedural analog initialization precedes digital execution\nX1 portless_init\n.va \"{}\" portless_init\n.end\n",
        model.deck_path(),
    )).unwrap();
    for ac in [false, true] {
        let outcome = Engine::default()
            .run_with_outcome(&NoAbort, |engine, signal| {
                if ac {
                    engine
                        .run_ac_with_abort(&netlist, &[1e3], signal)
                        .map(|_| ())
                } else {
                    engine
                        .run_tran_with_abort(&netlist, 1e-9, 1e-10, signal)
                        .map(|_| ())
                }
            })
            .unwrap();
        let SimulationOutcome::Finished {
            result: None,
            finish,
        } = outcome
        else {
            panic!(
                "the initializer must finish before the non-settling digital process starts: {outcome:?}"
            );
        };
        assert_eq!(finish.point, ModelFinishPoint::Initialization);
        assert_eq!(finish.diagnostic_level, 0);
    }
}

/// AC linearizes a mixed module around the operating point it holds (P1
/// design S1), so a portless module's analog block runs at that operating
/// point exactly as `.op` runs it: whatever its `$finish` does to the
/// operating point, it does to AC's.
#[test]
fn ac_runs_a_portless_mixed_models_operating_point_as_op_does() {
    use rspice_core::{NoAbort, SimulationOutcome};
    let model = ModelFile::new(
        "portless_ac",
        "module portless_ac; reg q; initial q=0; always #1 q=~q; analog $finish(0); endmodule",
    );
    let netlist = Netlist::parse(&format!(
        "* portless mixed model at its held operating point\nX1 portless_ac\n.va \"{}\" portless_ac\n.end\n",
        model.deck_path(),
    )).unwrap();
    let finish = |ac: bool| {
        let outcome = Engine::default()
            .run_with_outcome(&NoAbort, |engine, signal| {
                if ac {
                    engine
                        .run_ac_with_abort(&netlist, &[1e3, 1e4], signal)
                        .map(|_| ())
                } else {
                    engine.run_dc_op_with_abort(&netlist, signal).map(|_| ())
                }
            })
            .unwrap_or_else(|error| panic!("ac={ac}: {error}"));
        match outcome {
            SimulationOutcome::Finished { finish, .. } => Some(finish.point),
            SimulationOutcome::Completed(()) => None,
        }
    };
    let expected = Some(rspice_core::ModelFinishPoint::OperatingPoint);
    assert_eq!(finish(false), expected, "OP must accept the portless task");
    assert_eq!(finish(true), expected, "AC must finish before the sweep");
}

/// AC on a mixed deck is the AC of its held equilibrium: the clock divider's
/// input pin is driven straight by the AC source, and its divided output is a
/// held discrete level with no small-signal path from the input.
#[test]
fn a_mixed_module_takes_part_in_ac_around_its_held_state() {
    let model = ModelFile::new("ac_held", CLOCK_DIVIDER);
    let deck = format!(
        "* a mixed module asked for a small-signal answer\n\
         x1 p 0 qdiv clock_divider\n\
         rp p 0 1meg\n\
         vac p 0 ac 1\n\
         .va \"{}\" clock_divider\n\
         .ac dec 10 1k 1meg\n\
         .end\n",
        model.deck_path()
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let points = Engine::new(SimulationConfig::default())
        .run_ac(&netlist, &[1.0e3, 1.0e4])
        .unwrap_or_else(|error| panic!("AC runs around the held state: {error}"));
    assert_eq!(points.len(), 2);
    for point in &points {
        let voltage = |name: &str| {
            let index = point
                .node_names
                .iter()
                .position(|node| node.eq_ignore_ascii_case(name))
                .unwrap_or_else(|| panic!("{name} in {:?}", point.node_names));
            point.voltages[index]
        };
        assert!((voltage("p") - rspice_core::Complex64::new(1.0, 0.0)).norm() < 1e-12);
        assert!(voltage("qdiv").norm() < 1e-12, "{}", voltage("qdiv"));
    }
}

/// A module whose analog conductance is scaled by an integer its discrete half
/// owns. Verilog-AMS LRM 2.4 section 7.3 allows the read; the write belongs to
/// the `initial` process, which is what makes the module mixed at all.
///
/// Nothing in the module is time-dependent, so `gain` never changes after the
/// initial block sets it, and the module's whole analog law at any time is a
/// `gain / 1 k` conductance.
const OP_GAIN: &str = r#"
`include "disciplines.vams"
module op_gain(p, n);
    inout p, n;
    electrical p, n;
    integer gain;
    initial gain = 2;
    analog I(p, n) <+ gain * V(p, n) / 1000.0;
endmodule
"#;

/// **D3.** `.op` on a mixed deck runs the transient's t = 0 startup, so the
/// module's initial block has executed by the time the analog equations are
/// assembled and its value is in them.
///
/// The deck is a divider whose lower leg is the module, and the three
/// candidate answers are far apart: a run that never started the discrete half
/// leaves `gain` at zero and reads 1 V, one that started it but lost the
/// assignment reads 0.5 V, and the authored circuit reads 1/3 V. So this does
/// not merely assert that `.op` answered — it asserts *which* circuit it
/// answered for, and the two wrong answers are the two ways of not running the
/// startup.
#[test]
fn an_operating_point_carries_the_initial_blocks_value_into_the_analog_half() {
    let model = ModelFile::new("op_gain", OP_GAIN);
    let deck = format!(
        "* a mixed module whose analog law reads a value its initial block set\n\
         v1 in 0 dc 1\n\
         rs in p 1k\n\
         x1 p 0 op_gain\n\
         .va \"{}\" op_gain\n\
         .op\n\
         .end\n",
        model.deck_path()
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .unwrap_or_else(|error| {
            panic!("a mixed deck must have an operating point: {error}");
        });
    let index = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("p"))
        .unwrap_or_else(|| panic!("node p is absent from {:?}", result.node_names));
    let voltage = result.node_voltages[index];
    assert!(
        (voltage - 1.0 / 3.0).abs() < 1e-9,
        "V(p) is {voltage}; 1 V means the initial block never ran (gain=0), 0.5 V means it \
         ran and its assignment was lost (gain=1), 1/3 V is the authored circuit (gain=2)"
    );

    // The same value the transient reaches at t = 0, from the same startup.
    let transient = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 1e-9, 1e-10)
        .expect("the same deck runs a transient");
    let series = waveform(&transient, "p");
    assert!(
        (series[0] - voltage).abs() < 1e-9,
        "the transient's t=0 point is {} where the operating point is {voltage}",
        series[0]
    );
}

// ---------------------------------------------------------------------------
// (e) The boundary value a live consumer sees while the run is still going
// ---------------------------------------------------------------------------

/// The committed digital state at one accepted point: every digital node the
/// sample carries, named through the sample's own node table.
type DigitalState = Vec<(String, DigitalEventCode)>;

/// One point as a live consumer sees it: the accepted analog time paired with
/// the digital state committed at that time.
type BoundarySample = (f64, DigitalState);

/// An abort signal that keeps the committed digital state of every accepted
/// point, with node ids resolved through the sample's own node table.
#[derive(Default)]
struct BoundaryRecorder {
    samples: Mutex<Vec<BoundarySample>>,
}

impl AbortSignal for BoundaryRecorder {
    fn is_aborted(&self) -> bool {
        false
    }

    fn observe_transient_sample(&self, sample: TransientSample<'_>) {
        let digital = sample
            .digital_values
            .iter()
            .map(|&(node_id, value)| {
                let name = node_id
                    .checked_sub(1)
                    .and_then(|index| sample.node_names.get(index))
                    .cloned()
                    .unwrap_or_else(|| format!("<node {node_id}>"));
                (name, value)
            })
            .collect();
        self.samples
            .lock()
            .expect("boundary recorder")
            .push((sample.time, digital));
    }
}

/// **D5 lockstep, at the live boundary.** The committed digital value at an
/// accepted analog time is final for that time — the digital wheel has already
/// turned when the point is accepted, and no later step revises it.
///
/// That is what makes one message per accepted point enough for a live view of
/// a mixed run, and it is only true if the value the hook publishes is the
/// value the run's own trace keeps. So the hook's stream is change-compressed
/// exactly the way `record_digital_snapshot` compresses a trace, and the two
/// must be the same history: same values, same times, same order. A hook that
/// ran before the boundary snapshot of its own step would reproduce the same
/// values one accepted step late.
#[test]
fn the_live_hook_publishes_the_boundary_value_the_trace_keeps() {
    let model = ModelFile::new("clock_divider_live_hook", CLOCK_DIVIDER);
    let netlist = Netlist::parse(&divider_deck(&model)).expect("the deck parses");
    let recorder = BoundaryRecorder::default();
    let result = Engine::new(SimulationConfig::default())
        .run_tran_with_abort(&netlist, 200.0e-9, 1.0e-9, &recorder)
        .expect("the deck runs");
    let samples = recorder.samples.into_inner().expect("boundary recorder");

    assert_eq!(
        samples.len(),
        result.time.len(),
        "the hook must fire exactly once per accepted point"
    );
    for (index, (time, _)) in samples.iter().enumerate() {
        assert_eq!(
            time.to_bits(),
            result.time[index].to_bits(),
            "hook call {index} reported t={time:e} for the result's point at t={:e}",
            result.time[index]
        );
    }

    // The hook carries the committed value as its event code, so the trace is
    // encoded the same way before the two histories are compared.
    let recorded: Vec<(f64, DigitalEventCode)> = result
        .digital_trace_named("qdiv")
        .expect("the divided output has a digital trace")
        .iter()
        .map(|point| (point.time, DigitalEventCode(point.value.event_code())))
        .collect();
    assert!(
        recorded.len() > 10,
        "the divider must toggle for this to test anything, its trace is {recorded:?}"
    );

    let mut observed: Vec<(f64, DigitalEventCode)> = Vec::new();
    for (time, digital) in &samples {
        for (name, value) in digital {
            if !name.eq_ignore_ascii_case("qdiv") {
                continue;
            }
            if observed.last().is_some_and(|(_, held)| held == value) {
                continue;
            }
            observed.push((*time, *value));
        }
    }
    assert_eq!(
        observed, recorded,
        "the hook's view of the bridge net is not the history the result kept"
    );
}

// ---------------------------------------------------------------------------
// (f) The bus a live consumer sees, and the two interchange routes it reaches
// ---------------------------------------------------------------------------

/// One declared bus as a live consumer can read it: the name, the declared
/// range, and the member nodes resolved through the sample's own node table.
type NamedBus = (String, i64, i64, Vec<String>);

/// An abort signal that keeps the bus table of every accepted point, with
/// member node ids resolved through the sample's own node table.
#[derive(Default)]
struct BusRecorder {
    tables: Mutex<Vec<Vec<NamedBus>>>,
}

impl AbortSignal for BusRecorder {
    fn is_aborted(&self) -> bool {
        false
    }

    fn observe_transient_sample(&self, sample: TransientSample<'_>) {
        let table = sample
            .digital_buses
            .iter()
            .map(|bus| {
                let members = bus
                    .members
                    .iter()
                    .map(|node_id| {
                        node_id
                            .checked_sub(1)
                            .and_then(|index| sample.node_names.get(index))
                            .cloned()
                            .unwrap_or_else(|| format!("<node {node_id}>"))
                    })
                    .collect();
                (bus.name.clone(), bus.msb, bus.lsb, members)
            })
            .collect();
        self.tables.lock().expect("bus recorder").push(table);
    }
}

/// **The hook and the result declare one bus, over the same nodes.**
///
/// The sample's table is resolved once when the run's capture plan is compiled
/// and is run-constant thereafter, so a live view can key its columns by node
/// id and never re-resolve. That is only safe if it is the same declaration
/// the finished result publishes — a hook naming other nodes would give a live
/// viewer a bus the saved run does not have.
#[test]
fn the_live_hook_names_the_bus_the_result_declares() {
    let model = ModelFile::new("vector_live_hook", VECTOR_PORT);
    let netlist = Netlist::parse(&vector_deck(&model, "")).expect("the deck parses");
    let recorder = BusRecorder::default();
    let result = Engine::new(SimulationConfig::default())
        .run_tran_with_abort(&netlist, 40.0e-9, 1.0e-9, &recorder)
        .expect("the deck runs");
    let tables = recorder.tables.into_inner().expect("bus recorder");

    assert_eq!(
        tables.len(),
        result.time.len(),
        "the hook must fire exactly once per accepted point"
    );
    let expected: Vec<NamedBus> = result
        .digital_buses
        .iter()
        .map(|bus| (bus.name.clone(), bus.msb, bus.lsb, bus.members.clone()))
        .collect();
    assert_eq!(expected.len(), 1, "the run must declare the boundary's bus");
    for (index, table) in tables.iter().enumerate() {
        assert_eq!(
            *table, expected,
            "the hook's bus table at accepted point {index} is not the run's declaration"
        );
    }
}

/// **The declaration reaches both interchange routes as one vector.**
///
/// Neither route is new here — L1 gave the VCD projection its `$var` and the
/// rawfile its `Digital Bus` plot family — and that is the point: an engine
/// producer had to feed the same declaration those routes already read, not a
/// second one shaped for each. The rawfile is round-tripped rather than
/// inspected, because what matters is that a reader gets the grouping back.
#[test]
fn a_boundary_bus_reaches_the_vcd_and_the_rawfile_as_one_vector() {
    use rspice_core::execution::{decode_event_plots, transient_bus_plots, transient_event_plots};
    use rspice_core::io::{RawFormat, parse_raw_plots_bytes_with_limits, write_event_plots};
    use rspice_core::resource::ResourceLimits;

    let model = ModelFile::new("vector_routes", VECTOR_PORT);
    let result = run(&vector_deck(&model, ""), 40.0e-9, 1.0e-9);

    let document = rspice_core::execution::event_vcd_document(
        "tran",
        &result.digital_traces,
        &result.real_traces,
        &result.digital_buses,
    )
    .expect("the run's event histories project onto a VCD document");
    let mut vcd = Vec::new();
    rspice_core::io::write_vcd(&mut vcd, &document).expect("the VCD document writes");
    let vcd = String::from_utf8(vcd).expect("the VCD writer emits UTF-8");
    assert!(
        vcd.contains("$var wire 2 ") && vcd.contains("COUNT [1:0] $end"),
        "the VCD must declare the boundary bus as one two-bit vector:\n{vcd}"
    );
    assert!(
        !vcd.contains("COUNT#1") && !vcd.contains("COUNT#0"),
        "a member of a declared bus is carried by the vector, not beside it:\n{vcd}"
    );

    let mut raw = Vec::new();
    write_event_plots(
        &mut raw,
        &transient_event_plots(&result.digital_traces, &result.real_traces),
        &transient_bus_plots(&result.digital_traces, &result.digital_buses)
            .expect("a two-bit bus over nine events fits the reassembly ceiling"),
        RawFormat::Ascii,
    )
    .expect("the run's event histories write as rawfile plots");
    let file = parse_raw_plots_bytes_with_limits(&raw, ResourceLimits::default())
        .expect("the rawfile parses back");
    let decoded = decode_event_plots(&file).expect("the appended plots decode");
    assert_eq!(
        decoded.digital_buses.len(),
        1,
        "the rawfile must carry the one bus the run declared"
    );
    let read_back = &decoded.digital_buses[0];
    assert_eq!(read_back.name, "COUNT");
    assert_eq!((read_back.msb, read_back.lsb), (1, 0));
    assert_eq!(
        read_back.members,
        vec!["COUNT#1".to_string(), "COUNT#0".to_string()]
    );
    assert!(
        decoded
            .digital_traces
            .iter()
            .any(|trace| trace.node_name.eq_ignore_ascii_case("count#0")),
        "the member plots are written beside the bus plot, so a reader that never heard of the \
         family still sees every conductor"
    );
}

// ---------------------------------------------------------------------------
// (g) A boundary port whose range is not anchored at zero
// ---------------------------------------------------------------------------

/// `[7:4]` and `[1:0]` on one module: four conductors carrying bits called 7,
/// 6, 5 and 4, and two carrying bits called 1 and 0.
///
/// IEEE 1364-2005 section 3.3.1 lets a vector be declared over any two bounds,
/// and `count[7]` is then a name for the port's most significant bit rather
/// than an offset into it. The boundary refused this declaration for as long as
/// the discrete half read the name as an offset — a `[7:4]` port would have
/// bound four deck nets to four bits the module could not read.
const HIGH_VECTOR_PORT: &str = r#"
`include "disciplines.vams"
module high_vector_mixed(p, n, count, sel, hit);
    inout p, n;
    electrical p, n;
    output [7:4] count;
    reg [7:4] count;
    input [1:0] sel;
    wire [1:0] sel;
    output hit;
    wire hit;
    assign hit = sel[1] & ~sel[0];
    initial count = 4'b0000;
    always #5 count = count + 4'b0001;
    analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
"#;

/// The deck a `[7:4]` output and a `[1:0]` input need: one node per bit of
/// each, declared MSB first, in port order.
fn high_vector_deck(model: &ModelFile) -> String {
    format!(
        "* a four-bit output declared [7:4] and a two-bit input declared [1:0]\n\
         x1 p 0 count#7 count#6 count#5 count#4 sel#1 sel#0 hit high_vector_mixed\n\
         rp p 0 1meg\n\
         vsel1 sel#1 0 3.3\n\
         vsel0 sel#0 0 0\n\
         rhit hit 0 1meg\n\
         .va \"{}\" high_vector_mixed\n\
         .tran 1n 80n\n\
         .end\n",
        model.deck_path()
    )
}

/// The value words one declared vector carries, in order.
///
/// Found through the `$var` line's identifier rather than by taking every `b…`
/// line, because a module with two vector ports declares two vectors and their
/// value changes are interleaved in one stream.
fn vcd_bus_words(vcd: &str, reference: &str) -> Vec<String> {
    let identifier = vcd
        .lines()
        .find_map(|line| {
            let rest = line.strip_prefix("$var wire ")?;
            let mut parts = rest.split_whitespace();
            let _width = parts.next()?;
            let identifier = parts.next()?;
            let name = parts.next()?;
            let range = parts.next()?;
            (format!("{name} {range}") == reference).then(|| identifier.to_string())
        })
        .unwrap_or_else(|| panic!("no `$var` declares `{reference}`:\n{vcd}"));
    vcd.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let value = parts.next()?;
            let owner = parts.next()?;
            (value.starts_with('b') && owner == identifier).then(|| value.to_string())
        })
        .collect()
}

#[test]
fn physical_ports_differing_only_in_case_keep_distinct_bits_and_bus_ranges() {
    let model = ModelFile::new(
        "case_ports",
        r#"
`timescale 1ns/1ps
module top(q,Q);
 output [0:2] q; reg [0:2] q;
 output [2:0] Q; reg [2:0] Q;
 initial begin q=3'b011; Q=3'b101; #2 q=3'b100; Q=3'b010; end
endmodule
"#,
    );
    let deck = format!(
        "* six independent pins and a user node resembling a private endpoint\n\
         .hdl \"{}\" module=top\nX1 a b c d e f top\n\
         Ra a 0 1k\nRb b 0 1k\nRc c 0 1k\nRd d 0 1k\nRe e 0 1k\nRf f 0 1k\n\
         Vkeep X1.Q__EVENT_2 0 0.75\n.end\n",
        model.deck_path()
    );
    let result = run(&deck, 4e-9, 0.1e-9);
    assert!((waveform(&result, "X1.Q__EVENT_2").last().unwrap() - 0.75).abs() < 1e-9);
    let document = rspice_core::execution::event_vcd_document(
        "tran",
        &result.digital_traces,
        &result.real_traces,
        &result.digital_buses,
    )
    .unwrap();
    let mut vcd = Vec::new();
    rspice_core::io::write_vcd(&mut vcd, &document).unwrap();
    let vcd = String::from_utf8(vcd).unwrap();
    assert_eq!(vcd_bus_words(&vcd, "X1.q [0:2]"), ["b011", "b100"]);
    assert_eq!(vcd_bus_words(&vcd, "X1.Q [2:0]"), ["b101", "b010"]);
    for port in ["q", "Q"] {
        let selected = deck.replace(".end", &format!(".esave x1.{port}\n.end"));
        let result = run(&selected, 4e-9, 0.1e-9);
        assert_eq!(result.digital_buses.len(), 1);
        assert_eq!(result.digital_buses[0].name, format!("X1.{port}"));
    }
}

/// The last value a boundary net's recorded history holds.
fn final_state(result: &TransientResult, net: &str) -> rspice_core::xspice::DigitalState {
    result
        .digital_trace_named(net)
        .unwrap_or_else(|| panic!("net '{net}' has no digital trace"))
        .last()
        .expect("a recorded trace has at least its opening point")
        .value
        .state
}

/// **A declared index is a name, all the way out to the deck's conductors.**
///
/// The counter runs `0000` to `1111` and wraps, and every step reaches the
/// result as one four-bit word under the range its author wrote. The bits are
/// the ones the module calls 7, 6, 5 and 4 — the deck's first net for the port
/// is its most significant bit, which is what the left declared bound means.
#[test]
fn a_boundary_port_declared_above_bit_zero_bridges_every_bit_it_names() {
    let model = ModelFile::new("high_vector", HIGH_VECTOR_PORT);
    let result = run(&high_vector_deck(&model), 80.0e-9, 1.0e-9);

    let bus = result
        .digital_buses
        .iter()
        .find(|bus| bus.name == "COUNT")
        .unwrap_or_else(|| panic!("no bus for the [7:4] port: {:?}", result.digital_buses));
    assert_eq!((bus.msb, bus.lsb), (7, 4));
    assert_eq!(
        bus.members,
        vec![
            "COUNT#7".to_string(),
            "COUNT#6".to_string(),
            "COUNT#5".to_string(),
            "COUNT#4".to_string(),
        ],
        "members are the deck nodes, declared MSB first"
    );
    assert_eq!(bus.source, DigitalBusSource::Engine);

    // Every bit is a conductor of its own, and the one called 4 is the one
    // that toggles at every step while the one called 7 divides it by eight.
    let low = change_times(&result, "count#4");
    let high = change_times(&result, "count#7");
    assert!(
        low.len() >= 16,
        "the counter must run through a whole cycle, saw {low:?}"
    );
    assert_eq!(
        high.len(),
        low.len() / 8,
        "the bit named 7 is the most significant of four: bit 4 {low:?}, bit 7 {high:?}"
    );

    // The vector input's first deck net is its bit 1, which is the bit `hit`
    // reads: `sel` is `2'b10`, and the module says so.
    assert_eq!(
        final_state(&result, "hit"),
        rspice_core::xspice::DigitalState::One,
        "`hit` is `sel[1] & ~sel[0]`, and the deck drives sel#1 high and sel#0 low"
    );

    // The VCD is where the word order is visible: one four-bit value per
    // change, counting up and wrapping.
    let document = rspice_core::execution::event_vcd_document(
        "tran",
        &result.digital_traces,
        &result.real_traces,
        &result.digital_buses,
    )
    .expect("the run's event histories project onto a VCD document");
    let mut vcd = Vec::new();
    rspice_core::io::write_vcd(&mut vcd, &document).expect("the VCD document writes");
    let vcd = String::from_utf8(vcd).expect("the VCD writer emits UTF-8");
    assert!(
        vcd.contains("$var wire 4 ") && vcd.contains("COUNT [7:4] $end"),
        "the VCD must declare the port under the range its author wrote:\n{vcd}"
    );

    let words = vcd_bus_words(&vcd, "COUNT [7:4]");
    let expected: Vec<String> = (0..16).map(|value| format!("b{value:04b}")).collect();
    assert!(
        words.len() >= expected.len(),
        "the counter must reach 1111, saw {words:?}"
    );
    assert_eq!(
        &words[..expected.len()],
        expected.as_slice(),
        "the port counts 0000 to 1111 as one word"
    );

    // And the rawfile carries the same grouping back.
    let mut raw = Vec::new();
    rspice_core::io::write_event_plots(
        &mut raw,
        &rspice_core::execution::transient_event_plots(&result.digital_traces, &result.real_traces),
        &rspice_core::execution::transient_bus_plots(&result.digital_traces, &result.digital_buses)
            .expect("a four-bit bus over one counter cycle fits the reassembly ceiling"),
        rspice_core::io::RawFormat::Ascii,
    )
    .expect("the run's event histories write as rawfile plots");
    let file = rspice_core::io::parse_raw_plots_bytes_with_limits(
        &raw,
        rspice_core::resource::ResourceLimits::default(),
    )
    .expect("the rawfile parses back");
    let decoded =
        rspice_core::execution::decode_event_plots(&file).expect("the appended plots decode");
    let read_back = decoded
        .digital_buses
        .iter()
        .find(|bus| bus.name == "COUNT")
        .expect("the rawfile carries the [7:4] bus");
    assert_eq!((read_back.msb, read_back.lsb), (7, 4));
    assert_eq!(
        read_back.members,
        vec![
            "COUNT#7".to_string(),
            "COUNT#6".to_string(),
            "COUNT#5".to_string(),
            "COUNT#4".to_string(),
        ]
    );
}

/// The same range written the other way round, where the leading declared
/// index is the *smaller* number and still the most significant bit.
///
/// The two writes are what tell the readings apart: `q[4]` is the port's top
/// bit and `q[7]` its bottom one, so the deck's first net rises first and its
/// last net rises second. A boundary that read a declared index as a position
/// would have bridged neither.
const ASCENDING_VECTOR_PORT: &str = r#"
`include "disciplines.vams"
module ascending_vector_mixed(p, n, q);
    inout p, n;
    electrical p, n;
    output [4:7] q;
    reg [4:7] q;
    initial begin
        q = 4'b0000;
        #5 q[4] = 1'b1;
        #5 q[7] = 1'b1;
    end
    analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
"#;

#[test]
fn an_ascending_boundary_port_puts_its_leading_index_on_the_decks_first_net() {
    let model = ModelFile::new("ascending_vector", ASCENDING_VECTOR_PORT);
    let deck = format!(
        "* a four-bit output declared [4:7], leading index first\n\
         x1 p 0 q#4 q#5 q#6 q#7 ascending_vector_mixed\n\
         rp p 0 1meg\n\
         .va \"{}\" ascending_vector_mixed\n\
         .tran 1n 20n\n\
         .end\n",
        model.deck_path()
    );
    let result = run(&deck, 20.0e-9, 1.0e-9);

    let bus = result
        .digital_buses
        .iter()
        .find(|bus| bus.name == "Q")
        .unwrap_or_else(|| panic!("no bus for the [4:7] port: {:?}", result.digital_buses));
    assert_eq!((bus.msb, bus.lsb), (4, 7));
    assert_eq!(
        bus.members,
        vec![
            "Q#4".to_string(),
            "Q#5".to_string(),
            "Q#6".to_string(),
            "Q#7".to_string(),
        ],
        "declaration order is the deck's node order, and it starts at the left bound"
    );

    use rspice_core::xspice::DigitalState;
    assert_eq!(
        final_state(&result, "q#4"),
        DigitalState::One,
        "`q[4]` is the left declared bound, so it is the port's most significant bit"
    );
    assert_eq!(final_state(&result, "q#5"), DigitalState::Zero);
    assert_eq!(final_state(&result, "q#6"), DigitalState::Zero);
    assert_eq!(
        final_state(&result, "q#7"),
        DigitalState::One,
        "`q[7]` is the right declared bound, so it is the port's least significant bit"
    );

    // The two writes land one after the other, five nanoseconds apart, so the
    // word goes 0000, 1000, 1001 — the top bit first.
    let document = rspice_core::execution::event_vcd_document(
        "tran",
        &result.digital_traces,
        &result.real_traces,
        &result.digital_buses,
    )
    .expect("the run's event histories project onto a VCD document");
    let mut vcd = Vec::new();
    rspice_core::io::write_vcd(&mut vcd, &document).expect("the VCD document writes");
    let vcd = String::from_utf8(vcd).expect("the VCD writer emits UTF-8");
    assert!(
        vcd.contains("$var wire 4 ") && vcd.contains("Q [4:7] $end"),
        "the VCD must declare the port as `[4:7]`, the range its author wrote:\n{vcd}"
    );
    assert_eq!(
        vcd_bus_words(&vcd, "Q [4:7]"),
        vec![
            "b0000".to_string(),
            "b1000".to_string(),
            "b1001".to_string()
        ],
        "the write to `q[4]` moves the leading bit and the write to `q[7]` the trailing one"
    );
}

#[test]
fn an_analog_read_of_a_nonfinite_real_names_the_arithmetic_result() {
    let model = ModelFile::new(
        "bad_real",
        "`timescale 1ns/1ps\nmodule bad_real(p); output p; electrical p;\n\
         wrealsum m; assign m = 1e308; assign m = 1e308;\n\
         analog V(p) <+ m; endmodule\n",
    );
    let deck = format!(
        "* real overflow\nx1 p bad_real\nr1 p 0 1k\n.va \"{}\" bad_real\n.end\n",
        model.deck_path()
    );
    let error = operating_point_at(&deck, "p").unwrap_err();
    assert!(
        error.contains("non-finite") && error.contains("`m` = inf"),
        "{error}"
    );
}

/// An analog read of a discrete value that is x or z names what it read and
/// when.
///
/// The analog code refuses such a read with one fixed sentence on every
/// backend: it said "native JIT error: analog read of discrete input has an
/// X, Z, or non-finite value", about a local `reg` that is no input, with no
/// name and no time.
#[test]
fn an_analog_read_of_x_names_the_variable_and_the_time() {
    let model = ModelFile::new(
        "unknown_read",
        r#"
`include "disciplines.vams"
`timescale 1ns/1ps
module unknown_read(a, b);
    output a, b; electrical a, b;
    reg d; reg [3:0] v;
    initial begin d = 0; v = 4'd5; #10 d = 1'bx; v = 4'b01x1; end
    analog begin
        V(a) <+ transition(d ? 1.0 : 0.0, 0, 1n);
        V(b) <+ v;
    end
endmodule
"#,
    );
    let deck = format!(
        "* an x reaches the analog block at 10 ns\n\
         x1 a b unknown_read\n\
         r1 a 0 1k\n\
         r2 b 0 1k\n\
         .va \"{}\" unknown_read\n\
         .tran 1n 20n\n\
         .end\n",
        model.deck_path()
    );
    let error = error_for(&deck, 20.0e-9, 1.0e-9);
    assert!(
        error.contains("`d` = x")
            && error.contains("`v` = 4'b01x1")
            && error.contains(" ns")
            && !error.contains("JIT")
            && !error.contains("discrete input"),
        "{error}"
    );
    // And the line each one is read on: `d` in the first contribution (line
    // 9 of the file), `v` in the second.
    let file = model
        .0
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the model file has a name");
    assert!(
        error.contains("`d` = x (read at ") && error.contains(&format!("{file}:9)")),
        "{error}"
    );
    assert!(
        error.contains("`v` = 4'b01x1 (read at ") && error.contains(&format!("{file}:10)")),
        "{error}"
    );
}

#[test]
fn linked_circuit_instances_share_precision_and_sample_their_own_analog_inputs() {
    // The coarse process retains its 1 ns delay unit, but every boundary uses
    // the circuit's finest 1 ps precision. Delays start at the resolved analog
    // threshold crossing, independent of the maximum analog step and deck order.
    let source = r#"
`timescale UNIT/PRECISION
module NAME(p, clk, q);
    inout p; electrical p;
    input clk; wire clk;
    output q; reg q;
    initial q = (V(p) > 0.5);
    always @(posedge clk) q <= #DELAY (V(p) > 0.5);
    analog I(p) <+ V(p) / 1000000.0;
endmodule
"#;
    let coarse = ModelFile::new(
        "coarse_sampler",
        &source
            .replace("UNIT", "1ns")
            .replace("PRECISION", "100ps")
            .replace("NAME", "coarse_sampler")
            .replace("DELAY", "0.5"),
    );
    let fine = ModelFile::new(
        "fine_sampler",
        &source
            .replace("UNIT", "1ps")
            .replace("PRECISION", "1ps")
            .replace("NAME", "fine_sampler")
            .replace("DELAY", "25"),
    );
    for reverse in [false, true] {
        let instances = if reverse {
            "Xfine pf clk qf fine_sampler\nXcoarse pc clk qc coarse_sampler"
        } else {
            "Xcoarse pc clk qc coarse_sampler\nXfine pf clk qf fine_sampler"
        };
        let deck = format!(
            "* shared digital precision and analog probe bank\n.param vcc=1\n\
             Vcoarse pc 0 pwl(0 0.25 0.2n 0.25 0.3n 0.75)\n\
             Vfine pf 0 pwl(0 0.75 0.2n 0.75 0.3n 0.25)\n\
             Vclock clk 0 pwl(0 0 0.9n 0 1n 1)\n\
             {instances}\nRc qc 0 1k\nRf qf 0 1k\n\
             .va \"{}\" coarse_sampler\n.va \"{}\" fine_sampler\n.end\n",
            coarse.deck_path(),
            fine.deck_path()
        );
        for max_step in [20e-12, 75e-12] {
            let result = run(&deck, 2e-9, max_step);
            let clock = result.digital_trace_named("clk").unwrap();
            assert_eq!(clock.len(), 2, "one shared A/D edge");
            let delivered = clock[1].time;
            assert!(
                (delivered - 0.95e-9).abs() < 2e-20,
                "the analog threshold crossing must be resolved: {delivered:e}, max_step={max_step:e}"
            );
            assert!(
                (delivered - (delivered / 1e-10).round() * 1e-10).abs() > 1e-11,
                "the fixture must exercise promotion away from the coarse model's tick grid"
            );
            for (node, initial, final_value, delay) in [
                ("qc", 0.0, 1.0 / 1.02, 500e-12),
                ("qf", 1.0 / 1.02, 0.0, 25e-12),
            ] {
                let event_time = ((delivered + delay) / 1e-12).round() * 1e-12;
                let voltage = waveform(&result, node);
                assert!(
                    (voltage[0] - initial).abs() < 1e-8,
                    "{node}: initial analog probe/load"
                );
                assert!(
                    (voltage.last().unwrap() - final_value).abs() < 1e-8,
                    "{node}: final analog probe/load"
                );
                let points = result.digital_trace_named(node).unwrap();
                assert_eq!(
                    points.len(),
                    2,
                    "{node}: one delayed transition, reverse={reverse}"
                );
                assert!(
                    (points[1].time - event_time).abs() < 1e-22,
                    "{node}: expected {event_time:e}, got {:e}, reverse={reverse}",
                    points[1].time
                );
            }
        }
    }
}

#[test]
fn mixed_adc_refines_curved_rising_and_falling_crossings() {
    let model = ModelFile::new(
        "curved_sampler",
        r#"
`timescale 1ps/1ps
module curved_sampler(clk, q);
    input clk; wire clk;
    output q; reg q;
    initial q=0;
    always @(posedge clk) q<=#25 1;
endmodule
"#,
    );
    // The default solver cannot advance by less than 1e-20 s. Root delivery
    // is bounded by that floor plus endpoint roundoff, independently of the
    // 75 ps maximum step and the 1 ps digital tick grid.
    for (offset, rising, falling) in [(0, 1e-9 / 3.0, 2e-9 / 3.0), (1, 1e-9 / 6.0, 5e-9 / 6.0)] {
        let deck = format!(
            "* curved A/D event roots\n.param vcc=1\nVclk clk 0 sin({offset} 1 1g 0 0 -90)\nX1 clk q curved_sampler\nRq q 0 1k\n.va \"{}\" curved_sampler\n.end\n",
            model.deck_path()
        );
        let result = run(&deck, 1e-9, 75e-12);
        let clock = result.digital_trace_named("clk").unwrap();
        assert_eq!(
            clock.len(),
            3,
            "one rising and one falling edge, offset={offset}"
        );
        for (event, expected) in clock.iter().skip(1).zip([rising, falling]) {
            assert!(
                (event.time - expected).abs() < 2e-20,
                "offset={offset}: expected {expected:e}, got {:e}",
                event.time
            );
        }
        let output = result.digital_trace_named("q").unwrap();
        assert_eq!(output.len(), 2);
        let expected = ((rising + 25e-12) / 1e-12).round() * 1e-12;
        assert!((output[1].time - expected).abs() < 1e-22);
    }
}

#[test]
fn direct_hdl_event_bits_resolve_partial_vectors_without_electrical_bridges() {
    use rspice_core::xspice::DigitalState::{HighZ, One, Unknown, Zero};
    let source = ModelFile::new(
        "event_source",
        r#"
`timescale 1ns/1ps
module event_source(q);
 output [7:4] q; reg [7:4] q;
 initial begin q=4'b0011; #1 q=4'b1100; #1 q=4'bz0z1; #1 q=4'bzzzz; end
endmodule
"#,
    );
    let sink = ModelFile::new(
        "event_sink",
        r#"
`timescale 1ns/1ps
module event_sink(d,q);
 input [0:3] d; wire [0:3] d;
 output q; reg q;
 initial q=0;
 always @(d) q <= (d === 4'b1100);
endmodule
"#,
    );
    let other = ModelFile::new(
        "event_other",
        r#"
`timescale 1ns/1ps
module event_other(q);
 output q; wire q; reg enabled;
 initial begin enabled=1; #1.5 enabled=0; #1 enabled=1; #1 enabled=0; end
 assign q=enabled ? 1'b0 : 1'bz;
endmodule
"#,
    );
    for reverse in [false, true] {
        let cards = if reverse {
            "Xs b3 b2 b1 b0 loaded event_sink\nXo b0 event_other\nXd b3 b2 b1 b0 event_source"
        } else {
            "Xd b3 b2 b1 b0 event_source\nXo b0 event_other\nXs b3 b2 b1 b0 loaded event_sink"
        };
        let deck = format!(
            "* event bit graph\n{cards}\nRload loaded 0 1k\n.va \"{}\" event_source\n.va \"{}\" event_sink\n.va \"{}\" event_other\n.end\n",
            source.deck_path(),
            sink.deck_path(),
            other.deck_path()
        );
        let result = run(&deck, 4e-9, 0.1e-9);
        let b0 = result.digital_trace_named("b0").unwrap();
        assert_eq!(
            b0.iter().map(|point| point.value.state).collect::<Vec<_>>(),
            vec![Unknown, Zero, One, Unknown, Zero, HighZ],
            "co-driver contention and release, reverse={reverse}"
        );
        for node in ["b3", "b2", "b1", "b0"] {
            assert!(
                waveform(&result, node)
                    .iter()
                    .all(|voltage| voltage.abs() < 1e-14),
                "{node} must have an empty event placeholder, with no electrical D/A bridge"
            );
            assert_eq!(
                result
                    .digital_trace_named(node)
                    .unwrap()
                    .last()
                    .unwrap()
                    .value
                    .state,
                HighZ
            );
        }
        let output = result.digital_trace_named("loaded").unwrap();
        assert_eq!(
            output
                .iter()
                .map(|point| point.value.state)
                .collect::<Vec<_>>(),
            vec![Zero, One, Zero]
        );
        assert!((output[1].time - 1e-9).abs() < 1e-22);
        assert!((output[2].time - 2e-9).abs() < 1e-22);
        assert!(
            waveform(&result, "loaded")
                .iter()
                .any(|voltage| (voltage - 3.3 / 1.02).abs() < 1e-8),
            "the physical output still drives its 20-ohm/1-kohm load"
        );
    }
}

#[test]
fn a_partly_electrical_input_bus_preserves_its_direct_event_bits() {
    let source = ModelFile::new(
        "partial_source",
        r#"
module partial_source(q); output q; reg q; initial begin q=0; #1 q=1; end endmodule
"#,
    );
    let sink = ModelFile::new(
        "partial_sink",
        r#"
module partial_sink(d,q);
 input [1:0] d; wire [1:0] d;
 output q; reg q; initial q=0;
 always @(d) q <= (d === 2'b11);
endmodule
"#,
    );
    let deck = format!(
        "* input bus across physical and event nodes\nVupper high ref pwl(0 0 0.5n 0 1n 3.3)\nXd low partial_source\nXs high low out partial_sink\nRout out ref 1k\n.va \"{}\" partial_source\n.va \"{}\" partial_sink\n.end\n",
        source.deck_path(),
        sink.deck_path()
    );
    let result = run(&deck, 2e-9, 0.1e-9);
    let output = result.digital_trace_named("out").unwrap();
    assert_eq!(
        output.len(),
        2,
        "one event bit edge after the analog bit has risen"
    );
    assert!((output[1].time - 1e-9).abs() < 1e-22);
    assert!((waveform(&result, "out").last().unwrap() - 3.3 / 1.02).abs() < 1e-8);
    assert!(
        waveform(&result, "low")
            .iter()
            .all(|value| value.abs() < 1e-14)
    );
}

#[test]
fn implicit_ground_preserves_mixed_analog_unknowns_and_event_bus_identities() {
    let source = ModelFile::new(
        "ground_source",
        r#"
module ground_source(p,n,bus);
 inout p,n; electrical p,n,inner;
 output [1:0] bus; reg [1:0] bus;
 initial begin bus=0; #1 bus=(V(inner,n)>1.5) ? 2'b11 : 2'b00; end
 analog begin V(inner,n)<+2; V(p,n)<+3*V(inner,n); end
endmodule
"#,
    );
    let sink = ModelFile::new(
        "ground_sink",
        r#"
module ground_sink(d,q);
 input [1:0] d; wire [1:0] d;
 output q; reg q; initial q=0;
 always @(d) q <= (d === 2'b11);
endmodule
"#,
    );
    for reference in ["0", "ref"] {
        let deck = format!(
            "* ground remap across both domains\nVanchor anchor {reference} 1\nRanchor anchor {reference} 1k\nXsource analog_out {reference} b1 b0 ground_source\nXsink b1 b0 loaded ground_sink\nRout analog_out {reference} 1k\nRload loaded {reference} 1k\n.va \"{}\" ground_source\n.va \"{}\" ground_sink\n.end\n",
            source.deck_path(),
            sink.deck_path()
        );
        let result = run(&deck, 2e-9, 0.1e-9);
        assert!(
            waveform(&result, "analog_out")
                .iter()
                .all(|value| (value - 6.0).abs() < 1e-10)
        );
        assert!((waveform(&result, "loaded").last().unwrap() - 3.3 / 1.02).abs() < 1e-8);
        for node in ["b1", "b0", "loaded"] {
            let points = result.digital_trace_named(node).unwrap();
            assert_eq!(points.len(), 2, "{node}, ground={reference}");
            assert_eq!(
                points[0].value.state,
                rspice_core::xspice::DigitalState::Zero
            );
            assert_eq!(
                points[1].value.state,
                rspice_core::xspice::DigitalState::One
            );
            assert!((points[1].time - 1e-9).abs() < 1e-22);
        }
        let bus = result
            .digital_buses
            .iter()
            .find(|bus| bus.name.eq_ignore_ascii_case("Xsource.bus"))
            .unwrap();
        assert_eq!(bus.members.len(), 2);
        assert!(bus.members[0].eq_ignore_ascii_case("b1"));
        assert!(bus.members[1].eq_ignore_ascii_case("b0"));
    }
}

/// Every number a deck's operating point and transient report, as bits: node
/// voltages by name, branch currents by position (a module's branch unknowns
/// are named after its own nets), and the time axis.
fn reported_bits(deck: &str) -> std::collections::BTreeMap<String, u64> {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let mut report = std::collections::BTreeMap::new();
    let op = engine
        .run_dc_op(&netlist)
        .expect("the operating point solves");
    for (name, value) in op.node_names.iter().zip(&op.node_voltages) {
        let name = name.to_ascii_lowercase();
        report.insert(format!("op v({name})"), value.to_bits());
    }
    for (index, value) in op.branch_currents.iter().enumerate() {
        report.insert(format!("op i[{index}]"), value.to_bits());
    }
    let tran = engine
        .run_tran(&netlist, 40e-9, 1e-9)
        .expect("the transient runs");
    for (point, time) in tran.time.iter().enumerate() {
        report.insert(format!("tran[{point:04}] t"), time.to_bits());
        for (name, series) in tran.node_names.iter().zip(&tran.voltages) {
            if let Some(value) = series.get(point) {
                let name = name.to_ascii_lowercase();
                report.insert(format!("tran[{point:04}] v({name})"), value.to_bits());
            }
        }
        for (index, series) in tran.branch_currents.iter().enumerate() {
            if let Some(value) = series.get(point) {
                report.insert(format!("tran[{point:04}] i[{index}]"), value.to_bits());
            }
        }
    }
    report
}

/// A deck that names no node 0 is connected to it all the same when a module
/// contributes to one of its ports single-ended: `V(out) <+ 2 * V(in)` is a
/// source from `out` to node 0. Taking the first voltage source's negative
/// net as the reference would move that node; the deck keeps node 0, and runs
/// exactly as the deck that wires the module's reference to an explicit `0`.
#[test]
fn a_module_reaching_its_ports_single_ended_keeps_node_zero_as_the_reference() {
    let implicit = ModelFile::new(
        "implicit_reference_amp",
        "module implicit_reference_amp(in, out);\n inout in, out; electrical in, out;\n \
         analog V(out) <+ 2 * V(in);\nendmodule\n",
    );
    let explicit = ModelFile::new(
        "explicit_reference_amp",
        "module explicit_reference_amp(in, out, r);\n inout in, out, r; electrical in, out, r;\n \
         analog V(out, r) <+ 2 * V(in, r);\nendmodule\n",
    );
    let deck = |model: &ModelFile, module: &str, card: &str| {
        format!(
            "* grounded only through the module\n.va \"{}\" {module}\n\
             V1 in ref SIN(0.5 0.5 5e7)\nR1 in ref 1k\n{card}\nR2 out ref 1k\n.end\n",
            model.deck_path()
        )
    };
    let implicit = deck(
        &implicit,
        "implicit_reference_amp",
        "X1 in out implicit_reference_amp",
    );
    let explicit = deck(
        &explicit,
        "explicit_reference_amp",
        "X1 in out 0 explicit_reference_amp",
    );

    // R2 carries no current back to node 0, so `ref` sits at V(out), and
    // V(out) = 2 (V(ref) + 0.5) puts both at -1 V. Had `ref` become the
    // reference, V(out) would read 1 V.
    let report = reported_bits(&implicit);
    for node in ["ref", "out"] {
        let value = f64::from_bits(report[&format!("op v({node})")]);
        assert!((value + 1.0).abs() < 1e-9, "v({node}) = {value}");
    }
    let explicit = reported_bits(&explicit);
    let differences: Vec<String> = report
        .iter()
        .filter(|(key, bits)| explicit.get(*key) != Some(*bits))
        .take(12)
        .map(|(key, bits)| {
            format!(
                "{key}: {:e} implicit, {:?} explicit",
                f64::from_bits(*bits),
                explicit.get(key).map(|bits| f64::from_bits(*bits))
            )
        })
        .collect();
    assert!(
        differences.is_empty() && report.len() == explicit.len(),
        "{} and {} observations:\n{}",
        report.len(),
        explicit.len(),
        differences.join("\n")
    );
}

/// The node a deck's `ref` net became.
fn reference_node(deck: &str) -> Option<usize> {
    let netlist = Netlist::parse_validated(deck).expect("deck parses");
    Engine::default()
        .build_circuit(&netlist)
        .expect("deck builds")
        .get_node_by_name("ref")
}

/// Whether a module connects node 0 can hang on its parameters: a
/// contribution inside an `if` the instance's own values decide counts only
/// when they select it.
#[test]
fn a_parameter_that_selects_a_single_ended_equation_decides_the_reference() {
    let model = ModelFile::new(
        "selectable_reference_load",
        "module selectable_reference_load(p, n);\n inout p, n; electrical p, n;\n \
         parameter integer tie = 0;\n \
         analog begin I(p, n) <+ V(p, n) / 1k; if (tie == 1) V(n) <+ 0; end\nendmodule\n",
    );
    let reference = |tie: u8| {
        reference_node(&format!(
            "* a load tied to node 0 only when asked\n.va \"{}\" selectable_reference_load\n\
             V1 in ref 1\nR1 in mid 1k\nX1 mid ref selectable_reference_load tie={tie}\n.end\n",
            model.deck_path()
        ))
    };
    assert_eq!(
        reference(0),
        Some(0),
        "nothing connects node 0, so `ref` is the reference"
    );
    assert_ne!(
        reference(1),
        Some(0),
        "`V(n) <+ 0` connects node 0, so the deck keeps it"
    );
}

/// The observations that differ between a deck naming its reference `0` and
/// the same deck naming it `ref`, which the build must then choose. The
/// reference net is the one name the two decks spell apart.
fn reference_choice_differences(deck: impl Fn(&str) -> String) -> Vec<String> {
    let observe = |reference: &str| {
        let mut report = reported_bits(&deck(reference));
        report.retain(|key, _| !key.ends_with("v(0)") && !key.ends_with("v(ref)"));
        report
    };
    let named = observe("0");
    let chosen = observe("ref");
    named
        .iter()
        .chain(chosen.iter().filter(|(key, _)| !named.contains_key(*key)))
        .filter(|(key, _)| named.get(*key) != chosen.get(*key))
        .take(12)
        .map(|(key, _)| {
            let show = |bits: Option<&u64>| bits.map(|bits| f64::from_bits(*bits));
            format!(
                "{key}: {:?} naming node 0, {:?} naming ref",
                show(named.get(key)),
                show(chosen.get(key))
            )
        })
        .collect()
}

/// A wreal net that reaches the electrical world goes through the automatic
/// real-to-voltage converter the build inserts, which drives it against node
/// 0. A converter the build inserts does not decide the reference: its ground
/// end is the deck's reference, whichever net that is. A deck that names no
/// node 0 and is driven only that way takes its first voltage source's
/// negative net as the reference, and runs bit for bit as the same deck
/// naming that net 0.
#[test]
fn a_deck_driven_only_through_a_real_to_voltage_converter_takes_the_automatic_reference() {
    let level = ModelFile::new(
        "reference_level",
        "module reference_level(s);\n output s; wreal s; real v;\n assign s = v;\n \
         initial v = 1.5;\nendmodule\n",
    );
    let deck = |reference: &str| {
        format!(
            "* driven only through the converter\n.va \"{}\" reference_level\n\
             V1 a {reference} 1\nR1 a {reference} 1k\nX1 s reference_level\n\
             R2 s {reference} 1k\n.end\n",
            level.deck_path()
        )
    };
    assert_eq!(
        reference_node(&deck("ref")),
        Some(0),
        "the converter is the build's, so `ref` is the reference"
    );
    // The converter drives `s` against `ref`, so `s` reads the converted
    // 1.5 V and `a` its source's 1 V. Had the converter kept node 0, `ref`
    // would float to `s` through R2, and `a` would read 2.5 V.
    let result = run(&deck("ref"), 2e-9, 0.1e-9);
    for (node, expected) in [("s", 1.5), ("a", 1.0)] {
        let value = *waveform(&result, node).last().expect("samples");
        assert!(
            (value - expected).abs() < 1e-9,
            "v({node}) = {value}, expected {expected}"
        );
    }
    let differences = reference_choice_differences(deck);
    assert!(
        differences.is_empty(),
        "these differ:\n{}",
        differences.join("\n")
    );
}

/// A discrete input on an electrical net reaches it through an automatic A/D
/// converter, which senses the net against node 0, and a discrete output with
/// no other connection drives its net through an automatic D/A converter,
/// against node 0. Neither decides the reference: the build inserts them, and
/// their ground end is the deck's reference, whichever net that is. A deck
/// that names no node 0 and touches it only that way takes its first voltage
/// source's negative net as the reference, and runs bit for bit as the same
/// deck naming that net 0.
#[test]
fn a_deck_reaching_node_zero_only_through_automatic_converters_takes_the_automatic_reference() {
    let latch = ModelFile::new(
        "sensed_latch",
        "module sensed_latch(d, q);\n input d; wire d;\n output q; reg q;\n \
         initial q = 1'b0;\n always @(d) q <= d;\nendmodule\n",
    );
    let deck = |reference: &str| {
        format!(
            "* reached only through the converters\n.va \"{}\" sensed_latch\n\
             V1 a {reference} PWL(0 0 10n 0 20n 3.3)\nR1 a {reference} 1k\n\
             Xs a q sensed_latch\n.end\n",
            latch.deck_path()
        )
    };
    assert_eq!(
        reference_node(&deck("ref")),
        Some(0),
        "the converters are the build's, so `ref` is the reference"
    );
    let traces = |reference: &str| run(&deck(reference), 40e-9, 1e-9).digital_traces;
    let named_traces = traces("0");
    let q = named_traces
        .iter()
        .find(|trace| trace.node_name.eq_ignore_ascii_case("q"))
        .expect("q is traced");
    assert_eq!(q.points.len(), 2, "q rises once, when `a` crosses 1.65 V");
    assert_eq!(named_traces, traces("ref"), "digital events");
    let differences = reference_choice_differences(deck);
    assert!(
        differences.is_empty(),
        "these differ:\n{}",
        differences.join("\n")
    );
}

#[test]
fn direct_hdl_connections_replay_after_rejected_analog_steps() {
    let source = ModelFile::new(
        "event_clock",
        r#"
module event_clock(clk); output clk; reg clk; initial clk=0; always #5 clk=~clk; endmodule
"#,
    );
    let sink = ModelFile::new(
        "event_divider",
        r#"
module event_divider(clk,q); input clk; wire clk; output q; reg q;
 initial q=0; always @(posedge clk) q<=~q;
endmodule
"#,
    );
    let deck = format!(
        "* replay direct HDL connections with an analog RC load\nXclock clk event_clock\nXdivider clk qdiv event_divider\nR1 qdiv out 1k\nC1 out 0 10p\n.va \"{}\" event_clock\n.va \"{}\" event_divider\n.end\n",
        source.deck_path(),
        sink.deck_path()
    );
    // End between clock events: replay is checked over interior activations,
    // independently of a final time rounded on opposite sides of a tick.
    let run_replay = |max_step| {
        let netlist = Netlist::parse(&deck).unwrap();
        let engine = Engine::default();
        let result = engine.run_tran(&netlist, 201e-9, max_step).unwrap();
        (result, engine.convergence_quality().timestep_reductions)
    };
    // Ideal D/A jumps now restart integration directly. Use an interval large
    // enough for the native RC curvature to exercise actual truncation retries.
    let (coarse, rejected) = run_replay(4e-9);
    let (fine, _) = run_replay(2e-11);
    assert!(
        rejected > 0,
        "the candidate rollback must actually be exercised"
    );
    for (node, expected) in [("clk", 41), ("qdiv", 21)] {
        let left = coarse.digital_trace_named(node).unwrap();
        let right = fine.digital_trace_named(node).unwrap();
        assert_eq!(left.len(), expected);
        assert_eq!(left.len(), right.len());
        for (left, right) in left.iter().zip(right) {
            assert_eq!(left.value, right.value);
            assert!((left.time - right.time).abs() < 1e-22);
        }
    }
}

#[test]
fn shared_hdl_xspice_events_replay_off_grid_after_rejected_analog_steps() {
    let source = ModelFile::new(
        "shared_clock",
        r#"
`timescale 1ns/1ps
module shared_clock(clk,future);
 output clk,future; reg clk,future;
 initial clk=0;
 always #5 clk=~clk;
 initial begin future=0; #10.101 future=1; end
endmodule
"#,
    );
    let sink = ModelFile::new(
        "shared_divider",
        r#"
`timescale 1ns/1ps
module shared_divider(fromx,future,q,captured);
 input fromx,future; wire fromx,future;
 output q,captured; reg q,captured; reg seen;
 initial begin q=0; captured=1; seen=0; end
 always @(posedge fromx) begin
   q<=~q;
   if ($realtime>0 && !seen) begin captured<=future; seen<=1; end
 end
endmodule
"#,
    );
    let deck = format!(
        "* shared HDL/XSPICE events with a native RC load\n\
         Xclock clk future shared_clock\n\
         Ainv clk fromx inverter\n\
         .model inverter d_inverter (rise_delay=100.6p fall_delay=100.6p)\n\
         Xdivider fromx future qdiv captured shared_divider\n\
         R1 qdiv out 1k\nC1 out 0 10p\n\
         .va \"{}\" shared_clock\n.va \"{}\" shared_divider\n.end\n",
        source.deck_path(),
        sink.deck_path()
    );
    let run_replay = |max_step| {
        let netlist = Netlist::parse(&deck).unwrap();
        let engine = Engine::default();
        let result = engine.run_tran(&netlist, 201e-9, max_step).unwrap();
        (result, engine.convergence_quality().timestep_reductions)
    };
    let (coarse, rejected) = run_replay(1e-9);
    let (fine, _) = run_replay(2e-11);
    assert!(
        rejected > 0,
        "the native stepper must reject an actual trial"
    );
    for (node, expected) in [
        ("clk", 41),
        ("fromx", 41),
        ("qdiv", 21),
        ("captured", 2),
        ("future", 2),
    ] {
        let left = coarse.digital_trace_named(node).unwrap();
        let right = fine.digital_trace_named(node).unwrap();
        assert_eq!(left.len(), expected, "{node}: {left:?}");
        assert_eq!(left.len(), right.len(), "{node}");
        for (left, right) in left.iter().zip(right) {
            assert_eq!(left.value, right.value, "{node}");
            assert!(
                (left.time - right.time).abs() < 2e-20,
                "{node}: {left:?} vs {right:?}"
            );
        }
    }
    for (index, point) in coarse
        .digital_trace_named("fromx")
        .unwrap()
        .iter()
        .enumerate()
        .skip(1)
    {
        let expected = index as f64 * 5e-9 + 100.6e-12;
        assert!(
            (point.time - expected).abs() < 2e-20,
            "{point:?}, expected {expected:.16e}"
        );
    }
    let captured = coarse.digital_trace_named("captured").unwrap();
    let future = coarse.digital_trace_named("future").unwrap();
    assert_eq!(
        final_state(&coarse, "captured"),
        rspice_core::xspice::DigitalState::Zero
    );
    assert!((captured[1].time - 10.1006e-9).abs() < 2e-20);
    assert!((future[1].time - 10.101e-9).abs() < 2e-20);
    assert!(
        captured[1].time < future[1].time,
        "rounded reporting time must not consume a future timer"
    );
    let out = waveform(&coarse, "out");
    assert!(out.iter().any(|v| *v > 2.0) && out.iter().any(|v| *v < 1.0));
}

#[test]
fn behavioral_voltage_reads_retain_physical_hdl_boundaries() {
    let source = ModelFile::new(
        "observed_bits",
        r#"
module observed_bits(q); output [2:0] q; reg [2:0] q;
 initial begin q=0; #1 q=3'b111; #1 q=0; end
endmodule
"#,
    );
    let deck = format!(
        "* physical observation is a domain boundary\nXbits qv qi free observed_bits\nBvoltage vmirror 0 V=V(qv)\nBcurrent imirror 0 I=V(qi)/1000\nRload imirror 0 1k\n.va \"{}\" observed_bits\n.end\n",
        source.deck_path()
    );
    let result = run(&deck, 3e-9, 0.1e-9);
    for node in ["qv", "qi"] {
        assert!(
            waveform(&result, node)
                .iter()
                .any(|value| (value - 3.3).abs() < 1e-8)
        );
    }
    for (mirror, input, sign) in [("vmirror", "qv", 1.0), ("imirror", "qi", -1.0)] {
        for (actual, input) in waveform(&result, mirror)
            .iter()
            .zip(waveform(&result, input))
        {
            assert!(
                (actual - sign * input).abs() < 1e-8,
                "{mirror} must observe the electrical voltage"
            );
        }
    }
    // `free` is the bit the deck neither loads nor reads, and it is driven all
    // the same: one discrete endpoint and no analog element leaves an analog
    // node whose only driver is the D/A source, so it follows its own bit up to
    // the supply and back down. What observing a bit changes is which bits a
    // behavioral source can read back — not which bits exist electrically.
    // This assertion used to require 0 V forever, which is the unloaded-output
    // defect stated as an expectation: the net had lost its bridge but kept the
    // row, so nothing drove it.
    let free_wave = waveform(&result, "free");
    assert!(
        free_wave.iter().any(|value| (value - 3.3).abs() < 1e-8),
        "an unobserved bit is still driven to its own supply level"
    );
    assert!(
        free_wave
            .first()
            .is_some_and(|value: &f64| value.abs() < 1e-8)
            && free_wave
                .last()
                .is_some_and(|value: &f64| value.abs() < 1e-8),
        "and it follows its bit back down when the module clears it"
    );
    let free = result.digital_trace_named("free").unwrap();
    assert_eq!(free.len(), 3);
    assert_eq!(free[1].value.state, rspice_core::xspice::DigitalState::One);
}

#[test]
fn linked_real_conditional_events_skip_unknown_inputs_and_drive_spice_loads() {
    conditional_event_circuit("select ? level : data");
}

#[test]
fn linked_four_state_conditional_events_skip_unknown_inputs_and_drive_spice_loads() {
    conditional_event_circuit("select ? $realtobits(level) : $realtobits(data + 0.0)");
}

#[test]
fn linked_logical_events_skip_unknown_inputs_and_drive_spice_loads() {
    conditional_event_circuit("!select && (data + 0.0)");
    conditional_event_circuit("select || !(data + 0.0)");
}

fn conditional_event_circuit(event: &str) {
    let source = ModelFile::new(
        "conditional_source",
        r#"
`timescale 1ns/1ps
module conditional_source(data);
 output [3:0] data; reg [3:0] data;
 initial begin data=4'bx; #1 data=7; end
endmodule
"#,
    );
    let receiver = ModelFile::new(
        "conditional_receiver",
        &r#"
`timescale 1ns/1ps
module conditional_receiver(data,q);
 input [3:0] data; wire [3:0] data;
 output q; reg q;
 parameter real SWITCH=2.0;
 reg select; real level;
 initial begin select=1; level=2.5; q=0;
   @(EVENT_EXPRESSION) q=(select ? level : data)>6.5;
 end
 initial #SWITCH select=0;
endmodule
"#
        .replace("EVENT_EXPRESSION", event),
    );
    let deck = format!(
        "* conditional event programs across linked instances and native loads\n.param vcc=1\nXs d3 d2 d1 d0 conditional_source\nXa d3 d2 d1 d0 qa conditional_receiver SWITCH=2\nXb d3 d2 d1 d0 qb conditional_receiver SWITCH=3\nRa qa 0 1k\nRb qb 0 1k\nCa qa 0 1p\nCb qb 0 1p\n.va \"{}\" conditional_source\n.va \"{}\" conditional_receiver\n.end\n",
        source.deck_path(),
        receiver.deck_path()
    );
    let result = run(&deck, 5e-9, 0.1e-9);
    for (node, time) in [("qa", 2e-9), ("qb", 3e-9)] {
        let events = result.digital_trace_named(node).unwrap();
        assert_eq!(
            events.len(),
            2,
            "{node}: inactive input must not wake the receiver"
        );
        assert!(
            (events[1].time - time).abs() < 1e-22,
            "{node}: {:?}",
            events
        );
        assert!(
            (waveform(&result, node).last().unwrap() - 1.0 / 1.02).abs() < 1e-8,
            "{node}: native RC load must settle to the driven level"
        );
    }
}

#[test]
fn digital_flow_probes_observe_named_sources_and_parallel_branch_identity() {
    sampled_flow_circuit(true);
}

#[test]
fn declaration_only_outputs_drive_loaded_spice_nodes_at_startup() {
    let model = ModelFile::new(
        "initialized_outputs",
        "module initialized_outputs(q); output [0:1] q; reg [0:1] q=2'b10; endmodule",
    );
    let deck = format!(
        "* declaration-only outputs\n.param vcc=1\nXq high low initialized_outputs\nRh high 0 1k\nRl low 0 1k\n.va \"{}\" initialized_outputs\n.end\n",
        model.deck_path()
    );
    let result = run(&deck, 1e-9, 0.1e-9);
    for (node, expected, state) in [
        ("high", 1.0 / 1.02, rspice_core::xspice::DigitalState::One),
        ("low", 0.0, rspice_core::xspice::DigitalState::Zero),
    ] {
        assert!(
            waveform(&result, node)
                .iter()
                .all(|value| (value - expected).abs() < 1e-8),
            "{node}"
        );
        let events = result.digital_trace_named(node).unwrap();
        assert_eq!(events.len(), 1, "{node}: {events:?}");
        assert_eq!(events[0].time, 0.0);
        assert_eq!(events[0].value.state, state);
    }
}

#[test]
fn analog_variable_reads_share_the_candidate_with_spice_loads_and_digital_inputs() {
    let model = ModelFile::new(
        "variable_sampler",
        r#"
`timescale 1ns/1ps
module variable_sampler(p,q);
 inout p; electrical p; output q; reg q=0;
 parameter real LOAD=1000;
 integer gain[2:1]='{32'bx,-2}; reg signed [7:0] adjustment[-2:-1]='{-1,8'bz}; reg startup_ok;
 reg [95:0] selected[-2:-1]='{96'hxxxx_xxxx_xxxx_xxxx_xxxx_xxff,96'bz};
 integer selection_word=-2, selection_bit=7;
 real measured[-2:-1],period[5:4]='{9,1.537e-9}; integer count,enabled,index;
 integer codes[-1:-2];
 analog begin
   measured[-2]=gain[1]*V(p); measured[-1]=-gain[1]*V(p);
   codes[-2]=gain[1]; codes[-1]=-gain[1];
   @(timer(0,period[4],0,enabled)) count=-3;
   I(p)<+(V(p)-gain[1]+adjustment[-2]-255+(2.0**3.0**2.0-64.0)
     +selected[-2][7:4]*16+selected[-2][3:0]-255
     +selected[selection_word][selection_bit]-1)/1000;
 end
 initial begin : sample
   reg signed [4:0] initial_gain=-(2 ** 4);
   integer local_gain[1:0]='{initial_gain,100};
   local_gain[1][3:2]<=#1 2'b10;
   period[4]=1.537e-9; enabled=1; index=-2;
   startup_ok=(measured[index]-4*LOAD/(1000+LOAD)<1e-8)
     && (measured[index]-4*LOAD/(1000+LOAD)>-1e-8);
   @(local_gain[1]); index=0; selection_bit=0; index[selection_bit]=1;
   gain[index]=local_gain[1]**1; selection_bit=2;
   local_gain[1][selection_bit]=1; gain[index][selection_bit]=local_gain[1][selection_bit]; index=-1;
   selected[-1][15]=1; selection_word=-1; selection_bit=15;
   // The analog block reads these writes from the first instant after this
   // tick, so what it computed from them is sampled a tick later.
   #1 q=startup_ok && (count==-3) && (adjustment[-2]==-1)
     && count[31] && (count[3:0]==13)
     && codes[-2][31] && (codes[-2][3:0]==12) && (codes[index][3:0]==4)
     && (measured[index]+16*LOAD/(1000+LOAD)<1e-8)
     && (measured[index]+16*LOAD/(1000+LOAD)>-1e-8);
 end
endmodule
"#,
    );
    let deck = format!(
        "* retained variables and coupled discrete inputs\n.param vcc=1\nXa pa qa variable_sampler LOAD=1000\nXb pb qb variable_sampler LOAD=2000\nRa pa 0 1k\nRb pb 0 2k\nRqa qa 0 1k\nRqb qb 0 1k\nCqa qa 0 1p\nCqb qb 0 1p\n.va \"{}\" variable_sampler\n.end\n",
        model.deck_path()
    );
    let result = run(&deck, 3e-9, 0.1e-9);
    let timer_error = result
        .time
        .iter()
        .map(|time| (time - 1.537e-9).abs())
        .fold(f64::INFINITY, f64::min);
    assert!(
        timer_error < 1e-18,
        "event-only period input missed its analog breakpoint by {timer_error:e} s"
    );
    for (node, expected) in [("pa", -2.0), ("pb", -8.0 / 3.0)] {
        assert!(
            (waveform(&result, node).last().unwrap() - expected).abs() < 1e-8,
            "{node}"
        );
    }
    for node in ["qa", "qb"] {
        let events = result.digital_trace_named(node).unwrap();
        assert_eq!(events.len(), 2, "{node}: {events:?}");
        assert_eq!(
            events[1].value.state,
            rspice_core::xspice::DigitalState::One
        );
        assert!((events[1].time - 2e-9).abs() < 1e-22, "{node}: {events:?}");
        assert!(
            (waveform(&result, node).last().unwrap() - 1.0 / 1.02).abs() < 1e-8,
            "{node}"
        );
    }
}

#[test]
fn digital_flow_probes_observe_anonymous_sources_and_reversed_direction() {
    sampled_flow_circuit(false);
}

fn sampled_flow_circuit(named_source: bool) {
    let (source_branch, sense, reverse) = if named_source {
        ("supply", "I(supply)", "-I(<supply>)")
    } else {
        ("p,n", "I(p,n)", "I(n,p)")
    };
    let model = ModelFile::new(
        "flow_sampler",
        &format!(
            r#"
`timescale 1ns/1ps
module flow_sampler(p,n,q);
 inout p,n; electrical p,n;
 output q; reg q;
 branch(p,n) supply,a; branch(n,p) b;
 parameter real LOAD=1000.0;
 real sample_i, reverse_i, a_i, b_i, p_i, n_i, sample_v;
 analog begin
   V({source_branch})<+2.0;
   I(a)<+0.003+ddt(1e-12*V(p,n));
   I(b)<+0.001;
 end
 initial begin
   q=0;
   #1;
   sample_i={sense}; reverse_i={reverse};
   a_i=I(a); b_i=I(<b>); p_i=I(<p>); n_i=I(<n>); sample_v=V(b);
   q=(sample_i+2.0/LOAD+0.002<1e-9) && (sample_i+2.0/LOAD+0.002>-1e-9)
     && (reverse_i+sample_i<1e-9) && (reverse_i+sample_i>-1e-9)
     && (a_i>0.002999999) && (a_i<0.003000001)
     && (b_i>0.000999999) && (b_i<0.001000001)
     && (p_i+2.0/LOAD<1e-9) && (p_i+2.0/LOAD>-1e-9)
     && (n_i-2.0/LOAD<1e-9) && (n_i-2.0/LOAD>-1e-9)
     && (sample_v<-1.999999) && (sample_v>-2.000001);
 end
endmodule
"#
        ),
    );
    let deck = format!(
        "* physical branch samples in linked mixed modules\n.param vcc=1\nXa pa 0 qa flow_sampler LOAD=1000\nXb pb 0 qb flow_sampler LOAD=2000\nRa pa 0 1k\nRb pb 0 2k\nCa pa 0 1p\nCb pb 0 2p\nRqa qa 0 1k\nRqb qb 0 1k\n.va \"{}\" flow_sampler\n.end\n",
        model.deck_path()
    );
    let result = run(&deck, 2e-9, 0.1e-9);
    for node in ["qa", "qb"] {
        let events = result.digital_trace_named(node).unwrap();
        assert_eq!(events.len(), 2, "{node}: {events:?}");
        assert_eq!(
            events[1].value.state,
            rspice_core::xspice::DigitalState::One,
            "{node}"
        );
        assert!((events[1].time - 1e-9).abs() < 1e-22, "{node}: {events:?}");
        assert!(
            (waveform(&result, node).last().unwrap() - 1.0 / 1.02).abs() < 1e-8,
            "{node}"
        );
    }
    for node in ["pa", "pb"] {
        assert!(
            waveform(&result, node)
                .iter()
                .all(|v| (*v - 2.0).abs() < 1e-9),
            "{node}"
        );
    }
}

#[test]
fn integer_output_ports_drive_spice_loaded_mixed_instances() {
    let model = ModelFile::new(
        "integer_port_sampler",
        r#"
`timescale 1ns/1ps
module integer_leaf(output integer code=BASE);
 parameter integer BASE=-2;
 initial #1 code=2*BASE;
endmodule
module integer_source(output wire [7:0] code);
 parameter integer BASE=-2, DEPTH=1;
 generate if(DEPTH>0) begin : descend
   integer_source #(.BASE(BASE),.DEPTH(DEPTH-1)) next(code);
 end else begin : terminal
   integer_leaf #(.BASE(BASE)) leaf(code);
 end endgenerate
endmodule
module integer_port_sampler(p,q);
 inout p; electrical p; output reg q=0;
 parameter integer START=-2;
 wire [7:0] code; reg configured;
 integer_source #(.BASE(START),.DEPTH(-START)) source(code);
 generate if(START < -2) begin : larger
   initial configured=1;
 end else begin : smaller
   initial configured=0;
 end endgenerate
 analog I(p)<+(V(p)-(code-256.0))/1000;
 initial #1.001 q=(code==2*START+256) && (configured==(START < -2));
endmodule
"#,
    );
    let deck = format!(
        "* integer output drives a mixed hierarchy\n.param vcc=1\nXa pa qa integer_port_sampler\nXb pb qb integer_port_sampler START=-3\nRa pa 0 1k\nRb pb 0 2k\nRqa qa 0 1k\nRqb qb 0 1k\nCqa qa 0 1p\nCqb qb 0 1p\n.va \"{}\" integer_port_sampler module=integer_port_sampler\n.end\n",
        model.deck_path()
    );
    let result = run(&deck, 2e-9, 0.1e-9);
    for (node, initial, final_value) in [("pa", -1.0, -2.0), ("pb", -2.0, -4.0)] {
        let values = waveform(&result, node);
        assert!(
            (values[0] - initial).abs() < 1e-8,
            "{node}: initial {}",
            values[0]
        );
        assert!(
            (values.last().unwrap() - final_value).abs() < 1e-8,
            "{node}: final {:?}",
            values.last()
        );
    }
    for node in ["qa", "qb"] {
        let events = result.digital_trace_named(node).unwrap();
        assert_eq!(events.len(), 2, "{node}: {events:?}");
        assert_eq!(events[0].time, 0.0);
        assert_eq!(
            events[0].value.state,
            rspice_core::xspice::DigitalState::Zero
        );
        assert_eq!(
            events[1].value.state,
            rspice_core::xspice::DigitalState::One
        );
        assert!(
            (events[1].time - 1.001e-9).abs() < 1e-22,
            "{node}: {events:?}"
        );
    }
}

#[test]
fn typed_parameter_defaults_match_across_domains_and_spice_overrides() {
    let packed = vec!["8'd1"; 600].join("+");
    let model = ModelFile::new(
        "typed_parameter_defaults",
        &format!(
            r#"
`timescale 1ns/1ps
module typed_parameter_defaults(p,q);
 inout p; electrical p; output reg q=0;
 parameter K=8'd255+8'd2;
 parameter real R=8'd255+8'd1;
 parameter integer CARRY={packed};
 parameter PACKED={{8'd1,({packed})}};
 parameter real TARGET=CARRY+K+R+PACKED-344;
 parameter integer MODE=0;
 localparam LOCAL=8'd255+8'd2;
 analog I(p)<+(V(p)-(TARGET+LOCAL))/1000;
 initial #1 begin
   if(MODE==0) q=(K==1)&&(R==0)&&(CARRY==600)&&(TARGET==601)&&(LOCAL==1)&&(PACKED==344);
   else q=(K==7)&&(R==2.5)&&(CARRY==3)&&(TARGET==12.5)&&(LOCAL==1)&&(PACKED==344);
 end
endmodule
"#
        ),
    );
    let deck = format!(
        "* shared typed parameter defaults\n.param vcc=1\nXa pa qa typed_parameter_defaults\nXb pb qb typed_parameter_defaults K=7 R=2.5 CARRY=3 MODE=1\nRa pa 0 1k\nRb pb 0 2k\nRqa qa 0 1k\nRqb qb 0 1k\nCqa qa 0 1p\nCqb qb 0 1p\n.va \"{}\" typed_parameter_defaults module=typed_parameter_defaults\n.end\n",
        model.deck_path()
    );
    let result = run(&deck, 2e-9, 0.1e-9);
    for (node, expected) in [("pa", 301.0), ("pb", 9.0)] {
        assert!(
            waveform(&result, node)
                .iter()
                .all(|value| (value - expected).abs() < 1e-8),
            "{node}"
        );
    }
    for node in ["qa", "qb"] {
        let events = result.digital_trace_named(node).unwrap();
        assert_eq!(events.len(), 2, "{node}: {events:?}");
        assert_eq!(events[0].time, 0.0);
        assert_eq!(
            events[0].value.state,
            rspice_core::xspice::DigitalState::Zero
        );
        assert_eq!(
            events[1].value.state,
            rspice_core::xspice::DigitalState::One
        );
        assert!((events[1].time - 1e-9).abs() < 1e-22, "{node}: {events:?}");
    }
}
#[test]
fn real_negation_signed_zero_reaches_native_analog_equations() {
    let model = ModelFile::new(
        "signed_zero_negation",
        r#"
`timescale 1ns/1ps
module signed_zero_negation(p,q);
 inout p; electrical p; output reg q=0;
 parameter real START=0.0;
 real r;
 initial begin r=START; #1 r=-r; q=($realtobits(r)===64'h8000000000000000); end
 analog I(p)<+(V(p)-atan2(r,-1.0))/1000;
endmodule
"#,
    );
    let deck = format!(
        "* signed zero crosses the unified mixed engine\n.param vcc=1\n\
         Xa pa qa signed_zero_negation\nXb pb qb signed_zero_negation START=-0.0\n\
         Ra pa 0 1k\nRb pb 0 1k\nRqa qa 0 1k\nRqb qb 0 1k\n\
         .va \"{}\" signed_zero_negation\n.end\n",
        model.deck_path()
    );
    let result = run(&deck, 2e-9, 0.1e-9);
    for (node, initial) in [
        ("pa", std::f64::consts::FRAC_PI_2),
        ("pb", -std::f64::consts::FRAC_PI_2),
    ] {
        let voltage = waveform(&result, node);
        assert!(
            (voltage[0] - initial).abs() < 1e-8,
            "{node}: initial {}",
            voltage[0]
        );
        assert!(
            (voltage.last().unwrap() + initial).abs() < 1e-8,
            "{node}: after negation {}",
            voltage.last().unwrap()
        );
        for (&time, &value) in result.time.iter().zip(&voltage) {
            if time < 0.999e-9 {
                assert!((value - initial).abs() < 1e-8, "{node} at {time}: {value}");
            } else if time > 1.001e-9 {
                assert!((value + initial).abs() < 1e-8, "{node} at {time}: {value}");
            }
        }
    }
    let positive = result.digital_trace_named("qa").unwrap();
    assert_eq!(positive.len(), 2, "{positive:?}");
    assert_eq!(
        positive[1].value.state,
        rspice_core::xspice::DigitalState::One
    );
    assert!((positive[1].time - 1e-9).abs() < 1e-22);
    let negative = result.digital_trace_named("qb").unwrap();
    assert!(
        negative
            .iter()
            .all(|point| point.value.state == rspice_core::xspice::DigitalState::Zero)
    );
}

#[test]
fn packed_dependent_real_defaults_match_digital_values_after_spice_overrides() {
    let model = ModelFile::new(
        "packed_dependent",
        r#"
`timescale 1ns/1ps
module packed_dependent(p,c,l,q);
 inout p,c,l; electrical p,c,l; output reg q=0;
 parameter real BASE=2.5;
 parameter real RESULT=BASE+(8'd255+8'd2);
 parameter real CONCAT=BASE+{4'h3,(8'd255+8'd2)};
 localparam real LOCAL=BASE+(8'sh7f+8'sd1);
 analog begin
   I(p)<+(V(p)-RESULT)/1000;
   I(c)<+(V(c)-CONCAT)/1000;
   I(l)<+(V(l)-LOCAL)/1000;
 end
 initial #1 q=(RESULT==BASE+1)&&(CONCAT==BASE+769)&&(LOCAL==BASE-128);
endmodule
"#,
    );
    let deck = format!(
        "* packed dependent values\n.param vcc=1\n\
         Xa pa ca la qa packed_dependent\n\
         Xb pb cb lb qb packed_dependent BASE=10.5\n\
         Rpa pa 0 1k\nRca ca 0 1k\nRla la 0 1k\nRqa qa 0 1k\n\
         Rpb pb 0 1k\nRcb cb 0 1k\nRlb lb 0 1k\nRqb qb 0 1k\n\
         .va \"{}\" packed_dependent module=packed_dependent\n.end\n",
        model.deck_path()
    );
    let result = run(&deck, 2e-9, 0.1e-9);
    for (node, expected) in [
        ("pa", 1.75),
        ("ca", 385.75),
        ("la", -62.75),
        ("pb", 5.75),
        ("cb", 389.75),
        ("lb", -58.75),
    ] {
        assert!(
            waveform(&result, node)
                .iter()
                .all(|value| (value - expected).abs() < 1e-8),
            "{node}"
        );
    }
    for node in ["qa", "qb"] {
        let events = result.digital_trace_named(node).unwrap();
        assert_eq!(events.len(), 2, "{node}: {events:?}");
        assert_eq!(
            events[0].value.state,
            rspice_core::xspice::DigitalState::Zero
        );
        assert_eq!(
            events[1].value.state,
            rspice_core::xspice::DigitalState::One
        );
        assert!((events[1].time - 1e-9).abs() < 1e-22, "{node}: {events:?}");
    }
}

#[test]
fn exact_packed_parameters_drive_loaded_mixed_instances() {
    let model = ModelFile::new(
        "exact_packed",
        r#"
`timescale 1ns/1ps
module packed_local_driver(q);
 output reg q=0;
 parameter PATTERN=129'h1_00000000_00000000_00000000_000000xz;
 parameter COUNT=64'h20000000000001;
 localparam COPY=PATTERN;
 localparam MASKED=COPY & 129'h1_ffffffff_ffffffff_ffffffff_ffffff00;
 parameter FINAL=MASKED;
 initial #1 q=(COPY===129'h1_00000000_00000000_00000000_000000xz)
              &&(FINAL===129'h1_00000000_00000000_00000000_00000000)
              &&(COUNT===64'h20000000000001);
endmodule
module exact_packed(p,q);
 inout p; electrical p; output wire q;
 parameter PATTERN=129'h1_00000000_00000000_00000000_000000xz;
 parameter COUNT=64'h20000000000001;
 parameter real GAIN=2;
 localparam COPY=PATTERN;
 localparam real LOCAL_RESULT=GAIN+(COPY[15:8]+8'd255+8'd1);
 parameter real RESULT=LOCAL_RESULT;
 aliasparam STRENGTH=GAIN;
 packed_local_driver #(.PATTERN(COPY), .COUNT(COUNT)) driver(q);
 analog I(p)<+(V(p)-RESULT*q)/1000;
endmodule
"#,
    );
    let deck = format!(
        "* exact packed parameters\n.param vcc=1\n\
         Xa pa qa exact_packed\nXb pb qb exact_packed STRENGTH=4\n\
         Rpa pa 0 1k\nRqa qa 0 1k\nRpb pb 0 1k\nRqb qb 0 1k\n\
         .va \"{}\" exact_packed module=exact_packed\n.end\n",
        model.deck_path()
    );
    let result = run(&deck, 2e-9, 0.1e-9);
    for (node, settled) in [("pa", 1.0), ("pb", 2.0)] {
        let values = waveform(&result, node);
        for (&time, &value) in result.time.iter().zip(&values) {
            if time < 0.9e-9 {
                assert!(value.abs() < 1e-8, "{node} at {time}: {value}");
            } else if time > 1.1e-9 {
                assert!((value - settled).abs() < 1e-8, "{node} at {time}: {value}");
            }
        }
        assert!((values.last().unwrap() - settled).abs() < 1e-8);
    }
    for node in ["qa", "qb"] {
        let events = result.digital_trace_named(node).unwrap();
        assert_eq!(events.len(), 2, "{node}: {events:?}");
        assert_eq!(
            events[0].value.state,
            rspice_core::xspice::DigitalState::Zero
        );
        assert_eq!(
            events[1].value.state,
            rspice_core::xspice::DigitalState::One
        );
        assert!((events[1].time - 1e-9).abs() < 1e-22, "{node}: {events:?}");
    }
}

#[test]
fn exact_localparams_keep_analog_only_decks_on_the_analog_route() {
    let model = ModelFile::new(
        "analog_locals",
        r#"
module analog_local_leaf(p);
 inout p; electrical p;
 localparam WORD=129'h1_00000000_00000000_00000000_000001xz;
 localparam real LEVEL=WORD[15:8]+0.0;
 analog I(p)<+(V(p)-LEVEL)/1000;
endmodule
module analog_local_top(p);
 inout p; electrical p;
 analog_local_leaf child(p);
endmodule
"#,
    );
    let deck = format!(
        "* analog exact locals\nXp p analog_local_top\nRp p 0 1k\n\
         .va \"{}\" analog_local_top module=analog_local_top\n.end\n",
        model.deck_path()
    );
    let result = run(&deck, 2e-9, 0.1e-9);
    assert!(result.digital_traces.is_empty());
    for value in waveform(&result, "p") {
        assert!((value - 0.5).abs() < 1e-8, "{value}");
    }
}

#[test]
fn implicit_parameter_types_drive_both_halves_of_loaded_mixed_instances() {
    let model = ModelFile::new(
        "inferred_parameters",
        r#"
`timescale 1ns/1ps
module inferred_parameters(p,q);
 inout p; electrical p; output reg q=0;
 parameter P=5;
 parameter Q=P/2;
 localparam L=P/2;
 parameter RESULT=Q+L;
 parameter real EXPECTED=4;
 initial #1 q=(RESULT==EXPECTED);
 analog I(p)<+(V(p)-(RESULT+(L-Q))*q)/1000;
endmodule
"#,
    );
    // The absent override retains P's integer default. The scalar SPICE
    // override API supplies a real: the same value 5 then changes division.
    let deck = format!(
        "* inferred parameter types\n.param vcc=1\n\
         Xa pa qa inferred_parameters\n\
         Xb pb qb inferred_parameters P=5.0 EXPECTED=5\n\
         Rpa pa 0 1k\nRqa qa 0 1k\nRpb pb 0 1k\nRqb qb 0 1k\n\
         .va \"{}\" inferred_parameters module=inferred_parameters\n.end\n",
        model.deck_path()
    );
    let result = run(&deck, 2e-9, 0.1e-9);
    for (node, settled) in [("pa", 2.0), ("pb", 2.5)] {
        let values = waveform(&result, node);
        for (&time, &value) in result.time.iter().zip(&values) {
            if time < 0.9e-9 {
                assert!(value.abs() < 1e-8, "{node} at {time}: {value}");
            } else if time > 1.1e-9 {
                assert!((value - settled).abs() < 1e-8, "{node} at {time}: {value}");
            }
        }
        assert!((values.last().unwrap() - settled).abs() < 1e-8);
    }
    for node in ["qa", "qb"] {
        let events = result.digital_trace_named(node).unwrap();
        assert_eq!(events.len(), 2, "{node}: {events:?}");
        assert_eq!(
            events[0].value.state,
            rspice_core::xspice::DigitalState::Zero
        );
        assert_eq!(
            events[1].value.state,
            rspice_core::xspice::DigitalState::One
        );
        assert!((events[1].time - 1e-9).abs() < 1e-22, "{node}: {events:?}");
    }
}

#[test]
fn declared_packed_parameters_specialize_both_halves_of_loaded_mixed_instances() {
    let model = ModelFile::new(
        "declared_packed_parameters",
        r#"
`timescale 1ns/1ps
module declared_packed_parameters(p,q);
 inout p; electrical p; output reg q=0;
 parameter integer W=8;
 parameter real BASE=273;
 parameter [W-1:0] CODE=BASE+1;
 parameter real LEVEL=CODE+0.0;
 parameter real EXPECTED=18;
 initial #1 q=(CODE==EXPECTED);
 analog I(p)<+(V(p)-LEVEL*q)/1000;
endmodule
"#,
    );
    let deck = format!(
        "* declared packed parameter specialization\n.param vcc=1\n\
         Xa pa qa declared_packed_parameters\n\
         Xb pb qb declared_packed_parameters W=4 EXPECTED=2\n\
         Rpa pa 0 1k\nRqa qa 0 1k\nRpb pb 0 1k\nRqb qb 0 1k\n\
         .va \"{}\" declared_packed_parameters module=declared_packed_parameters\n.end\n",
        model.deck_path()
    );
    let result = run(&deck, 2e-9, 0.1e-9);
    for (node, settled) in [("pa", 9.0), ("pb", 1.0)] {
        let values = waveform(&result, node);
        for (&time, &value) in result.time.iter().zip(&values) {
            if time < 0.9e-9 {
                assert!(value.abs() < 1e-8, "{node} at {time}: {value}");
            } else if time > 1.1e-9 {
                assert!((value - settled).abs() < 1e-8, "{node} at {time}: {value}");
            }
        }
        assert!((values.last().unwrap() - settled).abs() < 1e-8);
    }
    for node in ["qa", "qb"] {
        let events = result.digital_trace_named(node).unwrap();
        assert_eq!(events.len(), 2, "{node}: {events:?}");
        assert_eq!(
            events[0].value.state,
            rspice_core::xspice::DigitalState::Zero
        );
        assert_eq!(
            events[1].value.state,
            rspice_core::xspice::DigitalState::One
        );
        assert!((events[1].time - 1e-9).abs() < 1e-22, "{node}: {events:?}");
    }
}

#[test]
fn analog_child_packed_parameters_specialize_in_loaded_mixed_instances() {
    let model = ModelFile::new(
        "analog_child_packed",
        r#"
`timescale 1ns/1ps
module packed_child(p);
 inout p; electrical p;
 parameter integer W=8;
 parameter [W-1:0] CODE=16'h1234;
 parameter real LEVEL=CODE+0.0;
 analog I(p)<+(V(p)-LEVEL)/1000;
endmodule
module mixed_parent(p,q);
 inout p; electrical p; output reg q=0;
 parameter integer WIDTH=4;
 packed_child #(.W(WIDTH)) child(p);
 initial #1 q=1;
 analog I(p)<+(-1.0*q)/1000.0;
endmodule
"#,
    );
    let deck = format!(
        "* analog child packed specialization\n.param vcc=1\n\
         Xa pa qa mixed_parent\n\
         Xb pb qb mixed_parent WIDTH=8\n\
         Rpa pa 0 1k\nRqa qa 0 1k\nRpb pb 0 1k\nRqb qb 0 1k\n\
         .va \"{}\" mixed_parent module=mixed_parent\n.end\n",
        model.deck_path()
    );
    let result = run(&deck, 2e-9, 0.1e-9);
    for (node, before, after) in [("pa", 2.0, 2.5), ("pb", 26.0, 26.5)] {
        let values = waveform(&result, node);
        for (&time, &value) in result.time.iter().zip(&values) {
            if time < 0.9e-9 {
                assert!((value - before).abs() < 1e-8, "{node} at {time}: {value}");
            } else if time > 1.1e-9 {
                assert!((value - after).abs() < 1e-8, "{node} at {time}: {value}");
            }
        }
        assert!((values.last().unwrap() - after).abs() < 1e-8);
    }
    for node in ["qa", "qb"] {
        let events = result.digital_trace_named(node).unwrap();
        assert_eq!(events.len(), 2, "{node}: {events:?}");
        assert_eq!(
            events[0].value.state,
            rspice_core::xspice::DigitalState::Zero
        );
        assert_eq!(
            events[1].value.state,
            rspice_core::xspice::DigitalState::One
        );
        assert!((events[1].time - 1e-9).abs() < 1e-22, "{node}: {events:?}");
    }
}

#[test]
fn instance_specialization_allocates_analog_generated_nodes_and_branches() {
    let model = ModelFile::new(
        "analog_generated_bank",
        r#"
module bank_cell(p);
 inout p; electrical p; electrical inside;
 parameter integer W=4;
 parameter [W-1:0] CODE=16'h1234;
 parameter real GAIN=1;
 parameter real LEVEL=CODE+0.0;
 analog begin
  I(p,inside)<+V(p,inside)/1000;
  V(inside)<+LEVEL*GAIN;
 end
endmodule
module analog_bank(p);
 inout p; electrical p;
 parameter integer WIDTH=4 from [1:16];
 aliasparam SIZE=WIDTH;
 parameter integer COUNT=0 from [0:4];
 parameter real GAIN=1;
 genvar i;
 generate for(i=0;i<COUNT;i=i+1) begin:cells
  bank_cell #(.W(WIDTH),.GAIN(GAIN)) item(p);
 end endgenerate
endmodule
"#,
    );
    let deck = format!(
        "* analog structural instance specialization\n\
         Xa pa analog_bank\n\
         Xb pb analog_bank SIZE=8 COUNT=2\n\
         Xc pc analog_bank COUNT=1 WIDTH=4 GAIN=3\n\
         Xd pd analog_bank SIZE=8 COUNT=2\n\
         Ra pa 0 1k\nRb pb 0 1k\nRc pc 0 1k\nRd pd 0 1k\n\
         .va \"{}\" analog_bank module=analog_bank\n.end\n",
        model.deck_path()
    );
    let result = run(&deck, 1e-9, 0.25e-9);
    assert!(result.digital_traces.is_empty());
    for (node, expected) in [
        ("pa", 0.0),
        ("pb", 104.0 / 3.0),
        ("pc", 6.0),
        ("pd", 104.0 / 3.0),
    ] {
        for value in waveform(&result, node) {
            assert!((value - expected).abs() < 1e-8, "{node}: {value}");
        }
    }
}

#[test]
fn instance_specialization_selects_the_effective_analog_or_mixed_route() {
    // Exercise both directions from the cached source: a process absent in the
    // default model becomes live, and a removed process leaves an AC-capable
    // analog device. The internal integer belongs to whichever domain uses it.
    for default in [0, 1] {
        let model = ModelFile::new(
            "generated_process",
            &format!(
                r#"
`timescale 1ns/1ps
module generated_process(p);
 inout p; electrical p;
 parameter integer ENABLE={default};
 integer q=0;
 generate if(ENABLE) begin:active
  initial #1 q=1;
 end endgenerate
 analog I(p)<+(V(p)-q)/1000;
endmodule
"#
            ),
        );
        for enabled in [0, 1] {
            let deck = format!(
                "* generated process route selection\n\
                 X1 p generated_process ENABLE={enabled}\nR1 p 0 1k\n\
                 .va \"{}\" generated_process module=generated_process\n.end\n",
                model.deck_path()
            );
            let result = run(&deck, 2e-9, 0.1e-9);
            let values = waveform(&result, "p");
            for (&time, &value) in result.time.iter().zip(&values) {
                if time < 0.9e-9 || enabled == 0 {
                    assert!(
                        value.abs() < 1e-8,
                        "default={default} enabled={enabled}: {time}: {value}"
                    );
                } else if time > 1.1e-9 {
                    assert!(
                        (value - 0.5).abs() < 1e-8,
                        "default={default}: {time}: {value}"
                    );
                }
            }
            if enabled == 0 {
                assert!(result.digital_traces.is_empty());
                Engine::default()
                    .run_ac(&Netlist::parse(&deck).unwrap(), &[1e3, 1e4])
                    .expect("removing the only digital process restores analog AC eligibility");
            }
        }
    }
}

#[test]
fn packed_instance_parameters_and_aliases_specialize_both_execution_routes() {
    for mixed in [false, true] {
        let process = if mixed { "initial #1 q=2;" } else { "" };
        let model = ModelFile::new(
            "packed_instance_parameters",
            &format!(
                r#"
`timescale 1ns/1ps
module packed_instance(p);
 inout p; electrical p;
 parameter [7:0] CODE=4;
 aliasparam PATTERN=CODE;
 parameter real GAIN=1;
 parameter real LEVEL=CODE+0.0;
 localparam [7:0] PRIVATE=7;
 integer q=1;
 {process}
 analog I(p)<+(V(p)-LEVEL*GAIN*q)/1000;
endmodule
"#
            ),
        );
        let deck = format!(
            "* packed instance parameters\n.param pattern=259\n\
             Xa pa packed_instance\n\
             Xb pb packed_instance CoDe={{pattern}} GAIN=2\n\
             Xc pc packed_instance PaTtErN=261\n\
             Xd pd packed_instance pattern=259 gain=2 m=2\n\
             Ra pa 0 1k\nRb pb 0 1k\nRc pc 0 1k\nRd pd 0 1k\n\
             .va \"{}\" packed_instance module=packed_instance\n.end\n",
            model.deck_path()
        );
        let result = run(&deck, 2e-9, 0.1e-9);
        for (node, before) in [("pa", 2.0), ("pb", 3.0), ("pc", 2.5), ("pd", 4.0)] {
            for (&time, &value) in result.time.iter().zip(waveform(&result, node).iter()) {
                let expected = if mixed && time > 1.1e-9 {
                    before * 2.0
                } else if time < 0.9e-9 || !mixed {
                    before
                } else {
                    continue;
                };
                assert!(
                    (value - expected).abs() < 1e-8,
                    "mixed={mixed}: {node} at {time}: {value}"
                );
            }
        }
        let private = format!(
            "* private packed parameter\nX1 p packed_instance PRIVATE=3\nR1 p 0 1k\n\
             .va \"{}\" packed_instance module=packed_instance\n.end\n",
            model.deck_path()
        );
        let error = Engine::default()
            .build_circuit(&Netlist::parse(&private).unwrap())
            .map(|_| ())
            .expect_err("local parameters are not instance parameters");
        let rspice_core::SimulationError::Elaboration(error) = error else {
            panic!("expected a typed elaboration error, got {error}");
        };
        assert_eq!(
            error.kind,
            rspice_core::ElaborationErrorKind::ParameterUnknown
        );
    }
}

#[test]
fn packed_instance_parameters_own_engine_control_names() {
    for mixed in [false, true] {
        let process = if mixed { "initial #1 q=1;" } else { "" };
        let model = ModelFile::new(
            "packed_control_names",
            &format!(
                r#"
`timescale 1ns/1ps
module packed_controls(p);
 inout p; electrical p;
 parameter [7:0] m=1;
 parameter [7:0] T=2;
 aliasparam temp=T;
 parameter [7:0] dtemp=3;
 parameter [7:0] R=4;
 aliasparam trise=R;
 parameter real LEVEL=m+T+dtemp+R+0.0;
 integer q=0;
 {process}
 analog I(p)<+(V(p)-LEVEL-q-($temperature-300.0))/1000;
endmodule
"#
            ),
        );
        // These are model values, including m=0. They must neither scale the
        // device nor override its 300 K temperature or conflict as offsets.
        let deck = format!(
            "* packed controls\n.options temp=26.85\n\
             X1 p packed_controls m=0 temp=8 dtemp=9 trise=10\nR1 p 0 1k\n\
             .va \"{}\" packed_controls module=packed_controls\n.end\n",
            model.deck_path()
        );
        let result = run(&deck, 2e-9, 0.1e-9);
        for (&time, &value) in result.time.iter().zip(waveform(&result, "p").iter()) {
            let expected = if mixed && time > 1.1e-9 {
                14.0
            } else if time < 0.9e-9 || !mixed {
                13.5
            } else {
                continue;
            };
            assert!(
                (value - expected).abs() < 1e-8,
                "mixed={mixed} at {time}: {value}"
            );
        }
    }
}

#[test]
fn packed_given_distinguishes_omitted_and_explicit_defaults_in_loaded_instances() {
    for mixed in [false, true] {
        let process = if mixed { "initial #1 q=1;" } else { "" };
        let model = ModelFile::new(
            "packed_given",
            &format!(
                r#"
`timescale 1ns/1ps
module packed_given(p);
 inout p; electrical p;
 parameter [7:0] CODE=4;
 aliasparam PATTERN=CODE;
 parameter real GAIN=1;
 parameter real LEVEL=$param_given(PATTERN)?10.0:1.0;
 integer q=0;
 {process}
 analog I(p)<+(V(p)-LEVEL-2*$param_given(CODE)-3*$param_given(GAIN)-q)/1000;
endmodule
"#
            ),
        );
        let deck = format!(
            "* packed supplied state\n\
             Xa pa packed_given\n\
             Xb pb packed_given CODE=4\n\
             Xc pc packed_given pattern=4\n\
             Xd pd packed_given CODE=4 GAIN=1\n\
             Xe pe packed_given GAIN=1\n\
             Ra pa 0 1k\nRb pb 0 1k\nRc pc 0 1k\nRd pd 0 1k\nRe pe 0 1k\n\
             .va \"{}\" packed_given module=packed_given\n.end\n",
            model.deck_path()
        );
        let result = run(&deck, 2e-9, 0.1e-9);
        for (node, before) in [
            ("pa", 0.5),
            ("pb", 6.0),
            ("pc", 6.0),
            ("pd", 7.5),
            ("pe", 2.0),
        ] {
            for (&time, &value) in result.time.iter().zip(waveform(&result, node).iter()) {
                let expected = if mixed && time > 1.1e-9 {
                    before + 0.5
                } else if time < 0.9e-9 || !mixed {
                    before
                } else {
                    continue;
                };
                assert!(
                    (value - expected).abs() < 1e-8,
                    "mixed={mixed}: {node} at {time}: {value}"
                );
            }
        }
    }
}

#[test]
fn constant_given_specializes_packed_values_before_selecting_instance_routes() {
    let model = ModelFile::new(
        "constant_given",
        r#"
`timescale 1ns/1ps
module constant_given(p);
 inout p; electrical p;
 parameter real INPUT=5.0;
 aliasparam USER=INPUT;
 parameter [($param_given(USER)?7:3):0] CODE=$param_given(USER)?9:3;
 parameter real LEVEL=CODE+0.0;
 integer q=0;
 generate if($param_given(USER)) begin:enabled
  initial #1 q=1;
 end endgenerate
 analog I(p)<+(V(p)-LEVEL-q)/1000;
endmodule
"#,
    );
    for assignment in ["", " INPUT=5", " user=5"] {
        let deck = format!(
            "* supplied-state instance specialization\nX1 p constant_given{assignment}\nR1 p 0 1k\n.va \"{}\" constant_given module=constant_given\n.end\n",
            model.deck_path(),
        );
        let supplied = !assignment.is_empty();
        let result = run(&deck, 2e-9, 0.1e-9);
        for (&time, &value) in result.time.iter().zip(waveform(&result, "p").iter()) {
            let expected = if !supplied {
                1.5
            } else if time < 0.9e-9 {
                4.5
            } else if time > 1.1e-9 {
                5.0
            } else {
                continue;
            };
            assert!(
                (value - expected).abs() < 1e-8,
                "{assignment:?} at {time}: {value}"
            );
        }
        if !supplied {
            assert!(result.digital_traces.is_empty());
            Engine::default()
                .run_ac(&Netlist::parse(&deck).unwrap(), &[1e3])
                .expect("the omitted parameter leaves an analog-only instance");
        }
    }
}

#[test]
fn parameter_array_shape_specialization_preserves_analog_and_mixed_instances() {
    for mixed in [false, true] {
        let source = if mixed {
            r#"
`timescale 1ns/1ps
module shaped(p);
 inout p; electrical p;
 parameter integer WIDTH=2;
 aliasparam SIZE=WIDTH;
 parameter real GAIN=1;
 integer cells[0:WIDTH-1]; integer i;
 initial begin
  for(i=0;i<WIDTH;i=i+1) cells[i]=i+1;
  #1 cells[WIDTH-1]=cells[WIDTH-1]+1;
 end
 analog I(p)<+(V(p)-GAIN*cells[WIDTH-1])/1000;
endmodule
"#
        } else {
            r#"
module shaped_leaf(p);
 inout p; electrical p;
 parameter integer N=2;
 parameter real GAIN=1;
 real cells[0:N-1]; integer i;
 analog begin
  for(i=0;i<N;i=i+1) cells[i]=(i+1)*GAIN;
  I(p)<+(V(p)-cells[N-1])/1000;
 end
endmodule
module shaped(p);
 inout p; electrical p;
 parameter integer WIDTH=2;
 aliasparam SIZE=WIDTH;
 parameter real GAIN=1;
 shaped_leaf #(.N(WIDTH),.GAIN(GAIN)) cell(p);
endmodule
"#
        };
        let model = ModelFile::new("parameter_shapes", source);
        let deck = format!(
            "* parameter-shaped instance storage\nXa pa shaped\nXb pb shaped size=4 GAIN=3\nXc pc shaped WIDTH=1 GAIN=2\nXd pd shaped SIZE=4 GAIN=3\nRa pa 0 1k\nRb pb 0 1k\nRc pc 0 1k\nRd pd 0 1k\n.va \"{}\" shaped module=shaped\n.end\n",
            model.deck_path()
        );
        let result = run(&deck, 2e-9, 0.1e-9);
        for (node, before, step) in [
            ("pa", 1.0, 0.5),
            ("pb", 6.0, 1.5),
            ("pc", 1.0, 1.0),
            ("pd", 6.0, 1.5),
        ] {
            for (&time, &value) in result.time.iter().zip(waveform(&result, node).iter()) {
                let expected = if mixed && time > 1.1e-9 {
                    before + step
                } else if !mixed || time < 0.9e-9 {
                    before
                } else {
                    continue;
                };
                assert!(
                    (value - expected).abs() < 1e-8,
                    "mixed={mixed}, {node} at {time}: {value} != {expected}"
                );
            }
        }
    }
}

#[test]
fn wreal4state_electrical_output_releases_to_the_load_and_refuses_unknown_voltage() {
    let model = ModelFile::new(
        "four_state_electrical",
        r#"
`timescale 1ns/1ps
module source4(q);
 output q; wreal4state q;
 parameter real LEVEL=1.0;
 reg drive=0;
 assign q=drive ? LEVEL : `wrealZState;
 initial begin #1 drive=1; #3 drive=0; #1 drive=1; end
endmodule
"#,
    );
    for reverse in [false, true] {
        let mut cards = ["Xa out source4 LEVEL=1", "Xb out source4 LEVEL=1"];
        if reverse {
            cards.reverse();
        }
        let deck = format!(
            "* four-state output with a pull-up\n{}\nV1 bias 0 3\nR1 bias out 1k\n\
             .va \"{}\" source4\n.end\n",
            cards.join("\n"),
            model.deck_path()
        );
        assert!((operating_point_at(&deck, "out").unwrap() - 3.0).abs() < 1e-8);
        let result = run(&deck, 7e-9, 0.1e-9);
        for (&time, value) in result.time.iter().zip(waveform(&result, "out")) {
            let ns = time * 1e9;
            let level = if (0.0..0.9).contains(&ns) || (4.1..4.9).contains(&ns) {
                3.0
            } else if (2.1..3.9).contains(&ns) || ns > 6.1 {
                1.0
            } else {
                continue;
            };
            assert!(
                (value - level).abs() < 1e-8,
                "t={time}: {value}, expected {level}"
            );
        }
        let conflict = deck.replace("Xb out source4 LEVEL=1", "Xb out source4 LEVEL=2");
        let error = error_for(&conflict, 3e-9, 0.1e-9);
        assert!(error.contains("wreal4state X"), "{error}");
    }
}

#[test]
fn wreal4state_esave_preserves_states_and_finite_numbers_for_ports_and_internal_nets() {
    let model = ModelFile::new(
        "four_state_trace",
        r#"
`timescale 1ns/1ps
module state_source(q);
 output q; wreal4state q, sense;
 reg drive, fault, sense$state;
 assign sense=fault ? `wrealXState : (drive ? 2.5 : `wrealZState);
 assign q=sense;
 initial begin
   drive=0; fault=0; sense$state=0;
   #1 drive=1; #1 drive=0; #1 drive=1; #1 fault=1; #1 sense$state=1;
 end
endmodule
module state_sink(q);
 input q; wreal4state q;
 reg saw_unknown;
 initial saw_unknown=0;
 always @(q) saw_unknown=(q == `wrealXState);
endmodule
"#,
    );
    // A lone output is an electrical node even without a load. Its
    // converter must diagnose X. An HDL reader makes data event-only.
    let open = format!(
        "* open output\nX1 data state_source\nR1 idle 0 1k\n\
         .va \"{}\" state_source module=state_source\n.end\n",
        model.deck_path()
    );
    let error = error_for(&open, 6e-9, 0.1e-9);
    assert!(error.contains("wreal4state X"), "{error}");
    let deck = format!(
        "* real state trace\nX1 data state_source\nX2 data state_sink\nR1 idle 0 1k\n\
         .va \"{0}\" state_source module=state_source\n.va \"{0}\" state_sink module=state_sink\n\
         .esave data x1.sense x1.sense$state x2.saw_unknown\n.end\n",
        model.deck_path()
    );
    let result = run(&deck, 6e-9, 0.1e-9);
    assert_eq!(
        result.event_only_node_kind("data"),
        Some(rspice_core::analysis::transient::EventOnlyNetKind::Real)
    );
    let seen = result.digital_trace_named("x2.saw_unknown").unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].value.state, Logic::Zero);
    assert_eq!(seen[1].value.state, Logic::One);
    assert!((seen[1].time - 4e-9).abs() < 1e-15);
    for (real, state) in [("data", "data$state"), ("x1.sense", "x1.sense$state$")] {
        let values = result.real_trace_named(real).unwrap();
        assert_eq!(values.len(), 1, "{real}: {values:?}");
        assert!((values[0].time - 1e-9).abs() < 1e-15);
        assert_eq!(values[0].value, 2.5);
        let states = result.digital_trace_named(state).unwrap();
        let expected = [
            Logic::HighZ,
            Logic::One,
            Logic::HighZ,
            Logic::One,
            Logic::Unknown,
        ];
        assert_eq!(states.len(), expected.len(), "{state}: {states:?}");
        for (tick, (point, level)) in states.iter().zip(expected).enumerate() {
            assert_eq!(point.value.state, level);
            assert!((point.time - tick as f64 * 1e-9).abs() < 1e-15);
        }
    }
    assert_eq!(
        result.digital_trace_named("x1.sense$state").unwrap()[0]
            .value
            .state,
        Logic::Zero
    );
    rspice_core::execution::event_vcd_document(
        "tran",
        &result.digital_traces,
        &result.real_traces,
        &[],
    )
    .unwrap();
}

#[test]
fn typed_event_boundaries_resolve_real_drivers_and_feed_loaded_analog_instances() {
    let model = ModelFile::new(
        "linked_real_ports",
        r#"
`timescale 1ns/1ps
module real_source(q);
 output q; wrealsum q;
 parameter real LEVEL=1;
 real value=0;
 initial begin value=LEVEL; #1 value=2*LEVEL; end
 assign q=value;
endmodule
module real_load(q,p);
 input q; wrealsum q;
 inout p; electrical p;
 analog I(p)<+(V(p)-q)/1000;
endmodule
"#,
    );
    for reverse in [false, true] {
        let mut cards = [
            "Xa data real_source LEVEL=1",
            "Xb data real_source LEVEL=2",
            "Xc data out real_load",
        ];
        if reverse {
            cards.reverse();
        }
        let deck = format!(
            "* shared real-valued mixed ports\n{}\nRload out 0 1k\n.va \"{}\" real_source module=real_source\n.va \"{}\" real_load module=real_load\n.end\n",
            cards.join("\n"),
            model.deck_path(),
            model.deck_path()
        );
        let result = run(&deck, 2e-9, 0.1e-9);
        let trace = result
            .real_trace_named("data")
            .expect("shared real net is recorded");
        assert_eq!(trace.first().unwrap().value, 3.0);
        assert_eq!(trace.last().unwrap().value, 6.0);
        assert!((trace.last().unwrap().time - 1e-9).abs() < 1e-15);
        assert!(result.digital_trace_named("data").is_none());
        assert_eq!(
            result.event_only_node_kind("data"),
            Some(rspice_core::analysis::transient::EventOnlyNetKind::Real)
        );
        for (&time, value) in result.time.iter().zip(waveform(&result, "out")) {
            if (time - 1e-9).abs() < 1e-15 {
                continue;
            }
            let expected = if time < 1e-9 { 1.5 } else { 3.0 };
            assert!(
                (value - expected).abs() < 1e-8,
                "reverse={reverse}, t={time}: {value} != {expected}"
            );
        }
    }
    // Two instances driving one deck net through plain `wreal` ports, of one
    // module and of two: the LRM permits one driver of a real-valued net, and
    // the refusal names the net and both instances and ports, not the linked
    // design's "inconsistent target, index, process, or resolution".
    let single = ModelFile::new(
        "single_real_ports",
        "module real_source(q); output q; wreal q; assign q=1.0; endmodule",
    );
    let other = ModelFile::new(
        "other_real_ports",
        "module other_source(r); output r; wreal r; assign r=2.0; endmodule",
    );
    for (second, port) in [("real_source", "q"), ("other_source", "r")] {
        let deck = format!(
            "* conflicting single-driver real nets\nXa data real_source\nXb data {second}\n\
             R1 out 0 1k\n.va \"{}\" real_source\n.va \"{}\" other_source\n.end\n",
            single.deck_path(),
            other.deck_path()
        );
        let error = error_for(&deck, 1e-9, 0.1e-9);
        for expected in [
            "instance 'xb'".to_owned(),
            format!("port '{port}' drives the wreal net 'data'"),
            "port 'q' of instance 'xa'".to_owned(),
            "one driver of a real-valued net".to_owned(),
        ] {
            assert!(
                error.to_ascii_lowercase().contains(&expected),
                "{expected}: {error}"
            );
        }
        assert!(!error.contains("inconsistent target"), "{error}");
    }
}

const REAL_DRIVERS: &str = "\
`timescale 1ns/1ps
module rs(y);
  output y;
  wrealsum y;
  parameter real val = 1.0;
  assign y = val;
endmodule
module ro(y);
  output y;
  wreal y;
  parameter real val = 1.0;
  assign y = val;
endmodule
module rm(y);
  output y;
  wrealmin y;
  parameter real val = 1.0;
  assign y = val;
endmodule
";

/// Two real drivers on one loaded electrical node, `first` and `second`
/// naming their modules.
fn real_drivers_deck(model: &ModelFile, first: &str, second: &str, options: &str) -> String {
    let path = model.deck_path();
    format!(
        "* two real drivers on one electrical node\n\
         xa out {first} val=1.0\n\
         xb out {second} val=2.0\n\
         rload out 0 1k\n\
         {options}\
         .va \"{path}\" rs module=rs\n\
         .va \"{path}\" ro module=ro\n\
         .va \"{path}\" rm module=rm\n\
         .end\n"
    )
}

fn operating_point_at(deck: &str, node: &str) -> Result<f64, String> {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .map_err(|error| error.to_string())?;
    let index = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} is absent from {:?}", result.node_names));
    Ok(result.node_voltages[index])
}

/// Real ports driving one electrical node join one real net, which their
/// declared resolution combines, and one converter carries the resolved value
/// onto the node: two `wrealsum` drivers of 1.0 and 2.0 put 3.0 V on it. A
/// converter per port would put two ideal sources of 1 V and 2 V in parallel.
#[test]
fn real_drivers_on_one_electrical_node_resolve_before_one_converter() {
    let model = ModelFile::new("real_drivers_sum", REAL_DRIVERS);
    let deck = real_drivers_deck(&model, "rs", "rs", "");
    let voltage = operating_point_at(&deck, "out").expect("the merged net has an operating point");
    assert!(
        (voltage - 3.0).abs() < 1e-9,
        "V(out) = {voltage}, expected 3.0"
    );
    let result = run(&deck, 2e-9, 0.1e-9);
    for value in waveform(&result, "out") {
        assert!((value - 3.0).abs() < 1e-9, "V(out) = {value}, expected 3.0");
    }
}

#[test]
fn real_extrema_do_not_hide_an_arithmetic_nan_from_the_converter() {
    for kind in ["wrealmin", "wrealmax"] {
        let text = REAL_DRIVERS.replace("wrealmin", kind).replace(
            "assign y = val;",
            "assign y = val == 1.0 ? 0.0 / 0.0 : val;",
        );
        let model = ModelFile::new("real_extrema", &text);
        let deck = real_drivers_deck(&model, "rm", "rm", "");
        let error = operating_point_at(&deck, "out").unwrap_err();
        assert!(error.contains("non-finite"), "{kind}: {error}");
    }
}

/// The merged net keeps the LRM's rules for a net: two plain `wreal` drivers
/// are refused on an electrical node as on an event net, and so are two
/// drivers whose net types combine differently. Each refusal names both
/// instances, both ports and the node.
#[test]
fn real_drivers_on_one_electrical_node_are_refused_when_the_net_cannot_resolve_them() {
    let model = ModelFile::new("real_drivers_refused", REAL_DRIVERS);
    let error = operating_point_at(&real_drivers_deck(&model, "ro", "ro", ""), "out")
        .expect_err("two plain wreal drivers are refused");
    for expected in [
        "instance 'xb'",
        "port 'y' drives the wreal net 'out'",
        "port 'y' of instance 'xa'",
        "one driver of a real-valued net",
        ".options wreal_resolution=",
    ] {
        assert!(
            error.to_ascii_lowercase().contains(expected),
            "{expected}: {error}"
        );
    }
    let error = operating_point_at(&real_drivers_deck(&model, "rs", "rm", ""), "out")
        .expect_err("unlike resolutions are refused");
    for expected in [
        "instance 'xb'",
        "`wrealmin` port 'y' joins the real-valued net 'out'",
        "`wrealsum` port 'y' of instance 'xa'",
    ] {
        assert!(
            error.to_ascii_lowercase().contains(expected),
            "{expected}: {error}"
        );
    }
}

/// `.options wreal_resolution` reads every plain `wreal` as the resolution it
/// names: the two plain drivers refused above average to 1.5 V. The same
/// source compiled without the option is cached beside it, so the order of
/// the two runs cannot hand one the other's compilation. A net that names its
/// own resolution keeps it, and `4state` is refused by name.
#[test]
fn wreal_resolution_option_resolves_plain_wreal_drivers() {
    let model = ModelFile::new("real_drivers_option", REAL_DRIVERS);
    let plain = real_drivers_deck(&model, "ro", "ro", "");
    operating_point_at(&plain, "out").expect_err("without the option, two drivers are refused");
    for (option, expected) in [("avg", 1.5), ("sum", 3.0), ("min", 1.0), ("max", 2.0)] {
        let deck = real_drivers_deck(
            &model,
            "ro",
            "ro",
            &format!(".options wreal_resolution={option}\n"),
        );
        let voltage = operating_point_at(&deck, "out")
            .unwrap_or_else(|error| panic!("wreal_resolution={option}: {error}"));
        assert!(
            (voltage - expected).abs() < 1e-9,
            "wreal_resolution={option}: V(out) = {voltage}, expected {expected}"
        );
    }
    operating_point_at(&plain, "out").expect_err("the option's compilation is not reused");
    let declared = real_drivers_deck(&model, "rs", "rs", ".options wreal_resolution=avg\n");
    let voltage = operating_point_at(&declared, "out").expect("a declared resolution runs");
    assert!(
        (voltage - 3.0).abs() < 1e-9,
        "V(out) = {voltage}, expected 3.0"
    );
    for value in ["4state", "4STATE"] {
        let error = Netlist::parse(&real_drivers_deck(
            &model,
            "ro",
            "ro",
            &format!(".options wreal_resolution={value}\n"),
        ))
        .err()
        .map(|error| error.to_string())
        .unwrap_or_else(|| panic!("wreal_resolution={value} parses"));
        assert!(
            error.contains("WREAL_RESOLUTION=4state")
                && error.contains("X and Z")
                && error.contains("wreal4state"),
            "{error}"
        );
    }
}

/// A sealed runtime is installed once, under its key alone, for every deck
/// that later runs it. A deck's `.options wreal_resolution` runs one whose
/// nets the option leaves alone, and refuses one with a plain `wreal` net by
/// naming the net and both resolutions, not by calling it not installed.
#[test]
fn sealed_runtimes_serve_a_wreal_resolution_that_changes_none_of_their_nets() {
    use rspice_core::{
        ProjectVerilogARuntimeRegistration, ProjectVerilogASourceRegistration, ResourceLimits,
        hold_project_veriloga_sources_for_session,
    };
    let compiler = rspice_veriloga::VerilogACompiler::new(rspice_veriloga::CompilerOptions {
        enable_ams: true,
        ..Default::default()
    });
    let prefix = format!("__rspice_project__/sealed-wreal-{}", std::process::id());
    let sealed = |name: &str, net: &str| {
        let runtime = compiler
            .compile_runtime(
                &format!("module {name}(y); output y; {net} y; assign y = 1.0; endmodule"),
                None,
            )
            .unwrap();
        ProjectVerilogASourceRegistration::Runtime(ProjectVerilogARuntimeRegistration {
            source_key: PathBuf::from(format!("{prefix}/{name}.vams")),
            aliases: vec![name.to_ascii_uppercase()],
            model: runtime.model,
            canonical_ir: runtime.canonical_ir,
            external_cells: None,
            delay_select: Default::default(),
        })
    };
    let _installed = hold_project_veriloga_sources_for_session(
        vec![sealed("plain", "wreal"), sealed("summed", "wrealsum")],
        ResourceLimits::default(),
    )
    .unwrap();
    let deck = |name: &str, options: &str| {
        format!(
            "* sealed real driver\nxa out {name}\nrload out 0 1k\n{options}.va \"{prefix}/{}.vams\" {name}\n.end\n",
            name.to_ascii_lowercase()
        )
    };
    let avg = ".options wreal_resolution=avg\n";
    for (name, options) in [("PLAIN", ""), ("SUMMED", ""), ("SUMMED", avg)] {
        let voltage = operating_point_at(&deck(name, options), "out")
            .unwrap_or_else(|error| panic!("{name} {options}: {error}"));
        assert!(
            (voltage - 1.0).abs() < 1e-9,
            "{name} {options}: V(out) = {voltage}"
        );
    }
    let error = operating_point_at(&deck("PLAIN", avg), "out")
        .expect_err("the option would change the sealed plain wreal");
    for expected in [
        "sealed",
        "`wreal_resolution=single`",
        "`.options wreal_resolution=avg`",
        "plain `wreal` net 'y'",
        "`wrealavg`",
    ] {
        assert!(error.contains(expected), "{expected}: {error}");
    }
    assert!(!error.contains("not installed"), "{error}");
}

/// A sealed runtime names the min:typ:max selection it was compiled under
/// (IEEE 1364-2005 section 5.3), which keys it beside its source: a deck
/// keeping the same values runs it, and one keeping others refuses it by
/// naming both selections, since which expressions the parser chose between
/// is not recorded. The same source compiled under another selection is
/// another key, and both may be installed at once.
#[test]
fn sealed_runtimes_run_only_under_the_min_typ_max_selection_they_were_compiled_under() {
    use rspice_core::{
        ProjectVerilogARuntimeRegistration, ProjectVerilogASourceRegistration, ResourceLimits,
        hold_project_veriloga_sources_for_session,
    };
    use rspice_veriloga::canonical_ir::digital::DigitalDelaySelect;
    let key = format!(
        "__rspice_project__/sealed-delay-select-{}/held.vams",
        std::process::id()
    );
    let install = |delay_select| {
        let runtime = rspice_veriloga::VerilogACompiler::new(rspice_veriloga::CompilerOptions {
            enable_ams: true,
            delay_select,
            ..Default::default()
        })
        .compile_runtime(
            "module held(y); output y; wreal y; parameter real v = 1.0:2.0:3.0;\n\
             assign y = v; endmodule",
            None,
        )
        .unwrap();
        hold_project_veriloga_sources_for_session(
            vec![ProjectVerilogASourceRegistration::Runtime(
                ProjectVerilogARuntimeRegistration {
                    source_key: PathBuf::from(&key),
                    aliases: vec!["HELD".into()],
                    model: runtime.model,
                    canonical_ir: runtime.canonical_ir,
                    external_cells: None,
                    delay_select,
                },
            )],
            ResourceLimits::default(),
        )
        .unwrap()
    };
    let deck = |options: &str| {
        format!("* sealed delay\nxa out HELD\nrload out 0 1k\n{options}.va \"{key}\" HELD\n.end\n")
    };
    let held = |deck: &str, expected: f64| {
        let volts = operating_point_at(deck, "out")
            .unwrap_or_else(|error| panic!("{expected} V runs: {error}"));
        assert!(
            (volts - expected).abs() < 1e-9,
            "V(out) = {volts}, expected {expected}"
        );
    };
    let min_deck = deck(".options hdl_delay_select=min\n");
    let _min = install(DigitalDelaySelect::Min);
    held(&min_deck, 1.0);
    for (options, selection) in [("", "typ"), (".options hdl_delay_select=max\n", "max")] {
        let error = operating_point_at(&deck(options), "out")
            .expect_err("a sealed runtime is never run under another selection");
        for expected in [
            "sealed".to_owned(),
            "`hdl_delay_select=min`".to_owned(),
            format!("`hdl_delay_select={selection}`"),
        ] {
            assert!(error.contains(&expected), "{expected}: {error}");
        }
        assert!(!error.contains("not installed"), "{error}");
    }

    // The typical artifact joins the minimum one under the same source.
    let _typ = install(DigitalDelaySelect::Typ);
    held(&deck(""), 2.0);
    held(&min_deck, 1.0);
}

#[test]
fn typed_event_boundaries_resolve_bidirectional_contention_and_release() {
    let model = ModelFile::new(
        "linked_inout_ports",
        r#"
`timescale 1ns/1ps
module shared_io(io,p);
 inout [1:0] io; wire [1:0] io;
 inout p; electrical p;
 parameter integer DRIVE=0;
 reg [1:0] value=2'bzz;
 integer seen=0;
 initial begin value=DRIVE; #1 value=2'bzz; end
 assign io=value;
 always @(io) begin
  if(io===2'bxx) seen=4;
  else if(io===2'bzz) seen=2;
  else seen=0;
 end
 analog I(p)<+(V(p)-seen)/1000;
endmodule
"#,
    );
    for reverse in [false, true] {
        let cards = if reverse {
            "Xb hi lo pb shared_io DRIVE=3\nXa hi lo pa shared_io DRIVE=0"
        } else {
            "Xa hi lo pa shared_io DRIVE=0\nXb hi lo pb shared_io DRIVE=3"
        };
        let deck = format!(
            "* shared bidirectional ports\n{cards}\nRa pa 0 1k\nRb pb 0 1k\n.va \"{}\" shared_io\n.end\n",
            model.deck_path()
        );
        let result = run(&deck, 2e-9, 0.1e-9);
        for net in ["hi", "lo"] {
            let trace = result.digital_trace_named(net).expect("resolved bit trace");
            assert_eq!(
                trace.first().unwrap().value.state,
                rspice_core::xspice::DigitalState::Unknown
            );
            assert_eq!(
                trace.last().unwrap().value.state,
                rspice_core::xspice::DigitalState::HighZ
            );
        }
        for node in ["pa", "pb"] {
            let values = waveform(&result, node);
            assert!((values[0] - 2.0).abs() < 1e-8, "{node}: {values:?}");
            assert!((values.last().unwrap() - 1.0).abs() < 1e-8);
        }
    }
}

#[test]
fn typed_event_boundaries_sample_grounded_and_tied_logic_inputs() {
    let model = ModelFile::new(
        "tied_logic_ports",
        r#"
`timescale 1ns/1ps
module tied(a,b,p);
 input a,b; wire a,b;
 inout p; electrical p;
 integer sample=9;
 initial begin #1 sample=a+b; end
 analog I(p)<+(V(p)-sample)/1000;
endmodule
"#,
    );
    let deck = format!(
        "* grounded and tied mixed inputs\nV1 high 0 3.3\nXa 0 0 low tied\nXb high high both tied\nRa low 0 1k\nRb both 0 1k\n.va \"{}\" tied\n.end\n",
        model.deck_path()
    );
    let result = run(&deck, 2e-9, 0.1e-9);
    assert!(waveform(&result, "low").last().unwrap().abs() < 1e-8);
    assert!((waveform(&result, "both").last().unwrap() - 1.0).abs() < 1e-8);
}

#[test]
fn typed_event_boundaries_share_xspice_real_drivers_delays_and_voltage_conversion() {
    let model = ModelFile::new(
        "xspice_real_ports",
        r#"
`timescale 1ns/1ps
module real_source(q);
 output q; wrealsum q;
 real value=1;
 initial begin #1 value=3; end
 assign q=value;
endmodule
module real_sink(r,p);
 input r; wreal r;
 inout p; electrical p;
 analog I(p)<+(V(p)-r)/1000;
endmodule
"#,
    );
    for reverse in [false, true] {
        let mut cards = [
            "Xs q real_source",
            "Xr delayed out real_sink",
            "Aobs input q obs",
            "Again q delayed rg",
            "Adrv q converted drv",
        ];
        if reverse {
            cards.reverse();
        }
        let deck = format!(
            "* coupled real drivers and conversions\n{}\nV1 input 0 2\nRout out 0 1k\nRc converted 0 1k\n.model obs v_to_real\n.model rg real_gain (gain=2 out_offset=1 delay=250p)\n.model drv real_to_v (transition_time=1p)\n.va \"{}\" real_source module=real_source\n.va \"{}\" real_sink module=real_sink\n.end\n",
            cards.join("\n"),
            model.deck_path(),
            model.deck_path()
        );
        let result = run(&deck, 2e-9, 0.05e-9);
        let q = result.real_trace_named("q").expect("shared real trace");
        assert_eq!(q.first().unwrap().value, 3.0);
        assert_eq!(q.last().unwrap().value, 5.0);
        assert!((q.last().unwrap().time - 1e-9).abs() < 1e-15);
        assert!(
            q.windows(2).all(|pair| pair[0].time < pair[1].time),
            "one accepted value per instant: {q:?}"
        );
        // real_gain holds its ic through the operating point and queues its
        // own call one delay later, which posts the gain one delay after
        // itself, as ngspice's does: 7 at 0.5 ns. The input's event at 1 ns
        // posts one delay after itself.
        let delayed = result.real_trace_named("delayed").unwrap();
        for (time, value) in [(0.5e-9, 7.0), (1.25e-9, 11.0)] {
            assert!(
                delayed
                    .iter()
                    .any(|point| (point.time - time).abs() < 1e-15 && point.value == value),
                "{delayed:?}"
            );
        }
        for (&time, value) in result.time.iter().zip(waveform(&result, "out")) {
            let expected = if time < 0.45e-9 {
                0.0
            } else if time > 0.6e-9 && time < 1.2e-9 {
                3.5
            } else if time > 1.35e-9 {
                5.5
            } else {
                continue;
            };
            assert!(
                (value - expected).abs() < 1e-8,
                "reverse={reverse}, t={time}, out={value}, expected={expected}"
            );
        }
        assert!((waveform(&result, "converted").last().unwrap() - 5.0).abs() < 1e-7);
    }
}

/// A real a process copies off a V-to-real sample restarts integration only
/// where the analog equations read it.
///
/// `always @(r) x = r` follows `Aobs`'s sample of `V(input)`, so `x` changes at
/// every accepted point. Where only a task reads `x`, the equations never see
/// it, so the run must be the run of the same deck whose analog block does not
/// read `x` at all: the same accepted grid, the same solution and the same
/// Newton work, bit for bit. Each sample used to restart integration and ask
/// for an edge completion a picosecond after it, and the run crept along at
/// sub-picosecond steps until it stopped at 4.991 ns on the delta-cycle limit.
#[test]
fn a_sampled_real_only_a_task_reads_does_not_restart_integration() {
    let run_with = |analog: &str| {
        let model = ModelFile::new(
            "sampled_real_copy",
            &format!(
                r#"
`timescale 1ns/1ps
`include "disciplines.vams"
module zoh(r, p);
 input r; wreal r;
 inout p; electrical p;
 real x;
 initial x = 0.0;
 always @(r) x = r;
 analog begin
  {analog}
 end
endmodule
"#
            ),
        );
        let deck = format!(
            "* a sampled real a process copies\n\
             Vin input 0 sin(0 1 50meg)\n\
             Aobs input r obs\n\
             R1 input p 1k\n\
             C1 p 0 1p\n\
             X1 r p zoh\n\
             .model obs v_to_real\n\
             .va \"{}\" zoh\n\
             .end\n",
            model.deck_path()
        );
        let netlist = Netlist::parse(&deck).expect("the deck parses");
        let engine = Engine::new(SimulationConfig::default());
        let result = engine
            .run_tran(&netlist, 100.0e-9, 1.0e-9)
            .expect("the deck runs");
        let iterations = engine.convergence_quality().total_iterations;
        (result, iterations)
    };
    let (task, task_iterations) =
        run_with("I(p) <+ V(p) / 1000.0;\n  if (x > 1.0e9) $strobe(\"x=%g\", x);");
    let (unread, unread_iterations) = run_with("I(p) <+ V(p) / 1000.0;");
    println!(
        "read by a task: {} points, {task_iterations} Newton iterations; \
         not read: {} points, {unread_iterations} Newton iterations",
        task.time.len(),
        unread.time.len()
    );
    let bits = |values: &[f64]| {
        values
            .iter()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        bits(&task.time),
        bits(&unread.time),
        "a real only a task reads must not move the accepted grid: {} points against {}",
        task.time.len(),
        unread.time.len()
    );
    assert_eq!(task.node_names, unread.node_names);
    for node in &task.node_names {
        assert_eq!(
            bits(&waveform(&task, node)),
            bits(&waveform(&unread, node)),
            "V({node}) must not depend on a task's read"
        );
    }
    assert_eq!(
        task_iterations, unread_iterations,
        "the Newton work must be the same"
    );
}

/// A real a process copies off a V-to-real sample, read by a contribution, is
/// a zero-order hold of the analog solution, and the run converges on the
/// continuous limit as the step shrinks.
///
/// `x` holds `V(input)` as sampled at each accepted point, and
/// `I(p) <+ (V(p) - x) / 1000.0` ties `p` through 1k to it, beside R1's 1k to
/// `input`. As the step goes to zero `x` follows `V(input)`, so `p` sees 500
/// ohms to a 1 V 50 MHz sine and 1 pF: tau = 0.5 ns, and from rest
/// `p(t) = (sin(wt) - w tau cos(wt) + w tau e^(-t/tau)) / (1 + (w tau)^2)`.
///
/// The hold lags `V(input)` by at most a step `h`, so it is off by at most
/// `w h` (1 V amplitude), and `p`, which follows the mean of the two sources,
/// by at most half that: the error is of the order of the step, and halving
/// the maximum step halves it. Read the native way, the 50 MHz source is
/// resolved every 0.49 ns whatever the maximum step asks, so the pair halved
/// is a quarter and an eighth of a nanosecond, both below that. Each new
/// sample restarts integration from its point, but it is no edge: the step
/// after it is the truncation error's. As an edge, every sample asked for a
/// completion a picosecond later, where the next sample was taken, and the
/// run stopped at 4.991 ns on the delta-cycle limit with the step under a
/// picosecond.
#[test]
fn a_sampled_real_a_contribution_reads_is_held_between_samples() {
    let model = ModelFile::new(
        "sampled_real_contribution",
        r#"
`timescale 1ns/1ps
`include "disciplines.vams"
module zoh(r, p);
 input r; wreal r;
 inout p; electrical p;
 real x;
 initial x = 0.0;
 always @(r) x = r;
 analog begin
  I(p) <+ (V(p) - x) / 1000.0;
 end
endmodule
"#,
    );
    let deck = format!(
        "* a sampled real a contribution reads\n\
         Vin input 0 sin(0 1 50meg)\n\
         Aobs input r obs\n\
         R1 input p 1k\n\
         C1 p 0 1p\n\
         X1 r p zoh\n\
         .model obs v_to_real\n\
         .va \"{}\" zoh\n\
         .end\n",
        model.deck_path()
    );
    let tstop = 100.0e-9;
    let omega = 2.0 * std::f64::consts::PI * 50.0e6;
    let tau = 0.5e-9;
    let closed_form = |t: f64| {
        let wt = omega * tau;
        ((omega * t).sin() - wt * (omega * t).cos() + wt * (-t / tau).exp()) / (1.0 + wt * wt)
    };
    let worst_error = |max_step: f64| {
        let netlist = Netlist::parse(&deck).expect("the deck parses");
        let engine = Engine::new(SimulationConfig::default());
        let result = engine
            .run_tran(&netlist, tstop, max_step)
            .expect("a held sample must not stall the run");
        let iterations = engine.convergence_quality().total_iterations;
        let points = result.time.len();
        assert_eq!(result.time.last().copied(), Some(tstop));
        let steps = result.time.windows(2).map(|pair| pair[1] - pair[0]);
        let shortest = steps.fold(f64::INFINITY, f64::min);
        let p = waveform(&result, "p");
        let worst = result
            .time
            .iter()
            .zip(&p)
            .map(|(time, value)| (value - closed_form(*time)).abs())
            .fold(0.0, f64::max);
        println!(
            "max step {max_step:e}: {points} points, {iterations} Newton iterations, \
             shortest step {shortest:e}, worst error {worst:e}"
        );
        // The step leaving a sample is the controller's, not a cut a tenth of
        // the approach deep: nothing shorter than the run's first step.
        assert!(
            shortest >= max_step / 200.0,
            "the steps collapsed to {shortest:e} s at {max_step:e}"
        );
        let budget = 4.0 * tstop / max_step;
        assert!(
            (points as f64) < budget && (iterations as f64) < 3.0 * budget,
            "{points} points and {iterations} Newton iterations at {max_step:e}"
        );
        assert!(
            worst <= omega * max_step,
            "a hold one step stale is off by at most w*h = {:e}, got {worst:e}",
            omega * max_step
        );
        worst
    };
    let coarse = worst_error(0.25e-9);
    let fine = worst_error(0.125e-9);
    let ratio = coarse / fine;
    assert!(
        (1.6..=2.4).contains(&ratio),
        "halving the maximum step must halve the error: {coarse:e} -> {fine:e} ({ratio})"
    );
}

#[test]
fn typed_event_boundaries_convert_loaded_real_ports_through_physical_voltage() {
    let model = ModelFile::new(
        "automatic_real",
        r#"
`timescale 1ns/1ps
module real_source(q);
 output q; wreal q;
 real value=1;
 initial begin #1 value=3; end
 assign q=value;
endmodule
module real_sink(r,p);
 input r; wreal r;
 inout p; electrical p;
 analog I(p)<+(V(p)-r)/1000;
endmodule
"#,
    );
    for reverse in [false, true] {
        let cards = if reverse {
            "Xr physical observed real_sink\nXs physical real_source"
        } else {
            "Xs physical real_source\nXr physical observed real_sink"
        };
        let deck = format!(
            "* automatic real boundaries\n{cards}\nXg 0 grounded real_sink\nRload physical 0 1k\nRout observed 0 1k\nRg grounded 0 1k\n.va \"{}\" real_source module=real_source\n.va \"{}\" real_sink module=real_sink\n.end\n",
            model.deck_path(),
            model.deck_path()
        );
        let result = run(&deck, 3e-9, 0.1e-9);
        // The inserted real-to-voltage converter's output branch is plumbing
        // the deck never named: it was published by default as
        // `I(__rspice_auto_real_to_v_4#out)` beside the author's own currents.
        let converter_branches: Vec<_> = result
            .branch_names
            .iter()
            .zip(&result.branch_currents)
            .filter(|(name, _)| name.to_ascii_lowercase().starts_with("__rspice_auto_"))
            .collect();
        assert!(!converter_branches.is_empty(), "{:?}", result.branch_names);
        for (name, current) in converter_branches {
            assert!(current.is_empty(), "{name} is published by default");
        }
        let physical = waveform(&result, "physical");
        let observed = waveform(&result, "observed");
        assert_eq!(result.event_only_node_kind("physical"), None);
        assert!((physical[0] - 1.0).abs() < 1e-7);
        assert!((physical.last().unwrap() - 3.0).abs() < 1e-7);
        assert!(
            result
                .time
                .iter()
                .zip(&physical)
                .any(|(&t, &v)| t > 1e-9 && t < 2e-9 && v > 1.1 && v < 2.9),
            "the converter must retain its ramp"
        );
        for ((&time, &voltage), sampled) in result.time.iter().zip(&physical).zip(observed) {
            assert!(
                (sampled - voltage / 2.0).abs() < 1e-6,
                "reverse={reverse}, t={time}, physical={voltage}, observed={sampled}"
            );
        }
        assert!(
            waveform(&result, "grounded")
                .iter()
                .all(|value| value.abs() < 1e-8)
        );
        let disabled = deck.replace(".end", ".options auto_bridge=false\n.end");
        assert!(error_for(&disabled, 3e-9, 0.1e-9).contains("insertion is disabled"));
    }
}

#[test]
fn typed_event_boundaries_convert_real_ports_using_template_endpoints() {
    let model = ModelFile::new(
        "real_template",
        r#"
`timescale 1ns/1ps
module source(q);
 output q; wreal q;
 real value=1;
 initial begin #1 value=2; end
 assign q=value;
endmodule
"#,
    );
    let deck = format!(
        "* real converter template\nXs out source\nR1 out 0 1k\n.va \"{}\" source\n.end\n",
        model.deck_path()
    );
    let mut netlist = Netlist::parse(&deck).unwrap();
    netlist
        .options
        .auto_bridge_templates
        .push(rspice_core::netlist::XspiceAutoBridgeTemplate {
            key: "auto_bridge_real_out".into(),
            setup_card: ".model configured_real real_to_v (gain=2 transition_time=200p)".into(),
            device_card: "Areal%d %s %s configured_real".into(),
            max_nodes: Some(1),
        });
    let result = Engine::default().run_tran(&netlist, 2e-9, 0.05e-9).unwrap();
    let out = waveform(&result, "out");
    // The template's own `real_to_v`, as ngspice-46 runs it: `gain` doubles
    // the input at time zero, and once a step shorter than the 200 ps
    // transition restarts the ramp it scales only each step's change, so the
    // output settles at the input itself. ngspice-46, with the real stepped
    // by `d_to_real` at 1 ns, prints 2 at 0, 1 by 1 ps, 1.503 at 1.05 ns and
    // 1.998 at 2 ns.
    assert!((out[0] - 2.0).abs() < 1e-7);
    let before = result.time.iter().rposition(|&t| t < 1e-9).unwrap();
    assert!((out[before] - 1.0).abs() < 1e-7, "{}", out[before]);
    assert!((out.last().unwrap() - 2.0).abs() < 1e-2);
    assert!(
        result
            .time
            .iter()
            .zip(&out)
            .any(|(&t, &v)| t > 1e-9 && t < 1.2e-9 && v > 1.1 && v < 1.9)
    );
}

#[test]
fn typed_event_boundaries_convert_bidirectional_drive_release_and_sense() {
    let model = ModelFile::new(
        "physical_bidi",
        r#"
`timescale 1ns/1ps
module physical_io(io,p);
 inout io; wire io;
 inout p; electrical p;
 reg drive=1;
 integer seen=0;
 initial begin #3 drive=1'bz; end
 assign io=drive;
 always @(io) begin
  if(io===1'b1) seen=1;
  else if(io===1'b0) seen=0;
  else seen=-1;
 end
 analog I(p)<+(V(p)-seen)/1000;
endmodule
"#,
    );
    let deck = format!(
        "* automatic bidirectional boundary\n.param vcc=3.3\nXio pad seen physical_io\nRload pad 0 1k\nRseen seen 0 1k\n.va \"{}\" physical_io\n.end\n",
        model.deck_path()
    );
    type LastObservation = (usize, f64, Vec<(String, f64)>);
    struct Progress {
        start: std::time::Instant,
        last: Mutex<LastObservation>,
    }
    impl AbortSignal for Progress {
        fn is_aborted(&self) -> bool {
            self.start.elapsed().as_secs() >= 20 || self.last.lock().unwrap().0 > 2000
        }
        fn observe_transient_sample(&self, sample: TransientSample<'_>) {
            *self.last.lock().unwrap() = (
                sample.points,
                sample.time,
                sample
                    .node_names
                    .iter()
                    .enumerate()
                    .map(|(node, name)| {
                        (
                            name.clone(),
                            sample.row.node_voltage(node).unwrap_or_default(),
                        )
                    })
                    .collect(),
            );
        }
    }
    let progress = Progress {
        start: std::time::Instant::now(),
        last: Mutex::new((0, 0.0, vec![])),
    };
    let netlist = Netlist::parse(&deck).unwrap();
    let result = Engine::default()
        .run_tran_with_abort(&netlist, 8e-9, 0.1e-9, &progress)
        .unwrap_or_else(|error| {
            panic!("{error}: last progress {:?}", progress.last.lock().unwrap())
        });
    let pad = waveform(&result, "pad");
    let seen = waveform(&result, "seen");
    let loaded_high = 3.3 * 1000.0 / 1020.0;
    assert!(
        (pad[0] - loaded_high).abs() < 1e-6,
        "the 20 ohm driver and 1 kohm load must satisfy KCL: {pad:?}"
    );
    assert!(
        pad.last().unwrap().abs() < 1e-6,
        "released pad must discharge: {pad:?}"
    );
    assert!((seen[0] - 0.5).abs() < 1e-7, "{seen:?}");
    assert!(
        seen.last().unwrap().abs() < 1e-7,
        "the released port must sense its external pull-down: {seen:?}"
    );
}

/// An HDL `inout` bit on a node an analog pull-up holds at the rail. Released,
/// the HDL reads the node's level from the time-zero solution and the instant
/// it lets go, as an input port does. Driving the level the node already holds
/// leaves the node where it is: the drive starts from the node's level, not
/// from mid-rail. ngspice-46's `bidi_bridge` given the same `Uz` then `1s`
/// sequence holds the node at 3.3 V too.
#[test]
fn an_inout_driving_the_level_its_node_holds_does_not_disturb_it() {
    use rspice_core::config::{HdlOutputCollector, HdlStream};
    let model = ModelFile::new(
        "held_inout",
        "`timescale 1ns/1ps\n\
         module od(io);\n\
         inout io; reg en, d;\n\
         assign io = en ? d : 1'bz;\n\
         initial begin en = 0; d = 1; #1 $display(\"t=1 io=%b\", io);\n\
         #0.5 $display(\"t=1.5 io=%b\", io);\n\
         #8.5 en = 1; #0.5 $display(\"drive1 t=10.5 io=%b\", io);\n\
         #9.5 en = 0; #0.2 $display(\"released t=20.2 io=%b\", io);\n\
         #0.6 $display(\"t=20.8 io=%b\", io); end\n\
         initial begin #0.3 $display(\"t=0.3 io=%b\", io); end\n\
         endmodule\n",
    );
    let netlist = Netlist::parse(&format!(
        "* an inout on a pulled-up node\n.param vcc=3.3\nvdd vdd 0 3.3\nrpu vdd io 1k\n\
         x1 io od\n.hdl \"{}\" module=od\n.end\n",
        model.deck_path()
    ))
    .expect("the deck parses");
    let collector = std::sync::Arc::new(HdlOutputCollector::new());
    let mut config = SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    let result = Engine::new(config)
        .run_tran(&netlist, 30e-9, 0.01e-9)
        .expect("the run completes");
    let io = waveform(&result, "io");
    let lowest = result
        .time
        .iter()
        .zip(&io)
        .filter(|(time, _)| (9e-9..=30e-9).contains(*time))
        .map(|(_, &voltage)| voltage)
        .fold(f64::INFINITY, f64::min);
    assert!(
        (lowest - 3.3).abs() < 1e-6,
        "the enabled drive must not pull the held node away from 3.3 V: min {lowest}"
    );
    let printed: Vec<String> = collector
        .take()
        .into_iter()
        .filter(|record| record.stream == HdlStream::Stdout)
        .map(|record| record.text.trim_end().to_owned())
        .collect();
    assert_eq!(
        printed,
        [
            "t=0.3 io=1",
            "t=1 io=1",
            "t=1.5 io=1",
            "drive1 t=10.5 io=1",
            "released t=20.2 io=1",
            "t=20.8 io=1",
        ]
    );
}

#[test]
fn typed_event_boundaries_bidirectional_vector_takes_over_identical_analog_observations() {
    let model = ModelFile::new(
        "bidi_takeover",
        r#"
`timescale 1ns/1ps
module takeover(io,p);
 inout [4:3] io; wire [4:3] io;
 inout p; electrical p;
 reg [1:0] drive=2'bzz;
 integer seen=0;
 initial begin #3 drive=2'b10; #6 drive=2'bzz; end
 assign io=drive;
 always @(io) begin
  if(io===2'b10) seen=2;
  else if(io===2'b01) seen=1;
  else seen=0;
 end
 analog I(p)<+(V(p)-seen)/1000;
endmodule
"#,
    );
    let deck = format!(
        "* bidirectional same-level takeover\n.param vcc=3.3\nXio hi lo seen takeover\nVhi hi_bias 0 PWL(0 3.3 5n 3.3 5.2n 0)\nVlo lo_bias 0 PWL(0 0 5n 0 5.2n 3.3)\nRhi hi_bias hi 1k\nRlo lo_bias lo 1k\nRseen seen 0 1k\n.va \"{}\" takeover\n.end\n",
        model.deck_path()
    );
    struct Limit {
        start: std::time::Instant,
        last: Mutex<(usize, f64)>,
    }
    impl AbortSignal for Limit {
        fn is_aborted(&self) -> bool {
            self.start.elapsed().as_secs() > 20 || self.last.lock().unwrap().0 > 20000
        }
        fn observe_transient_sample(&self, sample: TransientSample<'_>) {
            *self.last.lock().unwrap() = (sample.points, sample.time);
        }
    }
    let limit = Limit {
        start: std::time::Instant::now(),
        last: Mutex::new((0, 0.0)),
    };
    let netlist = Netlist::parse(&deck).unwrap();
    let result = Engine::default()
        .run_tran_with_abort(&netlist, 14e-9, 0.1e-9, &limit)
        .unwrap_or_else(|error| panic!("{error}, last progress {:?}", limit.last.lock().unwrap()));
    let hi = waveform(&result, "hi");
    let lo = waveform(&result, "lo");
    let mut held = 0;
    for ((&time, &high), &low) in result.time.iter().zip(&hi).zip(&lo) {
        if time > 6.5e-9 && time < 8.9e-9 {
            assert!(
                (high - 3.3 * 1000.0 / 1020.0).abs() < 1e-6,
                "t={time}, high={high}"
            );
            assert!(
                (low - 3.3 * 20.0 / 1020.0).abs() < 1e-6,
                "t={time}, low={low}"
            );
            held += 1;
        }
    }
    assert!(held > 0);
    assert!(hi.last().unwrap().abs() < 1e-6);
    assert!((lo.last().unwrap() - 3.3).abs() < 1e-6);
    assert!((waveform(&result, "seen").last().unwrap() - 0.5).abs() < 1e-7);
    let bus = result
        .digital_buses
        .iter()
        .find(|bus| bus.name.eq_ignore_ascii_case("xio.io"))
        .unwrap();
    assert_eq!((bus.msb, bus.lsb), (4, 3));
    assert_eq!(bus.members, ["XIO.IO__EVENT_1", "XIO.IO__EVENT_0"]);
    assert_eq!(
        result
            .digital_trace_named(&bus.members[0])
            .unwrap()
            .last()
            .unwrap()
            .value
            .state,
        rspice_core::xspice::DigitalState::Zero
    );
    assert_eq!(
        result
            .digital_trace_named(&bus.members[1])
            .unwrap()
            .last()
            .unwrap()
            .value
            .state,
        rspice_core::xspice::DigitalState::One
    );
}

#[test]
fn typed_event_boundaries_bidirectional_physical_contention_obeys_loaded_kcl() {
    let model = ModelFile::new(
        "physical_contention",
        r#"
module output_driver(io);
 inout io; wire io;
 parameter integer LEVEL=0;
 assign io=(LEVEL!=0);
endmodule
"#,
    );
    for reverse in [false, true] {
        let cards = if reverse {
            "Xlow pad output_driver LEVEL=0\nXhigh pad output_driver LEVEL=1"
        } else {
            "Xhigh pad output_driver LEVEL=1\nXlow pad output_driver LEVEL=0"
        };
        let deck = format!(
            "* physical contention\n.param vcc=3.3\n{cards}\nRload pad 0 1k\n.va \"{}\" output_driver\n.end\n",
            model.deck_path()
        );
        let mut netlist = Netlist::parse(&deck).unwrap();
        netlist.options.auto_bridge_templates.push(rspice_core::netlist::XspiceAutoBridgeTemplate {
            key: "auto_bridge_d_inout".into(),
            setup_card: ".model pad_driver bidi_bridge (out_high=3.3 in_low=1.65 in_high=1.65 r_stl=20 r_sth=20 drive_low=1 drive_high=1)".into(),
            device_card: "Abidi%d [ %s ] [ %s ] null pad_driver".into(),
            max_nodes: Some(1),
        });
        let result = Engine::default().run_tran(&netlist, 1e-9, 0.1e-9).unwrap();
        let expected = 3.3 * 1000.0 / 2020.0;
        for value in waveform(&result, "pad") {
            assert!(
                (value - expected).abs() < 1e-6,
                "reverse={reverse}, pad={value}, expected={expected}"
            );
        }
    }
}

#[test]
fn timed_logic_outputs_preserve_loading_release_and_vector_observations() {
    let mut source = String::from(
        r#"
`timescale 1ns/1ps
module timed_output(q);
 output [5:4] q; reg [5:4] q;
 initial begin q=2'b00; #2 q=2'b10; #4 q=2'b01; #4 q=2'bzz; end
endmodule
"#,
    );
    for (_, module) in rspice_veriloga::connect::library::BUILTIN_CONNECT_MODULES {
        source.push_str(module);
    }
    source.push_str("\nconnectrules timed_rules;\nconnect d2a #(.vsup(2.0), .trise(1e-9), .tfall(2e-9));\nendconnectrules\n");
    let model = ModelFile::new("timed_output", &source);
    let result = run(
        &format!(
            "* loaded timed logic converters\n.param vcc=3.3\nVbias bias 0 1\nR5 bias q5 20\nR4 bias q4 20\nX1 q5 q4 timed_output\n.va \"{}\" timed_output\n.end\n",
            model.deck_path()
        ),
        12e-9,
        0.1e-9,
    );
    for (node, bit) in [("q5", 5), ("q4", 4)] {
        let voltage = waveform(&result, node);
        let mut ramp_samples = 0;
        for (&time, &actual) in result.time.iter().zip(&voltage) {
            let ns = time * 1e9;
            let target = if bit == 5 {
                if ns < 2.0 {
                    0.0
                } else if ns < 3.0 {
                    2.0 * (ns - 2.0)
                } else if ns < 6.0 {
                    2.0
                } else if ns < 8.0 {
                    8.0 - ns
                } else {
                    0.0
                }
            } else {
                (2.0 * (ns - 6.0)).clamp(0.0, 2.0)
            };
            // Equal 20-ohm source and load: V(q)=(1 V + V(driver))/2.
            // Z releases the source entirely and leaves the 1 V bias — from
            // the first instant after 10 ns, as a ramp starts from the first
            // instant after its edge: the point on the edge holds the drive
            // before it.
            let expected = if time > 10e-9 + 1e-18 {
                1.0
            } else {
                (1.0 + target) / 2.0
            };
            assert!(
                (actual - expected).abs() < 1e-7,
                "{node} t={time}: {actual}, expected {expected}"
            );
            if target > 0.1 && target < 1.9 && ns < 10.0 {
                ramp_samples += 1;
            }
        }
        assert!(ramp_samples >= 5, "{node}: must observe the requested ramp");
        let trace = result.digital_trace_named(node).unwrap();
        let times: &[f64] = if bit == 5 {
            &[0.0, 2e-9, 6e-9, 10e-9]
        } else {
            &[0.0, 6e-9, 10e-9]
        };
        assert_eq!(trace.len(), times.len());
        for (point, expected) in trace.iter().zip(times) {
            assert!((point.time - expected).abs() < 1e-22);
        }
        assert_eq!(
            trace.last().unwrap().value.state,
            rspice_core::xspice::DigitalState::HighZ
        );
    }
    let bus = result
        .digital_buses
        .iter()
        .find(|bus| bus.name.eq_ignore_ascii_case("X1.q"))
        .unwrap();
    assert_eq!(bus.members.len(), 2);
    assert!(bus.members[0].eq_ignore_ascii_case("q5"));
    assert!(bus.members[1].eq_ignore_ascii_case("q4"));
}

#[test]
fn timed_logic_inputs_deliver_localized_roots_and_replay_loaded_feedback() {
    for (rise, fall) in [(0.0, 0.0), (37e-12, 61e-12)] {
        let mut source = String::from(
            r#"
`timescale 1ps/1ps
module timed_input(clk,q,future);
 input clk; wire clk;
 output q,future; reg q,future;
 initial begin q=0; future=0; #500 future=1; end
 always @(clk) q=clk;
endmodule
"#,
        );
        for (_, module) in rspice_veriloga::connect::library::BUILTIN_CONNECT_MODULES {
            source.push_str(module);
        }
        source.push_str(&format!("\nconnectrules timed_rules;\nconnect a2d #(.vsup(1.0), .tdrise({rise:e}), .tdfall({fall:e}));\nconnect d2a #(.vsup(1.0));\nendconnectrules\n"));
        let model = ModelFile::new("timed_input", &source);
        let deck = Netlist::parse(&format!(
            "* root-localized delayed ADC with loaded immediate HDL response\n.param vcc=1\nVclk clk 0 sin(0 1 1g 0 0 -90)\nX1 clk q future timed_input\nRload q load 100\nCload load 0 0.5p\n.va \"{}\" timed_input\n.end\n", model.deck_path()
        )).unwrap();
        let mut results = Vec::new();
        for max_step in [75e-12, 5e-12] {
            let engine = Engine::default();
            let result = engine.run_tran(&deck, 1e-9, max_step).unwrap();
            if max_step == 75e-12 {
                assert!(
                    engine.convergence_quality().timestep_reductions > 0,
                    "exercise actual rejected analog trials"
                );
            }
            for net in ["clk", "q"] {
                let trace = result.digital_trace_named(net).unwrap();
                assert_eq!(trace.len(), 3, "{net}: rise={rise}, {trace:?}");
                for (point, expected) in trace
                    .iter()
                    .skip(1)
                    .zip([1e-9 / 3.0 + rise, 2e-9 / 3.0 + fall])
                {
                    assert!(
                        (point.time - expected).abs() < 2e-20,
                        "{net}: expected {expected:e}, got {:e}, rise={rise:e}, max_step={max_step:e}",
                        point.time
                    );
                }
            }
            let future = result.digital_trace_named("future").unwrap();
            assert_eq!(future.len(), 2);
            assert!((future[1].time - 500e-12).abs() < 1e-22);
            let loaded = waveform(&result, "load");
            assert!(loaded.iter().any(|value| *value > 0.8));
            results.push(result);
        }
        for net in ["clk", "q", "future"] {
            let coarse = results[0].digital_trace_named(net).unwrap();
            let fine = results[1].digital_trace_named(net).unwrap();
            for (a, b) in coarse.iter().zip(fine) {
                assert_eq!(a.value, b.value);
                assert!((a.time - b.time).abs() < 2e-20);
            }
        }
    }
}

#[test]
fn simultaneous_logic_inputs_publish_one_vector_decision() {
    let model = ModelFile::new(
        "atomic_adc",
        r#"
`timescale 1ps/1ps
module atomic_adc(d,bad);
 input [1:0] d; wire [1:0] d;
 output bad; reg bad;
 initial bad=0;
 always @(posedge (d==2'b01)) bad=1;
endmodule
"#,
    );
    let result = run(
        &format!(
            "* simultaneous analog inputs\n.param vcc=1\nV1 vin 0 pwl(0 0 1n 1)\nX1 vin vin bad atomic_adc\nRbad bad 0 1k\n.va \"{}\" atomic_adc\n.end\n",
            model.deck_path()
        ),
        1e-9,
        75e-12,
    );
    let bad = result.digital_trace_named("bad").unwrap();
    assert_eq!(
        bad.len(),
        1,
        "a simultaneous 00 -> 11 must not trigger 01: {bad:?}"
    );
    assert_eq!(bad[0].value.state, rspice_core::xspice::DigitalState::Zero);

    // The independently interpolated crossings at 10 ns can differ by
    // a time ulp. The slowest ramp can also still read exactly 1 V a
    // few ulps past the crossing. A real 125 fs skew, even inside one
    // HDL tick, must still expose 01.
    for (ramp, skew) in [
        ("0 0.5 20n 1.5", false),
        ("0 0.984375 20n 1.015625", false),
        ("0 0.984375 20.00025n 1.015625", true),
    ] {
        for (ports, converters) in [
            ("slow fast", ""),
            (
                "msb lsb",
                "A1 [slow fast] [msb lsb] adc\n\
                 .model adc adc_bridge(in_low=1 in_high=1 rise_delay=37p fall_delay=61p)",
            ),
        ] {
            let deck = format!(
                "* independent ramps\n.param vcc=2\nV1 fast 0 pwl(0 0 20n 2)\n\
                 V2 slow 0 pwl({ramp})\n{converters}\n\
                 X1 {ports} bad atomic_adc\nRbad bad 0 1k\n.va \"{}\" atomic_adc\n.end\n",
                model.deck_path()
            );
            let result = run(&deck, 30e-9, 5e-9);
            let bad = result.digital_trace_named("bad").unwrap();
            use rspice_core::xspice::DigitalState::{One, Zero};
            assert_eq!(
                bad.last().unwrap().value.state,
                if skew { One } else { Zero },
                "{deck}{bad:?}"
            );
        }
    }

    // The second crossing trails by 125 ps, but its propagation delay
    // is 125 ps shorter. Both decisions reach the off-grid bus at
    // 10.162375 ns. Delaying the second by another 125 fs exposes 01.
    let adc = "AF [fast] [lsb] adcf\n.model adcf adc_bridge(in_low=1 in_high=1 rise_delay=162p)";
    // A smaller offset puts both delayed crossings exactly halfway
    // between ticks 10037 and 10038, where rounding the samples twice
    // can assign the bits to different ticks.
    let half =
        "AF [fast] [lsb] adcf\n.model adcf adc_bridge(in_low=1 in_high=1 rise_delay=37.125p)";
    // A buffer output queued a few ulps earlier is an independent edge.
    let gate = "AF [fast] [src] adcs\nAB src lsb buf\n\
                .model buf d_buffer(rise_delay=124.999999999995p fall_delay=125p)";
    for (ramp, fast, skew) in [
        ("0.875 20.25075n 1.125", adc, false),
        ("0.984375 20.25075n 1.015625", adc, false),
        ("0.875 20.251n 1.125", adc, true),
        ("0.875 20.001n 1.125", half, false),
        ("0.875 20.00125n 1.125", half, true),
        ("0 20.25075n 2", gate, true),
    ] {
        let deck = format!(
            "* matching converter arrivals\n.param vcc=2\nV1 fast 0 pwl(0 0 20.00075n 2)\n\
             V2 slow 0 pwl(0 {ramp})\nAS [slow] [msb] adcs\n{fast}\n\
             .model adcs adc_bridge(in_low=1 in_high=1 rise_delay=37p)\n\
             X1 msb lsb bad atomic_adc\nRbad bad 0 1k\n.va \"{}\" atomic_adc\n.end\n",
            model.deck_path()
        );
        let result = run(&deck, 30e-9, 5e-9);
        let bad = result.digital_trace_named("bad").unwrap();
        let edge = |net| {
            result
                .digital_trace_named(net)
                .unwrap()
                .last()
                .unwrap()
                .time
        };
        assert_eq!(edge("lsb") == edge("msb"), !skew, "{deck}");
        assert_eq!(bad.len(), 1 + usize::from(skew), "{deck}{bad:?}");
    }

    // Equal arrival times halfway between ticks must stay equal on
    // subsequent repetitions of a shallow PWL ramp. Keep a real 125 fs skew.
    for (peak, skew) in [("20.25n", false), ("20.25025n", true)] {
        let deck = format!(
            "* repeated ramps\n.param vcc=2\nV1 fast 0 pwl(0 0 20n 2 40n 0) r=0\n\
             V2 slow 0 pwl(0 0.984375 {peak} 1.015625 40n 0.984375) r=0\n\
             AF [fast] [lsb] adcf\nAS [slow] [msb] adcs\n\
             .model adcf adc_bridge(in_low=1 in_high=1 rise_delay=162.5p fall_delay=162.5p)\n\
             .model adcs adc_bridge(in_low=1 in_high=1 rise_delay=37.5p fall_delay=37.5p)\n\
             X1 msb lsb bad atomic_adc\nRbad bad 0 1k\n.va \"{}\" atomic_adc\n.end\n",
            model.deck_path()
        );
        let result = run(&deck, 80e-9, 5e-9);
        let bad = result.digital_trace_named("bad").unwrap();
        assert_eq!(bad.len(), 1 + usize::from(skew), "{deck}{bad:?}");
    }

    // The common TD puts the falling arrivals at 30.1625 ns. Splitting
    // the delays by two femtoseconds really does straddle that half tick.
    for (fast, slow, skew) in [("125f", "125f", false), ("124f", "126f", true)] {
        let deck = format!(
            "* delayed ramps\n.param vcc=2\nV1 0 fast pwl(0 0 20.00075n -2 40n 0) r=0 td={fast}\n\
             V2 slow 0 pwl(0 0.984375 20.25075n 1.015625 40n 0.984375) r=0 td={slow}\n\
             AF [fast] [lsb] adcf\nAS [slow] [msb] adcs\n\
             .model adcf adc_bridge(in_low=1 in_high=1 rise_delay=162p fall_delay=162p)\n\
             .model adcs adc_bridge(in_low=1 in_high=1 rise_delay=37p fall_delay=37p)\n\
             X1 msb lsb bad atomic_adc\nRbad bad 0 1k\n.va \"{}\" atomic_adc\n.end\n",
            model.deck_path()
        );
        let result = run(&deck, 120e-9, 5e-9);
        let fast = result.digital_trace_named("lsb").unwrap();
        let slow = result.digital_trace_named("msb").unwrap();
        assert_eq!(fast.len(), 7);
        assert_eq!(slow.len(), fast.len());
        for (left, right) in fast.iter().zip(slow).skip(1) {
            assert_eq!(left.time == right.time, !skew, "{deck}");
        }
    }
}

#[test]
fn template_adc_thresholds_preserve_unknown_bands_and_atomic_vectors() {
    use rspice_core::xspice::DigitalState::{One, Unknown, Zero};
    let model = ModelFile::new(
        "template_thresholds",
        r#"
`timescale 1ps/1ps
module sample_template(d,q,bad);
 input [1:0] d; wire [1:0] d;
 output q; wire q;
 output bad; reg bad;
 initial bad=0;
 always @(d) if (d === 2'b01) bad=1;
 assign q=d[0];
endmodule
"#,
    );
    let mut deck = Netlist::parse(&format!(
        "* custom ADC thresholds and simultaneous inputs\n.param vcc=1\nV1 vin 0 pwl(0 0 1n 1 2n 0)\nX1 vin vin q bad sample_template\nRload q 0 1k\nRbad bad 0 1k\n.va \"{}\" sample_template\n.end\n", model.deck_path()
    )).unwrap();
    deck.options
        .auto_bridge_templates
        .push(rspice_core::netlist::XspiceAutoBridgeTemplate {
            key: "auto_bridge_d_in".into(),
            setup_card:
                ".model custom_adc adc_bridge(in_low=0.2 in_high=0.8 rise_delay=37p fall_delay=61p)"
                    .into(),
            device_card: "Aadc%d [ %s ] [ %s ] custom_adc".into(),
            max_nodes: Some(2),
        });
    let result = Engine::default().run_tran(&deck, 2e-9, 370e-12).unwrap();
    let trace = result.digital_trace_named("q").unwrap();
    assert_eq!(trace.len(), 5, "{trace:?}");
    for (point, (state, time)) in trace.iter().zip([
        (Zero, 0.0),
        (Unknown, 237e-12),
        (One, 837e-12),
        (Unknown, 1261e-12),
        (Zero, 1861e-12),
    ]) {
        assert_eq!(point.value.state, state, "{trace:?}");
        assert!(
            (point.time - time).abs() < 2e-20,
            "expected {time:e}, got {point:?}"
        );
    }
    let bad = result.digital_trace_named("bad").unwrap();
    assert_eq!(
        bad.len(),
        1,
        "a converter bank must not publish an intermediate word: {bad:?}"
    );
    assert_eq!(bad[0].value.state, Zero);
    let voltage = waveform(&result, "q");
    for (time, expected) in [
        (0.5e-9, 0.5 / 1.02),
        (1.0e-9, 1.0 / 1.02),
        (1.5e-9, 0.5 / 1.02),
    ] {
        let index = result
            .time
            .iter()
            .position(|sample| *sample >= time)
            .unwrap();
        assert!(
            (voltage[index] - expected).abs() < 1e-6,
            "t={}, V(q)={}",
            result.time[index],
            voltage[index]
        );
    }
}

#[test]
fn template_adc_localizes_internal_differential_controls() {
    let model = ModelFile::new(
        "internal_threshold",
        r#"
`timescale 1ps/1ps
module sample_internal(d,q);
 input d; wire d;
 output q; wire q;
 assign q=d;
endmodule
"#,
    );
    // The divider makes V(sensed)=V(pin)/2. The comparator sees the
    // reversed differential quantity, so its -0.2 threshold is at V(pin)=0.4.
    let template = ModelFile::new(
        "sensing_subckt",
        r#"
.subckt sensing a d
R1 a sensed 1k
R2 sensed 0 1k
A1 [%vd[0 sensed]] [d] detector
.model detector adc_bridge(in_low=-0.2 in_high=-0.2 rise_delay=37p fall_delay=61p)
.ends sensing
"#,
    );
    let mut deck = Netlist::parse(&format!(
        "* template internal differential control\n.param vcc=1\nV1 pin 0 pwl(0 0 1n 1 2n 0)\nX1 pin q sample_internal\nRload q 0 1k\n.va \"{}\" sample_internal\n.end\n", model.deck_path()
    )).unwrap();
    deck.options
        .auto_bridge_templates
        .push(rspice_core::netlist::XspiceAutoBridgeTemplate {
            key: "auto_bridge_d_in".into(),
            setup_card: format!(".include \"{}\"", template.deck_path()),
            device_card: "Xsense%d %s %s sensing".into(),
            max_nodes: Some(1),
        });
    let result = Engine::default().run_tran(&deck, 2e-9, 170e-12).unwrap();
    let trace = result.digital_trace_named("q").unwrap();
    assert_eq!(trace.len(), 3, "{trace:?}");
    assert_eq!(trace[0].value.state, rspice_core::xspice::DigitalState::One);
    assert_eq!(
        trace[1].value.state,
        rspice_core::xspice::DigitalState::Zero
    );
    assert_eq!(trace[2].value.state, rspice_core::xspice::DigitalState::One);
    for (point, expected) in trace.iter().skip(1).zip([461e-12, 1637e-12]) {
        assert!(
            (point.time - expected).abs() < 2e-20,
            "expected {expected:e}, got {point:?}"
        );
    }
}

#[test]
fn multidimensional_discrete_arrays_drive_loaded_mixed_hierarchy() {
    let model = ModelFile::new(
        "matrix_controller",
        r#"
`timescale 1ns/1ps
module controller(p);
 inout p; electrical p;
 parameter integer ROW=1;
 real matrix[1:0][-1:0]='{'{2.0,3.0},'{4.0,5.0}};
 real command;
 initial begin : control
   integer offsets[1:0][3:2]='{'{0,1},'{2,3}};
   matrix[ROW][-1]=matrix[ROW][-1];
   command=matrix[ROW][-1]+offsets[ROW][2];
   #1; matrix[ROW][-1]<=matrix[ROW][-1]+2.0;
   #0; command=matrix[ROW][-1]+offsets[ROW][2];
   #1; command=matrix[ROW][-1]+offsets[ROW][2];
 end
 analog I(p)<+(V(p)-command)/1000;
endmodule
module top(p); inout p; electrical p;
 parameter integer ROW=1;
 controller #(.ROW(ROW)) u(p);
endmodule
"#,
    );
    let result = run(
        &format!(
            "* multidimensional mixed controller\nXa a top ROW=1\nXb b top ROW=0\nRa a 0 1k\nRb b 0 1k\n.va \"{}\" top module=top\n.end\n",
            model.deck_path()
        ),
        3e-9,
        0.1e-9,
    );
    for (node, initial) in [("a", 1.5), ("b", 3.5)] {
        for (&time, value) in result.time.iter().zip(waveform(&result, node)) {
            let expected = if time < 0.9e-9 {
                initial
            } else if time > 2.1e-9 {
                initial + 1.0
            } else {
                continue;
            };
            assert!(
                (value - expected).abs() < 1e-8,
                "{node} at {time}: {value} != {expected}"
            );
        }
    }
}

#[test]
fn multidimensional_mixed_direct_discrete_reads_drive_loaded_hierarchy() {
    let model = ModelFile::new(
        "direct_matrix",
        r#"
`timescale 1ns/1ps
module matrix(p); inout p; electrical p;
 parameter integer ROW=1;
 real values[1:0][-1:0]='{'{2.0,3.0},'{4.0,5.0}};
 integer offsets[1:0][-1:0]='{'{-1,0},'{-2,0}};
 reg [63:0] tags[1:0][-1:0]='{'{64'hxxxxxxxxxxxxxxx3,64'hz},'{64'hzzzzzzzzzzzzzzz5,64'hx}};
 integer row;
 initial begin
   row=ROW;
   values[row][-1]=values[row][-1];
   offsets[row][-1]=offsets[row][-1];
   #1; values[row][-1]<=values[row][-1]+2.0;
 end
 analog I(p)<+(V(p)-(values[row][-1]+offsets[row][-1]+tags[row][-1][3:0]))/1000;
endmodule
module top(p); inout p; electrical p;
 parameter integer ROW=1;
 matrix #(.ROW(ROW)) u(p);
endmodule
"#,
    );
    let result = run(
        &format!(
            "* direct mixed matrix reads\nXa a top ROW=1\nXb b top ROW=0\nRa a 0 1k\nRb b 0 1k\n.va \"{}\" top module=top\n.end\n",
            model.deck_path()
        ),
        2e-9,
        0.1e-9,
    );
    for (node, initial) in [("a", 2.0), ("b", 3.5)] {
        for (&time, value) in result.time.iter().zip(waveform(&result, node)) {
            let expected = if time < 0.9e-9 {
                initial
            } else if time > 1.1e-9 {
                initial + 1.0
            } else {
                continue;
            };
            assert!(
                (value - expected).abs() < 1e-8,
                "{node} at {time}: {value} != {expected}"
            );
        }
    }
}

#[test]
fn multidimensional_mixed_analog_samples_feed_digital_control() {
    let model = ModelFile::new(
        "sample_matrix",
        r#"
`timescale 1ns/1ps
module matrix(inp,p); inout inp,p; electrical inp,p;
 real values[1:0][-1:0]; integer words[1:0][-1:0];
 integer row; real command;
 analog begin
   values[1][-1]=3*V(inp); values[1][0]=0;
   values[0][-1]=5*V(inp); values[0][0]=0;
   words[1][-1]=-3; words[1][0]=0;
   words[0][-1]=-5; words[0][0]=0;
   I(p)<+(V(p)-command)/1000;
 end
 initial begin
   command=0; row=1;
   #1; command=values[1][-1]; command=values[row][-1]+words[row][-1];
   #1; row=0; command=values[row][-1]+words[row][-1];
 end
endmodule
module top(inp,p); inout inp,p; electrical inp,p; matrix u(inp,p); endmodule
"#,
    );
    let result = run(
        &format!(
            "* analog matrix sample feedback\nVin inp 0 2\nX1 inp out top\nRload out 0 1k\n.va \"{}\" top module=top\n.end\n",
            model.deck_path()
        ),
        3e-9,
        0.1e-9,
    );
    for (&time, value) in result.time.iter().zip(waveform(&result, "out")) {
        let expected = if time < 0.9e-9 {
            0.0
        } else if time > 1.1e-9 && time < 1.9e-9 {
            1.5
        } else if time > 2.1e-9 {
            2.5
        } else {
            continue;
        };
        assert!(
            (value - expected).abs() < 1e-8,
            "at {time}: {value} != {expected}"
        );
    }
}

// ---------------------------------------------------------------------------
// System tasks on the mixed route
// ---------------------------------------------------------------------------

/// A clocked counter that prints each rising edge and finishes on the
/// seventh, driving an RC through its D/A bridge.
const TICKER: &str = r#"
`timescale 1ns/1ns
module ticker(p, n, q);
    inout p, n;
    electrical p, n;
    output q;
    reg q, clk;
    integer count;
    initial begin clk = 0; q = 0; count = 0; end
    always #5 clk = ~clk;
    always @(posedge clk) begin
        q <= ~q;
        count = count + 1;
        $display("edge %0d at %0t", count, $time);
        if (count == 7) $finish(1);
    end
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;

fn ticker_deck(model: &ModelFile) -> String {
    format!(
        "* a clocked counter that prints and finishes\n\
         x1 p 0 q ticker\n\
         rp p 0 1meg\n\
         r1 q out 1k\n\
         c1 out 0 10p\n\
         .va \"{}\" ticker\n\
         .end\n",
        model.deck_path()
    )
}

/// One run of the ticker deck: its outcome, every HDL output record the run
/// released, and the number of timepoints its step controller rejected.
fn run_ticker(
    deck: &str,
    max_step: f64,
) -> (
    rspice_core::SimulationOutcome<TransientResult>,
    Vec<rspice_core::config::HdlOutputRecord>,
    usize,
) {
    use rspice_core::config::HdlOutputCollector;
    let collector = std::sync::Arc::new(HdlOutputCollector::new());
    let mut config = SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    let engine = Engine::new(config);
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let outcome = engine
        .run_with_outcome(&rspice_core::NoAbort, |engine, signal| {
            engine.run_tran_with_abort(&netlist, 200.0e-9, max_step, signal)
        })
        .expect("the run completes");
    let rejections = engine.convergence_quality().timestep_reductions;
    (outcome, collector.take(), rejections)
}

/// A digital `$finish` is a model finish on the
/// transient's accepted point — the run ends at the tick it was called in —
/// and everything the design printed is released at that point's commit,
/// stamped with it, once.
#[test]
fn a_digital_finish_ends_the_transient_at_its_tick() {
    use rspice_core::config::{HdlPoint, HdlStream};
    use rspice_core::{ModelFinishPoint, SimulationOutcome};
    let model = ModelFile::new("ticker", TICKER);
    let (outcome, records, _) = run_ticker(&ticker_deck(&model), 1.0e-9);
    let SimulationOutcome::Finished {
        result: Some(result),
        finish,
    } = outcome
    else {
        panic!("the seventh edge must finish the run, got {outcome:?}");
    };
    // `clk` rises at 5, 15, 25, ... ns, so the seventh rising edge is at 65 ns.
    let ModelFinishPoint::Transient { time } = finish.point else {
        panic!("a transient finish, got {:?}", finish.point);
    };
    assert!((time - 65.0e-9).abs() < 1e-15, "finished at {time:e}");
    assert!(finish.instance.eq_ignore_ascii_case("x1"), "{finish:?}");
    assert_eq!(finish.diagnostic_level, 1);
    let last = *result.time.last().expect("a result");
    assert!((last - 65.0e-9).abs() < 1e-15, "the run ended at {last:e}");

    let printed: Vec<&str> = records
        .iter()
        .filter(|record| record.stream == HdlStream::Stdout)
        .map(|record| record.text.as_str())
        .collect();
    let expected: Vec<String> = (1..=7)
        .map(|edge| format!("edge {edge} at {}\n", 10 * edge - 5))
        .collect();
    assert_eq!(printed, expected);
    for record in &records {
        let HdlPoint::Transient { time } = record.point else {
            panic!("a transient record, got {:?}", record.point);
        };
        assert!((time - record.seconds).abs() < 1e-15, "{record:?}");
    }
    assert_eq!(
        records.last().map(|record| &record.stream),
        Some(&HdlStream::Finish {
            stop: false,
            level: 1
        })
    );
}

/// An X-card with no nodes instantiates a portless
/// testbench, and each X-card instance is a root of the digital design named
/// by its SPICE path, which is what `%m` prints, at the deck's top level and
/// inside a subcircuit.
#[test]
fn a_zero_node_x_card_instantiates_a_portless_testbench_named_by_its_spice_path() {
    use rspice_core::config::{HdlOutputCollector, HdlStream};
    use rspice_core::{ModelFinishPoint, SimulationOutcome};
    let model = ModelFile::new(
        "portless_bench",
        "`timescale 1ns/1ns\n\
         module portless_bench;\n\
         initial begin #5 $display(\"%m at %0t\", $time); #5 $finish; end\n\
         endmodule\n",
    );
    for (instances, path) in [
        ("Xtb portless_bench", "xtb"),
        (
            ".subckt bench\nXtb portless_bench\n.ends\nX1 bench",
            "x1.xtb",
        ),
    ] {
        let netlist = Netlist::parse(&format!(
            "* a portless testbench beside a resistor\nV1 a 0 1\nR1 a 0 1k\n{instances}\n\
             .va \"{}\" portless_bench\n.end\n",
            model.deck_path()
        ))
        .expect("the deck parses");
        let collector = std::sync::Arc::new(HdlOutputCollector::new());
        let mut config = SimulationConfig::default();
        config.hdl.output = Some(collector.clone());
        let outcome = Engine::new(config)
            .run_with_outcome(&rspice_core::NoAbort, |engine, signal| {
                engine.run_tran_with_abort(&netlist, 100e-9, 1e-9, signal)
            })
            .expect("the run completes");
        let SimulationOutcome::Finished { finish, .. } = outcome else {
            panic!("the testbench's $finish ends the run, got {outcome:?}");
        };
        let ModelFinishPoint::Transient { time } = finish.point else {
            panic!("a transient finish, got {:?}", finish.point);
        };
        assert!((time - 10e-9).abs() < 1e-18, "finished at {time:e}");
        let printed: Vec<String> = collector
            .take()
            .into_iter()
            .filter(|record| record.stream == HdlStream::Stdout)
            .map(|record| record.text.to_ascii_lowercase())
            .collect();
        assert_eq!(printed, [format!("{path} at 5\n")], "{finish:?}");
        assert!(finish.instance.eq_ignore_ascii_case(path), "{finish:?}");
    }
}

/// IEEE 1364-2005 section 9.7.1: a negative delay is the unsigned 64-bit time
/// of the same bits, so `#d` with `d = -5` waits 2^64 - 5 ns, and a delay that
/// long ends after the run. The rest of the design keeps running: Icarus
/// Verilog 13 prints `alive at 20` for this module too.
#[test]
fn a_delay_past_the_end_of_the_run_leaves_the_rest_of_the_design_running() {
    use rspice_core::config::{HdlOutputCollector, HdlStream};
    let model = ModelFile::new(
        "negative_delay",
        "`timescale 1ns/1ns\n\
         module tb(o);\n\
         output o; reg o; integer d;\n\
         initial begin o = 0; d = -5; #d $display(\"neg fired at %0t\", $time); end\n\
         initial begin #64'hFFFFFFFFFFFFFFFF $display(\"late\"); end\n\
         initial begin #20 $display(\"alive at %0t\", $time); end\n\
         endmodule\n",
    );
    let netlist = Netlist::parse(&format!(
        "* a negative delay\nx1 o tb\nr1 o 0 1k\n.hdl \"{}\" module=tb\n.end\n",
        model.deck_path()
    ))
    .expect("the deck parses");
    let collector = std::sync::Arc::new(HdlOutputCollector::new());
    let mut config = SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    let result = Engine::new(config)
        .run_tran(&netlist, 100e-9, 1e-9)
        .expect("the run completes");
    assert!(
        result
            .time
            .last()
            .is_some_and(|&end| (end - 100e-9).abs() < 1e-15),
        "the run reaches its stop time"
    );
    let printed: Vec<String> = collector
        .take()
        .into_iter()
        .filter(|record| record.stream == HdlStream::Stdout)
        .map(|record| record.text.trim_end().to_owned())
        .collect();
    assert_eq!(printed, ["alive at 20"]);
}

/// IEEE 1364-2005 section 5.1.8: `==` and `!=` answer `x` only when unknown
/// bits make the relation ambiguous. A known differing bit decides them, so
/// it decides the `if`, `else if` and `while` conditions built on them. The
/// expected lines are Icarus Verilog 13's (`iverilog -g2005`) for this module.
#[test]
fn a_known_differing_bit_decides_equality_beside_unknown_bits() {
    use rspice_core::config::{HdlOutputCollector, HdlStream};
    let model = ModelFile::new(
        "equality_bench",
        "`timescale 1ns/1ns\n\
         module tb(o);\n\
         output o; reg o; reg x; reg [3:0] got, exp, v; integer i;\n\
         initial begin\n\
         o = 0; got = 4'b10x1; exp = 4'b0011;\n\
         $display(\"eq=%b ne=%b\", got == exp, got != exp);\n\
         if (got != exp) $display(\"MISMATCH detected\"); else $display(\"no mismatch reported\");\n\
         if (got == exp) $display(\"equal\"); else $display(\"not equal branch\");\n\
         $display(\"eq2=%b\", 2'b1x == 2'b0z);\n\
         $display(\"ceq=%b cne=%b\", got === exp, got !== exp);\n\
         x = 1'bx; v = 4'b1x00;\n\
         $display(\"%b %b %b\", (x == 1'b0) || 1'b1, v == 4'b0x00, v != 4'b0x00);\n\
         i = 0; while (v != 4'b0000 && i < 3) begin i = i + 1; v = 4'b0000; end\n\
         $display(\"i=%0d\", i);\n\
         v = 4'b1x00; i = 0;\n\
         if (v == 4'b0100) i = 1; else if (v != 4'b0100) i = 2; else i = 3;\n\
         $display(\"branch=%0d\", i);\n\
         $display(\"amb=%b %b\", v == 4'b1000, v != 4'b1100);\n\
         $finish;\n\
         end\n\
         endmodule\n",
    );
    let netlist = Netlist::parse(&format!(
        "* equality with a known differing bit\nx1 o tb\nr1 o 0 1k\n\
         .hdl \"{}\" module=tb\n.end\n",
        model.deck_path()
    ))
    .expect("the deck parses");
    let collector = std::sync::Arc::new(HdlOutputCollector::new());
    let mut config = SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    Engine::new(config)
        .run_with_outcome(&rspice_core::NoAbort, |engine, signal| {
            engine.run_tran_with_abort(&netlist, 10e-9, 1e-9, signal)
        })
        .expect("the run completes");
    let printed: Vec<String> = collector
        .take()
        .into_iter()
        .filter(|record| record.stream == HdlStream::Stdout)
        .map(|record| record.text.trim_end().to_owned())
        .collect();
    assert_eq!(
        printed,
        [
            "eq=0 ne=1",
            "MISMATCH detected",
            "not equal branch",
            "eq2=0",
            "ceq=0 cne=1",
            "1 0 1",
            "i=1",
            "branch=2",
            "amb=x x",
        ]
    );
}

/// An operating point prints the time-zero output once,
/// at its committed equilibrium, stamped as the operating point.
#[test]
fn an_operating_point_prints_its_time_zero_output_once() {
    use rspice_core::config::{HdlOutputCollector, HdlPoint, HdlStream};
    let model = ModelFile::new(
        "op_banner",
        "module op_banner(p, n); inout p, n; electrical p, n; integer gain;\n\
         initial begin gain = 2; $display(\"gain %0d\", gain); end\n\
         analog I(p, n) <+ gain * V(p, n) / 1000.0; endmodule\n",
    );
    let netlist = Netlist::parse(&format!(
        "* an initial block that prints\nV1 a 0 1\nR1 a p 1k\nX1 p 0 op_banner\n.va \"{}\" op_banner\n.end\n",
        model.deck_path()
    ))
    .expect("the deck parses");
    let collector = std::sync::Arc::new(HdlOutputCollector::new());
    let mut config = SimulationConfig::default();
    config.hdl.output = Some(collector.clone());
    Engine::new(config)
        .run_dc_op(&netlist)
        .expect("the operating point solves");
    let printed: Vec<_> = collector
        .take()
        .into_iter()
        .filter(|record| record.stream == HdlStream::Stdout)
        .map(|record| (record.point, record.text))
        .collect();
    assert_eq!(printed, [(HdlPoint::OperatingPoint, "gain 2\n".to_owned())]);
}

/// Output is released only when a trial is accepted, so a
/// run whose step controller throws timepoints away prints exactly what a run
/// that throws none away prints.
#[test]
fn a_rolled_back_trial_prints_nothing() {
    let model = ModelFile::new("ticker_rollback", TICKER);
    let deck = ticker_deck(&model);
    let (_, coarse, coarse_rejections) = run_ticker(&deck, 4.0e-9);
    let (_, fine, _) = run_ticker(&deck, 2.0e-11);
    assert!(
        coarse_rejections > 0,
        "this test is vacuous unless the coarse run rejected timepoints"
    );
    let shape = |records: &[rspice_core::config::HdlOutputRecord]| {
        records
            .iter()
            .map(|record| (record.tick, record.text.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(shape(&coarse), shape(&fine));
    assert_eq!(coarse.len(), 8, "seven edges and the finish");
}

/// The ticker, writing its edges to a file and dumping its variables.
const FILE_TICKER: &str = r#"
`timescale 1ns/1ns
module file_ticker(p, n, q);
    inout p, n;
    electrical p, n;
    output q;
    reg q, clk;
    integer count, fd;
    initial begin
        clk = 0; q = 0; count = 0;
        fd = $fopen("edges.txt", "w");
        $dumpfile("ticker.vcd");
        $dumpvars;
    end
    always #5 clk = ~clk;
    always @(posedge clk) begin
        q <= ~q;
        count = count + 1;
        $fdisplay(fd, "edge %0d at %0t", count, $time);
        if (count == 7) begin
            $fclose(fd);
            $finish(1);
        end
    end
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;

/// File writes land only when a trial is
/// accepted, so a run whose step controller throws timepoints away writes
/// exactly the files a run that throws none away writes — the design's own
/// file and its value change dump alike — under the run directory.
#[test]
fn a_rolled_back_trial_writes_nothing_to_its_files() {
    let model = ModelFile::new("file_ticker", FILE_TICKER);
    let deck = ticker_deck(&model).replace("ticker\n", "file_ticker\n");
    let run = |max_step: f64, name: &str| {
        let directory = std::env::temp_dir().join(format!(
            "rspice-hdl-mixed-files-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let mut config = SimulationConfig::default();
        config.hdl.run_directory = Some(directory.clone());
        let engine = Engine::new(config);
        let netlist = Netlist::parse(&deck).expect("the deck parses");
        engine
            .run_with_outcome(&rspice_core::NoAbort, |engine, signal| {
                engine.run_tran_with_abort(&netlist, 200.0e-9, max_step, signal)
            })
            .expect("the run completes");
        let rejections = engine.convergence_quality().timestep_reductions;
        let read = |file: &str| std::fs::read_to_string(directory.join(file)).unwrap();
        (read("edges.txt"), read("ticker.vcd"), rejections)
    };
    let (coarse_edges, coarse_dump, rejections) = run(4.0e-9, "coarse");
    let (fine_edges, fine_dump, _) = run(2.0e-11, "fine");
    assert!(
        rejections > 0,
        "this test is vacuous unless the coarse run rejected timepoints"
    );
    assert_eq!(coarse_edges, fine_edges);
    assert_eq!(coarse_dump, fine_dump);
    let expected: String = (1..=7)
        .map(|count| format!("edge {count} at {}\n", 10 * count - 5))
        .collect();
    assert_eq!(coarse_edges, expected);
    let dump = rspice_core::io::vcd::parse_vcd_bytes_with_limits(
        coarse_dump.as_bytes(),
        Default::default(),
    )
    .unwrap_or_else(|error| panic!("{error}:\n{coarse_dump}"));
    let clk = dump
        .signals
        .iter()
        .find(|signal| signal.variables[0].name == "clk")
        .expect("clk is dumped");
    assert_eq!(clk.changes.len(), 14, "time zero and thirteen toggles");
}

/// IEEE 1364-2005 section 18.1: a design's own `$dumpvars` lists its ports by
/// their source names, as the HDL alone does (Icarus dumps `in`, `o` and
/// `w [1:0]` in one scope). Linking the instance into the deck renamed the
/// wire ports to the linker's nets (`@port:2:x1:0 [1:0]`), so `in` and `w`
/// were missing by name, added `@port:2:x1:2` beside the reg `o`, and nested
/// the instance's scope inside itself (`x1` > `x1`).
#[test]
fn the_designs_own_dump_names_its_ports_as_the_source_does() {
    let model = ModelFile::new(
        "dump_ports",
        "`timescale 1ns/1ps\n\
         module dump_ports(in, o, w);\n\
         \x20 input in; output o; output [1:0] w; reg o; wire [1:0] w;\n\
         \x20 assign w = {in, o};\n\
         \x20 initial begin $dumpfile(\"ports.vcd\"); $dumpvars(0, dump_ports); o = 0; end\n\
         \x20 always @(in) o = in;\n\
         endmodule\n",
    );
    let deck = format!(
        "* a design that dumps its ports\n\
         v1 in 0 pulse(0 1.8 2n 0.1n 0.1n 3n 10n)\n\
         x1 in o w1 w0 dump_ports\n\
         r1 o 0 1k\nr2 w1 0 1k\nr3 w0 0 1k\n\
         .hdl \"{}\" module=dump_ports\n.end\n",
        model.deck_path()
    );
    let directory =
        std::env::temp_dir().join(format!("rspice-hdl-dump-ports-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    let mut config = SimulationConfig::default();
    config.hdl.run_directory = Some(directory.clone());
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    Engine::new(config)
        .run_tran(&netlist, 12e-9, 0.1e-9)
        .expect("the run completes");
    let text = std::fs::read_to_string(directory.join("ports.vcd")).unwrap();
    let _ = std::fs::remove_dir_all(&directory);
    let dump =
        rspice_core::io::vcd::parse_vcd_bytes_with_limits(text.as_bytes(), Default::default())
            .unwrap_or_else(|error| panic!("{error}:\n{text}"));
    let base = |name: &str| name.split('[').next().unwrap().trim().to_string();
    let mut vars: Vec<(Vec<String>, String, u32)> = dump
        .signals
        .iter()
        .flat_map(|signal| {
            signal
                .variables
                .iter()
                .map(|variable| (variable.scope.clone(), base(&variable.name), signal.width))
        })
        .collect();
    vars.sort();
    let scope = vec!["x1".to_string()];
    assert_eq!(
        vars,
        [
            (scope.clone(), "in".to_string(), 1),
            (scope.clone(), "o".to_string(), 1),
            (scope, "w".to_string(), 2),
        ],
        "{text}"
    );
    let rises = |name: &str| {
        dump.signals
            .iter()
            .find(|signal| base(&signal.variables[0].name) == name)
            .unwrap()
            .changes
            .iter()
            .filter(|change| format!("{:?}", change.value).contains("One"))
            .count()
    };
    assert!(rises("in") > 0 && rises("o") > 0, "{text}");
}

/// A mixed run that reaches its stop time without `$finish` closes the
/// design's dump with that time, as a digital run closes it with its last
/// event's (Icarus Verilog writes the end time at the end of simulation
/// however it ends). The stop time is dated as the transient's trials are,
/// floored to the design's precision, so 12.0004 ns is `#12000` at `1 ps`.
#[test]
fn a_mixed_run_that_reaches_its_stop_time_closes_the_dump_there() {
    let model = ModelFile::new(
        "dump_to_stop",
        "`timescale 1ns/1ps\n\
         module dump_to_stop(o);\n\
         \x20 output o; reg o;\n\
         \x20 initial begin $dumpfile(\"stop.vcd\"); $dumpvars(0, dump_to_stop); o = 0; #5 o = 1; end\n\
         endmodule\n",
    );
    let deck = format!(
        "* a design that dumps until the stop time\n\
         x1 o dump_to_stop\nr1 o 0 1k\n\
         .hdl \"{}\" module=dump_to_stop\n.end\n",
        model.deck_path()
    );
    let directory =
        std::env::temp_dir().join(format!("rspice-hdl-dump-stop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    let mut config = SimulationConfig::default();
    config.hdl.run_directory = Some(directory.clone());
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    Engine::new(config)
        .run_tran(&netlist, 12.0004e-9, 0.5e-9)
        .expect("the run completes");
    let text = std::fs::read_to_string(directory.join("stop.vcd")).unwrap();
    let _ = std::fs::remove_dir_all(&directory);
    assert!(text.ends_with("#5000\n1!\n#12000\n"), "{text}");
}

// ---------------------------------------------------------------------------
// Cross-domain events and values
// ---------------------------------------------------------------------------

/// Two counters in the analog half, one per edge kind of two digital clocks.
/// `rise` rises and `fall` falls at 5, 15, 25 and 35 ns, and neither has an
/// edge of its own kind at time zero (x to 0 is not a rising edge, x to 1 is
/// not a falling one).
const ANALOG_EDGE_EVENTS: &str = r#"
`timescale 1ns/1ps
`include "disciplines.vams"
module analog_edge_events(up, down);
    inout up, down;
    electrical up, down;
    reg rise, fall;
    real ups, downs;
    initial begin rise = 1'b0; fall = 1'b1; end
    always #5 begin rise = ~rise; fall = ~fall; end
    analog begin
        @(posedge rise) ups = ups + 1.0;
        @(negedge fall) downs = downs + 1.0;
        V(up) <+ ups;
        V(down) <+ downs;
    end
endmodule
"#;

/// **An analog `@(posedge d)` on a discrete signal fires at the edge's tick.**
///
/// Verilog-AMS LRM 2.4 section 7.3.6.2 runs the guarded statement at the real
/// promotion of the digital time. The incoming solve holds the old count
/// through that point and the first outgoing sample sees the new count.
/// No edge is counted twice. The RC load makes the step controller reject
/// timepoints around each jump, and a rejected trial must take its edge back.
#[test]
fn an_analog_edge_event_on_a_digital_signal_fires_at_the_edge_tick() {
    let model = ModelFile::new("analog_edge_events", ANALOG_EDGE_EVENTS);
    let deck = format!(
        "* analog event controls on digital edges\n\
         x1 up down analog_edge_events\n\
         rup up mid 1k\n\
         cmid mid 0 2p\n\
         rdown down 0 1k\n\
         .va \"{}\" analog_edge_events\n\
         .end\n",
        model.deck_path()
    );
    let edges = [5.0e-9, 15.0e-9, 25.0e-9, 35.0e-9];
    for max_step in [4.0e-9, 0.25e-9] {
        let result = run(&deck, 40.0e-9, max_step);
        for edge in edges {
            assert!(
                result.time.iter().any(|time| (time - edge).abs() < 1e-18),
                "the stepper lands on the digital edge at {edge:e} s"
            );
        }
        for node in ["up", "down"] {
            let values = waveform(&result, node);
            for (time, value) in result.time.iter().zip(&values) {
                let expected = edges.iter().filter(|edge| **edge < *time - 1e-18).count();
                assert!(
                    (value - expected as f64).abs() < 1e-9,
                    "{node} at {time:e} s with max step {max_step:e}: {value}, expected \
                     {expected}"
                );
            }
        }
    }
}

/// **An initialization from x is an edge, and it fires at the operating point.**
///
/// IEEE 1364-2005 section 9.7.2 counts x to 1 as a rising edge and x to 0 as
/// a falling one, and the initial blocks' assignments happen at time zero,
/// before the operating point is solved. So each control has run once at the
/// operating point — the `.op` answer and the transient's first point — and
/// never again: the edge is not counted a second time by the first step.
#[test]
fn an_initialization_from_x_is_an_edge_that_fires_at_the_operating_point() {
    let model = ModelFile::new(
        "initial_edges",
        r#"
`timescale 1ns/1ps
`include "disciplines.vams"
module initial_edges(up, down);
    inout up, down;
    electrical up, down;
    reg high, low;
    real ups, downs;
    initial begin high = 1'b1; low = 1'b0; end
    analog begin
        @(posedge high) ups = ups + 1.0;
        @(negedge low) downs = downs + 1.0;
        V(up) <+ ups;
        V(down) <+ downs;
    end
endmodule
"#,
    );
    let deck = format!(
        "* edges from x at time zero\n\
         x1 up down initial_edges\n\
         rup up 0 1k\n\
         rdown down 0 1k\n\
         .va \"{}\" initial_edges\n\
         .end\n",
        model.deck_path()
    );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let op = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect("the operating point solves");
    for node in ["up", "down"] {
        let index = op
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(node))
            .unwrap_or_else(|| panic!("node {node} is absent from {:?}", op.node_names));
        let value = op.node_voltages[index];
        assert!(
            (value - 1.0).abs() < 1e-9,
            "V({node}) at the operating point is {value}; the edge from x fires once"
        );
    }
    let result = run(&deck, 10.0e-9, 1.0e-9);
    for node in ["up", "down"] {
        for (time, value) in result.time.iter().zip(waveform(&result, node)) {
            assert!(
                (value - 1.0).abs() < 1e-9,
                "V({node}) at {time:e} s is {value}; the edge from x fires once, at t = 0"
            );
        }
    }
}

/// **An edge an A/D crossing causes runs the analog statement at the crossing.**
///
/// The edge is published at the crossing's refined instant, so the accepted
/// timepoint whose settle produced it is that instant, and `$abstime` there
/// is the crossing's time.
#[test]
fn an_analog_edge_event_caused_by_a_threshold_crossing_runs_at_the_crossing() {
    let model = ModelFile::new(
        "crossing_edge",
        r#"
`timescale 1ns/1ps
`include "disciplines.vams"
module crossing_edge(d, at);
    input d;
    wire d;
    inout at;
    electrical at;
    real seen;
    analog begin
        @(posedge d) seen = $abstime;
        V(at) <+ seen * 1e9;
    end
endmodule
"#,
    );
    // A 0 to 2 V ramp over 100 ns; with a 2 V supply the A/D threshold is
    // 1 V, crossed at 50 ns.
    let deck = format!(
        "* an analog event on an edge an A/D crossing caused\n\
         .param vcc=2\n\
         vin in 0 pwl(0 0 100n 2)\n\
         x1 in at crossing_edge\n\
         rat at 0 1k\n\
         .va \"{}\" crossing_edge\n\
         .end\n",
        model.deck_path()
    );
    let result = run(&deck, 100.0e-9, 2.0e-9);
    let at = waveform(&result, "at");
    let last = *at.last().unwrap();
    assert!(
        (last - 50.0).abs() < 1e-3,
        "the statement ran at {last} ns; the threshold is crossed at 50 ns"
    );
    for (time, value) in result.time.iter().zip(&at) {
        if *time < 49.999e-9 {
            assert_eq!(
                *value, 0.0,
                "nothing fires before the crossing, saw {value} at {time:e}"
            );
        }
    }
}

/// **A D/A edge does not date a crossing it could not have caused.**
///
/// The converter on `q` steps at 50 ns, and the step landing there is solved
/// with the drive from before the edge, so nothing the edge does reaches the
/// interval ending on it. The ramp on `d` crosses 1 V inside that interval,
/// at 49.9 ns, on its own account: the statement it fires must read that
/// instant, not the edge's.
#[test]
fn an_unrelated_crossing_in_the_step_onto_a_da_edge_keeps_its_own_instant() {
    check_crossing_beside_edge("");
}

/// An analog event subscribed to the digital edge also observes the
/// settled bit at 50 ns. It cannot cause the preceding crossing.
#[test]
fn an_unrelated_crossing_keeps_its_instant_beside_a_deferred_event() {
    check_crossing_beside_edge("@(posedge q) trigger=q;");
}

fn check_crossing_beside_edge(subscription: &str) {
    let model = ModelFile::new(
        "edge_beside_crossing",
        &format!(
            r#"
`timescale 1ns/1ps
`include "disciplines.vams"
module edge_beside_crossing(d, q, at, y);
    input d;
    wire d;
    output q;
    reg q;
    inout at, y;
    electrical at, y;
    real seen, trigger;
    initial begin
        q = 1'b0;
        #50 q = 1'b1;
    end
    analog begin
        @(posedge d) seen = $abstime;
        {subscription}
        V(y) <+ trigger;
        V(at) <+ seen * 1e9;
    end
endmodule
"#
        ),
    );
    // A 0 to 2 V ramp over 99.8 ns; with a 2 V supply the A/D threshold is
    // 1 V, crossed at 49.9 ns.
    let deck = format!(
        "* an A/D crossing in the step that ends on a D/A edge\n\
         .param vcc=2\n\
         vin in 0 pwl(0 0 99.8n 2)\n\
         x1 in q at y edge_beside_crossing\n\
         rq q 0 1k\n\
         ry y 0 1k\n\
         rat at 0 1k\n\
         .va \"{}\" edge_beside_crossing\n\
         .end\n",
        model.deck_path()
    );
    let result = run(&deck, 100.0e-9, 2.0e-9);
    let q = waveform(&result, "q");
    let rose = result
        .time
        .iter()
        .zip(&q)
        .find(|(_, volts)| **volts > 1.0)
        .map(|(time, _)| *time)
        .expect("the D/A output rises");
    assert!(
        rose > 50.0e-9 && rose < 50.1e-9,
        "the D/A edge is at 50 ns and drives from the first point after it, rose at {rose:e}"
    );
    let y = waveform(&result, "y");
    assert_eq!(
        *y.last().unwrap(),
        if subscription.is_empty() { 0.0 } else { 1.0 }
    );
    let at = waveform(&result, "at");
    let last = *at.last().unwrap();
    assert!(
        (last - 49.9).abs() < 1e-3,
        "the statement ran at {last} ns; the threshold is crossed at 49.9 ns"
    );
}

/// **A packed grouping of 32 bits or more reads as a real.**
///
/// Verilog-AMS 2023 Table 7-1 stops at 31 bits; beyond it RSpice reads the
/// integer value, unsigned unless declared signed, correctly rounded. Each
/// read is compared against a nearby exact double, so an inexact read is off
/// by whole units: 2^40 - 1 is exact, 2^53 + 1 rounds down to the even 2^53,
/// and 2^53 + 3 rounds up to the even 2^53 + 4.
///
/// A part-select that wide reads the same way, unsigned as every part-select
/// is: bits 47..8 of the signed -5 are forty ones, 2^40 - 1, whether the
/// select is of a vector or of one element of an unpacked array.
#[test]
fn an_analog_read_of_a_wide_packed_value_is_its_integer_value() {
    let model = ModelFile::new(
        "wide_reader",
        r#"
`timescale 1ns/1ps
`include "disciplines.vams"
module wide_reader(a, b, c, d, e, f);
    inout a, b, c, d, e, f;
    electrical a, b, c, d, e, f;
    reg [39:0] big;
    reg signed [47:0] negative;
    reg [63:0] down, up;
    reg [63:0] words[0:1];
    initial begin
        big = 40'hFF_FFFF_FFFF;
        negative = -48'sd5;
        down = 64'h0020_0000_0000_0001;
        up = 64'h0020_0000_0000_0003;
        words[0] = 64'd0;
        words[1] = 64'h0000_FFFF_FFFF_FF00;
    end
    analog begin
        V(a) <+ big - 1099511627770.0;
        V(b) <+ negative;
        V(c) <+ down - 9007199254740992.0;
        V(d) <+ up - 9007199254740992.0;
        V(e) <+ negative[47:8] - 1099511627770.0;
        V(f) <+ words[1][47:8] - 1099511627770.0;
    end
endmodule
"#,
    );
    let deck = format!(
        "* analog reads of wide packed values\n\
         x1 a b c d e f wide_reader\n\
         ra a 0 1k\n\
         rb b 0 1k\n\
         rc c 0 1k\n\
         rd d 0 1k\n\
         re e 0 1k\n\
         rf f 0 1k\n\
         .va \"{}\" wide_reader\n\
         .end\n",
        model.deck_path()
    );
    let result = run(&deck, 2.0e-9, 0.5e-9);
    for (node, expected) in [
        ("a", 5.0),
        ("b", -5.0),
        ("c", 0.0),
        ("d", 4.0),
        ("e", 5.0),
        ("f", 5.0),
    ] {
        for value in waveform(&result, node) {
            assert!(
                (value - expected).abs() < 1e-9,
                "V({node}) is {value}, expected {expected}"
            );
        }
    }
}

#[test]
fn analog_owned_real_and_integer_ports_publish_one_sample_at_the_crossing() {
    for declaration in ["output real level;", "output level; real level;"] {
        let model = ModelFile::new(
            "fractional_sample",
            &format!(
                r#"
`timescale 1ns/1ps
`include "disciplines.vams"
module fractional_sample(p, level, code, valid);
    input p; electrical p;
    {declaration}
    output integer code;
    output reg valid;
    analog begin
        @(cross(V(p) - 0.5, +1)) begin
            code = code + 1;
            level = 0.125 - code * 0.75;
        end
    end
    always @(code) valid = (code == 1 && level == -0.625);
endmodule
"#
            ),
        );
        let bits = (0..32).rev().map(|i| format!("c{i}")).collect::<Vec<_>>();
        let deck = format!(
            "* fractional analog output and clocked observer\n\
             .param vcc=1\n\
             vin p 0 pwl(0 0 10n 1 20n 0 30n 1)\n\
             x1 p level {} valid fractional_sample\n\
             rlevel level 0 10k\n\
             rvalid valid 0 1k\n\
             .va \"{}\" fractional_sample\n\
             .end\n",
            bits.join(" "),
            model.deck_path()
        );
        let result = run(&deck, 40e-9, 1e-9);
        let valid = change_times(&result, "valid");
        assert_eq!(valid.len(), 2, "{declaration}: {valid:?}");
        for (time, expected) in valid.iter().zip([5e-9, 25e-9]) {
            assert!((time - expected).abs() < 2e-12, "{valid:?}");
        }
        let voltage = *waveform(&result, "level").last().unwrap();
        assert!((voltage + 1.375).abs() < 1e-8, "{declaration} {voltage}");
    }
}

/// **An integer output port the analog body writes is driven by it.**
///
/// The analog half counts upward threshold crossings into `code`; the port's
/// discrete net carries each count from the coupled trial that assigned it,
/// and a process reading the port sees it there. The deck names one node per
/// bit of the 32-bit port.
#[test]
fn an_analog_owned_integer_output_port_drives_its_discrete_net() {
    let model = ModelFile::new(
        "crossing_counter",
        r#"
`timescale 1ns/1ps
`include "disciplines.vams"
module crossing_counter(in, code, odd);
    input in;
    electrical in;
    output code;
    integer code;
    output odd;
    reg odd;
    analog begin
        @(cross(V(in) - 0.5, +1)) code = code + 1;
    end
    always @(code) odd = code[0];
endmodule
"#,
    );
    let bits: Vec<String> = (0..32).rev().map(|bit| format!("c{bit}")).collect();
    let deck = format!(
        "* an analog-owned integer output port\n\
         .param vcc=1\n\
         vin in 0 pwl(0 0 10n 1 20n 0 30n 1)\n\
         x1 in {} odd crossing_counter\n\
         rodd odd 0 1k\n\
         .va \"{}\" crossing_counter\n\
         .end\n",
        bits.join(" "),
        model.deck_path()
    );
    let result = run(&deck, 40.0e-9, 1.0e-9);
    // Upward crossings of 0.5 V at 5 ns and 25 ns: the count goes 0, 1, 2.
    let low = change_times(&result, "c0");
    let high = change_times(&result, "c1");
    assert_eq!(
        low.len(),
        2,
        "bit 0 rises at the first crossing and falls at the second: {low:?}"
    );
    assert_eq!(
        high.len(),
        1,
        "bit 1 rises at the second crossing: {high:?}"
    );
    for (time, expected) in [(low[0], 5.0e-9), (low[1], 25.0e-9), (high[0], 25.0e-9)] {
        assert!(
            (time - expected).abs() < 2.0e-12,
            "a count lands at {time:e} s, its crossing is at {expected:e} s"
        );
    }
    assert!(
        (low[1] - high[0]).abs() < 1e-18,
        "the whole count is one co-timed publication"
    );
    let initial = result.digital_trace_named("c0").unwrap()[0].value.state;
    assert_eq!(initial, rspice_core::xspice::DigitalState::Zero);
    assert_eq!(
        change_times(&result, "odd"),
        low,
        "a process reading the port follows it"
    );
}

/// **`slew` on a digitally driven value ramps from the edge (O6).**
///
/// `d` steps from 0 to 1 at 10 ns, and `slew(d, 1e9)` rises at 1 V/ns: the
/// output is 0 up to and including 10 ns, `(t - 10 ns) * 1e9` on the way
/// up, and 1 from 11 ns on — start and duration exact to rounding.
#[test]
fn slew_of_a_digitally_driven_value_ramps_from_the_edge() {
    let model = ModelFile::new(
        "digital_slew",
        r#"
`timescale 1ns/1ps
`include "disciplines.vams"
module digital_slew(out);
    inout out;
    electrical out;
    reg d;
    initial begin d = 1'b0; #10 d = 1'b1; end
    analog V(out) <+ slew(d, 1e9, -1e9);
endmodule
"#,
    );
    let deck = format!(
        "* slew of a digitally driven value\n\
         x1 out digital_slew\n\
         rout out 0 1k\n\
         .va \"{}\" digital_slew\n\
         .end\n",
        model.deck_path()
    );
    let result = run(&deck, 20.0e-9, 0.25e-9);
    let out = waveform(&result, "out");
    let analytic = |time: f64| ((time - 10.0e-9) * 1e9).clamp(0.0, 1.0);
    for (time, value) in result.time.iter().zip(&out) {
        assert!(
            (value - analytic(*time)).abs() < 1e-9,
            "V(out) at {time:e} s is {value}, the ramp is {}",
            analytic(*time)
        );
    }
    for corner in [10.0e-9, 11.0e-9] {
        assert!(
            result.time.iter().any(|time| (time - corner).abs() < 1e-18),
            "the ramp's corner at {corner:e} s is a timepoint"
        );
    }
}

/// The instant a test's `d` steps from 0 to 1: `#10` under `1ns/1ps`.
const DISCRETE_EDGE: f64 = 10.0e-9;

/// A closed-form response to the step at [`DISCRETE_EDGE`], over time.
type Response<'a> = &'a dyn Fn(f64) -> f64;

/// A module whose analog `body` reads `reg d`, which steps from 0 to 1 at
/// [`DISCRETE_EDGE`], instantiated as `x1 out` beside `netlist`, and run to
/// `tstop` with steps of at most 1 ns — so the step that ends on the edge is
/// most of a nanosecond long, and an operator that takes the new value over it
/// errs by that much.
fn discrete_edge_run(name: &str, body: &str, netlist: &str, tstop: f64) -> TransientResult {
    let model = ModelFile::new(
        name,
        &format!(
            "`timescale 1ns/1ps\n`include \"disciplines.vams\"\n\
             module {name}(out);\n    inout out;\n    electrical out;\n    reg d;\n    real v;\n\
             initial begin d = 1'b0; #10 d = 1'b1; end\n\
             analog begin\n{body}\nend\nendmodule\n"
        ),
    );
    run(
        &format!(
            "* {name}: an analog read of a discrete step\n\
             x1 out {name}\n{netlist}\n.va \"{}\" {name}\n.end\n",
            model.deck_path()
        ),
        tstop,
        1.0e-9,
    )
}

#[test]
fn mixed_sample_inside_the_stop_time_floor_takes_the_settled_digital_input() {
    let stop = 11.0e-9 + 5.0e-21;
    let result = discrete_edge_run(
        "edge_sample_floor",
        "v = zi_nd(d, '{1}, '{1}, 1e-9, 0.0); V(out) <+ v;",
        "rout out 0 1k",
        stop,
    );
    let out = waveform(&result, "out");
    assert_eq!(at_discrete_edge(&result, &out), 0.);
    assert_eq!(result.time.last(), Some(&stop));
    assert!((out.last().unwrap() - 1.).abs() < 1e-12);
}

/// A timer newly enabled by a digital edge can be due before the step
/// that completes that edge. Its clock is an analog instant, even between ticks.
#[test]
fn a_digital_edge_can_arm_a_timer_within_the_same_hdl_tick() {
    for (name, body) in [
        (
            "direct_arm",
            "@(timer(10.0001e-9,0,0,d)) v=$abstime*1e9; V(out)<+v;",
        ),
        (
            "held_arm",
            "@(timer(10.0001e-9,0,0,v)) v=$abstime*1e9; @(posedge d) v=1; V(out)<+v;",
        ),
    ] {
        let result = discrete_edge_run(name, body, "rout out 0 1k", 11e-9);
        let out = waveform(&result, "out");
        assert_eq!(at_discrete_edge(&result, &out), 0.0);
        assert!((out.last().unwrap() - 10.0001).abs() < 1e-10, "{name}");
    }
}

/// The sample at exactly [`DISCRETE_EDGE`], which every run lands on.
fn at_discrete_edge(result: &TransientResult, values: &[f64]) -> f64 {
    let index = result
        .time
        .iter()
        .position(|time| *time == DISCRETE_EDGE)
        .expect("the edge is a timepoint");
    values[index]
}

/// **Every continuous read of a discrete value takes its left limit at the
/// edge.**
///
/// The step that ends on the edge's timepoint is solved with the value before
/// the edge, and the new value acts from the first instant after it — the D/A
/// rule. So an integral, a filter and a delay of `d` each match the response
/// to a step at the edge itself, whether the operator reads `d` or a variable
/// set from it. Read with the new value over that step, `idt(d)` gained the
/// whole step's area (0.98 ns of it here) and `laplace_nd` stood at 0.32 at
/// the edge. `transition` dates the change it first sees after the edge at
/// the edge, so its ramp starts there either way.
#[test]
fn continuous_operators_read_a_discrete_step_at_its_left_limit() {
    let ramp = |time: f64| ((time - DISCRETE_EDGE) * 1e9).max(0.0);
    let unit_ramp = |time: f64| ramp(time).min(1.0);
    let exact: [(&str, &str, Response); 6] = [
        ("edge_idt", "V(out) <+ 1e9 * idt(d, 0);", &ramp),
        (
            "edge_idt_variable",
            "v = d; V(out) <+ 1e9 * idt(v, 0);",
            &ramp,
        ),
        ("edge_idtmod", "V(out) <+ 1e9 * idtmod(d, 0, 1e3);", &ramp),
        (
            "edge_transition",
            "V(out) <+ transition(d, 0, 1e-9);",
            &unit_ramp,
        ),
        (
            "edge_transition_variable",
            "v = d ? 1.0 : 0.0; V(out) <+ transition(v, 0, 1e-9);",
            &unit_ramp,
        ),
        ("edge_slew", "V(out) <+ slew(d, 1e9, -1e9);", &unit_ramp),
    ];
    for (name, body, closed) in exact {
        let result = discrete_edge_run(name, body, "rout out 0 1k", 20.0e-9);
        for (time, value) in result.time.iter().zip(waveform(&result, "out")) {
            assert!(
                (value - closed(*time)).abs() < 1e-9,
                "{name}: V(out) at {time:e} s is {value}, the response to a step at the edge \
                 is {}",
                closed(*time)
            );
        }
    }
    // A delay lands on the first representable clock at or after the
    // physical arrival. Adding 2 ns to this edge rounds down, 1 ns rounds
    // up, and 7 ns is exact. Subtracting the edge from any clock in
    // [10 ns, 20 ns] is exact by Sterbenz's lemma, so we can check the
    // landing independently of how the scheduler adds the delay.
    for (name, body, delay) in [
        ("edge_absdelay", "V(out) <+ absdelay(d, 2e-9);", 2e-9),
        (
            "edge_absdelay_bounded",
            "V(out) <+ absdelay(d, 1e-9, 2e-9);",
            1e-9,
        ),
        (
            "edge_absdelay_variable",
            "v = d; V(out) <+ absdelay(v, 7e-9);",
            7e-9,
        ),
    ] {
        let result = discrete_edge_run(name, body, "rout out 0 1k", 20.0e-9);
        let arrival = result
            .time
            .iter()
            .position(|&time| time - DISCRETE_EDGE >= delay)
            .expect("the delayed edge is within the run");
        let landed = result.time[arrival];
        assert!(
            landed.next_down() - DISCRETE_EDGE < delay,
            "{name} landed late at {landed:e} s"
        );
        assert!(
            result
                .time
                .get(arrival + 1)
                .is_some_and(|&time| time > landed),
            "{name} needs a sample after the edge"
        );
        for (time, value) in result.time.iter().zip(waveform(&result, "out")) {
            let expected = f64::from(*time > landed);
            assert!(
                (value - expected).abs() < 1e-9,
                "{name}: V(out) at {time:e} s is {value}, expected {expected} for a step at {landed:e} s"
            );
        }
    }
    // A first-order lag holds 0 up to the edge and then follows the step to
    // the integration's own error. Over a step of `h`, the distance still to
    // go shrinks by `1 / (1 + h/τ)` under backward Euler and by
    // `(1 - h/2τ) / (1 + h/2τ)` under the trapezoidal rule — a little slower
    // and a little faster than `exp(-h/τ)` — and every step after the edge is
    // one or the other, so the response lies between the two products taken
    // over the run's own steps from the edge. Read with the new value over the
    // step into the edge, it stood at 0.32 there and led both. And once the
    // edge is behind it the solver takes the lag to second order: a build
    // that left the module's charge out of the order-two trial held it at
    // backward Euler for the whole run.
    const LAG: f64 = 2.0e-9;
    let lag = |time: f64| {
        if time > DISCRETE_EDGE {
            1.0 - (-(time - DISCRETE_EDGE) / LAG).exp()
        } else {
            0.0
        }
    };
    for (name, body) in [
        ("edge_laplace", "V(out) <+ laplace_nd(d, '{1}, '{1, 2e-9});"),
        (
            "edge_laplace_variable",
            "v = d; V(out) <+ laplace_nd(v, '{1}, '{1, 2e-9});",
        ),
    ] {
        let result = discrete_edge_run(name, body, "rout out 0 1k", 20.0e-9);
        let out = waveform(&result, "out");
        assert_eq!(at_discrete_edge(&result, &out), 0.0, "{name} at the edge");
        let (mut euler, mut trapezoid) = (1.0_f64, 1.0_f64);
        let mut second_order = false;
        for (span, value) in result.time.windows(2).zip(&out[1..]) {
            let time = span[1];
            if time <= DISCRETE_EDGE {
                assert_eq!(*value, 0.0, "{name}: V(out) at {time:e} s, before the edge");
                continue;
            }
            let ratio = (span[1] - span[0]) / LAG;
            euler /= 1.0 + ratio;
            trapezoid *= (1.0 - ratio / 2.0) / (1.0 + ratio / 2.0);
            let (low, high) = (1.0 - euler, 1.0 - trapezoid);
            assert!(
                low - 1e-12 <= *value && *value <= high + 1e-12,
                "{name}: V(out) at {time:e} s is {value}, outside [{low}, {high}], the \
                 backward-Euler and trapezoidal responses over the run's steps from the edge \
                 (the exact lag is {})",
                lag(time)
            );
            second_order |= *value > low + 1e-6;
        }
        assert!(
            second_order,
            "{name}: the lag stayed at backward Euler for the whole run"
        );
    }
}

/// **A discrete step reaches a capacitor of the netlist from the edge.**
///
/// Whether the charge comes from `ddt` of the value or from an instantaneous
/// contribution of it into an RC, none of it may arrive before the edge: the
/// capacitor holds its old voltage at the edge and the response then follows
/// the closed form to integration accuracy. Read with the new value over the
/// step into the edge, both delivered half their charge before it — 0.51 V and
/// 0.49 V at the edge.
#[test]
fn a_discrete_step_charges_a_netlist_capacitor_from_the_edge() {
    let decay = |time: f64| {
        if time > DISCRETE_EDGE {
            (-(time - DISCRETE_EDGE) / 1.0e-9).exp()
        } else {
            0.0
        }
    };
    let charge = |time: f64| {
        if time > DISCRETE_EDGE {
            1.0 - (-(time - DISCRETE_EDGE) / 1.0e-9).exp()
        } else {
            0.0
        }
    };
    let cases: [(&str, &str, &str, &str, Response); 3] = [
        (
            "edge_ddt",
            "I(out) <+ -1e-12 * ddt(d);",
            "rout out 0 1k\ncout out 0 1p",
            "out",
            &decay,
        ),
        (
            "edge_ddt_variable",
            "v = d; I(out) <+ -1e-12 * ddt(v);",
            "rout out 0 1k\ncout out 0 1p",
            "out",
            &decay,
        ),
        (
            "edge_source_rc",
            "V(out) <+ d;",
            "rout out mid 1k\ncmid mid 0 1p",
            "mid",
            &charge,
        ),
    ];
    for (name, body, netlist, node, closed) in cases {
        let result = discrete_edge_run(name, body, netlist, 20.0e-9);
        let values = waveform(&result, node);
        assert_eq!(
            at_discrete_edge(&result, &values),
            0.0,
            "{name} at the edge"
        );
        for (time, value) in result.time.iter().zip(&values) {
            assert!(
                (value - closed(*time)).abs() < 0.02,
                "{name}: V({node}) at {time:e} s is {value}, the closed form is {}",
                closed(*time)
            );
        }
    }
}

/// **An instantaneous read and a sampler take the left limit; an event body
/// takes the new value.**
///
/// `I(out) <+ -d * 1m` into 1 kΩ holds the old value at the edge, as a D/A
/// bridge does, and the new one from the first point after it. A `zi_nd`
/// sampling at the edge itself captures the value before it, a sampler with
/// no hold time, so its output moves one period later. An `@(posedge d)` body
/// runs because of the edge and reads what it settled: `v = d` there is 1 at
/// the edge, and its output steps immediately after the edge.
#[test]
fn instantaneous_reads_and_samplers_take_the_left_limit_and_event_bodies_the_new_value() {
    let result = discrete_edge_run(
        "edge_resistive",
        "I(out) <+ -d * 1e-3;",
        "rout out 0 1k",
        20.0e-9,
    );
    let out = waveform(&result, "out");
    assert_eq!(at_discrete_edge(&result, &out), 0.0);
    for (time, value) in result.time.iter().zip(&out) {
        if *time > DISCRETE_EDGE {
            assert!(
                (value - 1.0).abs() < 1e-9,
                "V(out) at {time:e} s is {value}"
            );
        }
    }

    // Samples at every nanosecond; the one at the edge holds 0, the next 1,
    // and each sample's output ramps over the default transition, one period.
    let result = discrete_edge_run(
        "edge_sampler",
        "V(out) <+ zi_nd(d, '{1}, '{1}, 1e-9);",
        "rout out 0 1k",
        14.5e-9,
    );
    let sampled = |time: f64| (time - (DISCRETE_EDGE + 1.0e-9)).clamp(0.0, 1.0e-9) * 1e9;
    for (time, value) in result.time.iter().zip(waveform(&result, "out")) {
        assert!(
            (value - sampled(*time)).abs() < 1e-9,
            "zi_nd output at {time:e} s is {value}, sampling the left limit at the edge gives {}",
            sampled(*time)
        );
    }

    let result = discrete_edge_run(
        "edge_event_body",
        "@(posedge d) v = d; V(out) <+ v;",
        "rout out 0 1k",
        20.0e-9,
    );
    let out = waveform(&result, "out");
    assert_eq!(at_discrete_edge(&result, &out), 0.0);
    let next = result.time.iter().position(|&t| t > DISCRETE_EDGE).unwrap();
    assert!(result.time[next] - DISCRETE_EDGE <= 1.0e-12 + 1e-18);
    assert!(
        out[next..].iter().all(|&v| v == 1.0),
        "the event body reads 1"
    );
}

/// **A step landing on a discrete activation keeps its integration order.**
///
/// A read outside an event body takes its left limit at the activation, so
/// the landing interval is smooth and is solved at the order in force; an
/// `@(posedge d)` body that only runs tasks reaches no equation either. An
/// event body that writes a value a contribution reads changes the equations
/// from the first instant after the landing. An RC (tau = 10 ns) behind a 20 MHz sine
/// shares the run with each module, whose own node it never sees. On each
/// step that lands on an activation, the RC's error against its analytic
/// response, less the previous point's error carried by the trapezoidal
/// factor, is what the landing step added: within `h^3/12 |v'''|` for the
/// trapezoidal rule, about `h^2/2 |v''|` for backward Euler.
#[test]
fn a_discrete_landing_keeps_the_trapezoidal_bound_even_when_an_event_steps_a_contribution() {
    let (tau, w) = (1.0e-8, 2.0 * std::f64::consts::PI * 20.0e6);
    let wt = w * tau;
    let amplitude = 1.0 / (1.0 + wt * wt).sqrt();
    let analytic =
        |t: f64| ((w * t).sin() - wt * (w * t).cos() + wt * (-t / tau).exp()) / (1.0 + wt * wt);
    // The largest ratio of a landing step's own error to the trapezoidal bound.
    let worst = |name: &str, body: &str| {
        let model = ModelFile::new(
            name,
            &format!(
                "`timescale 1ns/1ps\n`include \"disciplines.vams\"\n\
                 module {name}(aux);\n    inout aux;\n    electrical aux;\n    reg d;\n    \
                 real v;\n    initial d = 1'b0;\n    always #5 d = ~d;\n\
                 analog begin\n{body}\nend\nendmodule\n"
            ),
        );
        let result = run(
            &format!(
                "* {name}: an RC beside a discrete clock\nx1 aux {name}\nraux aux 0 1k\n\
                 V1 in 0 SIN(0 1 20Meg)\nR1 in out 1k\nC1 out 0 10p\n.va \"{}\" {name}\n.end\n",
                model.deck_path()
            ),
            100.0e-9,
            1.0e-9,
        );
        let time = &result.time;
        let out = waveform(&result, "out");
        let error = |i: usize| out[i] - analytic(time[i]);
        let mut landings = 0;
        let mut ratio = 0.0_f64;
        for i in 1..time.len() {
            let edges = time[i] / 5.0e-9;
            if (edges - edges.round()).abs() > 1.0e-6 {
                continue;
            }
            landings += 1;
            let h = time[i] - time[i - 1];
            let carried = (1.0 - h / (2.0 * tau)) / (1.0 + h / (2.0 * tau)) * error(i - 1);
            // |v'''| of the sine response and of its decaying start.
            let third = w.powi(3) * amplitude
                + wt / (1.0 + wt * wt) * (-time[i - 1] / tau).exp() / tau.powi(3);
            let bound = h.powi(3) / 12.0 * third;
            ratio = ratio.max((error(i) - carried).abs() / bound);
        }
        assert!(landings >= 19, "{name}: {landings} landings on the clock");
        eprintln!(
            "{name}: {} points, {landings} landings, worst landing error / trapezoidal bound \
             {ratio:.3}",
            time.len()
        );
        ratio
    };
    let left = worst("landing_left_limit", "V(aux) <+ d;");
    let tasks = worst(
        "landing_event_tasks",
        "@(posedge d) $strobe(\"edge\");\nV(aux) <+ d;",
    );
    let feeds = worst("landing_event_feeds", "@(posedge d) v = d;\nV(aux) <+ v;");
    // The bound is the leading term; the next is smaller by about h * w, an
    // eighth at the 1 ns step.
    for (case, ratio) in [
        ("left-limit read", left),
        ("task-only event body", tasks),
        ("event assignment feeding a contribution", feeds),
    ] {
        assert!(
            ratio <= 1.25,
            "{case}: a landing step erred {ratio:.3} times the trapezoidal bound"
        );
    }
}

/// **`.SAVE I(x)` on a runtime Verilog-A instance reports its current.**
///
/// The instance keeps no per-terminal current of its own, so the saved
/// terminal is metered. Both runtime routes — an analog-only module and a
/// mixed one, whose continuous half stamps the same contribution — report the
/// current into the first terminal, `V(a) / 1 kΩ`, at every sample.
#[test]
fn saving_the_current_of_a_runtime_veriloga_instance_reports_it() {
    for (name, source) in [
        (
            "analog_load",
            "`include \"disciplines.vams\"\n\
             module analog_load(p, n); inout p, n; electrical p, n;\n\
             analog I(p, n) <+ V(p, n) / 1000.0; endmodule\n",
        ),
        (
            "mixed_load",
            "`timescale 1ns/1ps\n`include \"disciplines.vams\"\n\
             module mixed_load(p, n); inout p, n; electrical p, n; reg on;\n\
             initial on = 1'b1;\n\
             analog I(p, n) <+ on * V(p, n) / 1000.0; endmodule\n",
        ),
    ] {
        let model = ModelFile::new(name, source);
        let deck = format!(
            "* a saved runtime Verilog-A current\n\
             v1 a 0 1\n\
             x1 a 0 {name}\n\
             .save v(a) i(x1)\n\
             .va \"{}\" {name}\n\
             .end\n",
            model.deck_path()
        );
        let netlist = Netlist::parse(&deck).expect("the deck parses");
        let result = Engine::new(SimulationConfig::default())
            .run_tran(&netlist, 2e-9, 1e-9)
            .unwrap_or_else(|error| panic!("{name}: the save is honoured: {error}"));
        let current = result
            .try_branch_current_waveform_named("x1")
            .unwrap_or_else(|| panic!("{name}: I(x1) is in the result"));
        assert_eq!(current.len(), result.time.len(), "{name}");
        for (index, value) in current.iter().enumerate() {
            assert!(
                (value - 1e-3).abs() < 1e-15,
                "{name}: I(x1) at sample {index} is {value}, V(a) / 1 kΩ is 1 mA"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// `force` on boundary nets (IEEE 1364-2005 section 9.3.2)
// ---------------------------------------------------------------------------

/// `a` arrives across an A/D bridge and `z` leaves across a D/A one; both are
/// forced from 20 ns to 70 ns.
const FORCED_BOUNDARY: &str = r#"
`include "disciplines.vams"
`timescale 1ns/1ns
module forced_boundary(p, n, a, y, z);
    inout p, n;
    electrical p, n;
    input a;
    output y, z;
    wire a, y, z;
    reg zr;
    assign y = a;
    assign z = zr;
    initial begin
        zr = 1'b0;
        #20 force a = 1'b0; force z = 1'b1;
        #50 release a; release z;
    end
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;

fn forced_boundary_deck(model: &ModelFile) -> String {
    format!(
        "* forced boundary nets\n\
         vin in 0 pulse(0 3.3 10n 0.1n 0.1n 20n 50n)\n\
         x1 p 0 in ys zs forced_boundary\n\
         rp p 0 1meg\n\
         ry ys 0 10k\n\
         rz zs 0 10k\n\
         .va \"{}\" forced_boundary\n\
         .tran 0.2n 120n\n\
         .end\n",
        model.deck_path()
    )
}

fn levels(result: &TransientResult, net: &str) -> Vec<(f64, String)> {
    result
        .digital_trace_named(net)
        .unwrap_or_else(|| panic!("net '{net}' has no digital trace"))
        .iter()
        .map(|point| (point.time, format!("{:?}", point.value.state)))
        .collect()
}

/// The A/D drive into a forced input is overridden for as long as the force
/// lasts: the input's edges at 30 ns and 60 ns never reach `y`, and the
/// release at 70 ns re-resolves `a` to the bridge's high level at once. The
/// D/A bridge on a forced output converts the forced value, not the driver's.
#[test]
fn a_forced_boundary_net_overrides_its_bridge_and_reaches_its_converter() {
    let model = ModelFile::new("forced_boundary", FORCED_BOUNDARY);
    let result = run(&forced_boundary_deck(&model), 120.0e-9, 0.2e-9);
    let near = |points: &[(f64, String)], expected: &[(f64, &str)]| {
        assert_eq!(points.len(), expected.len(), "{points:?}");
        for ((time, state), (want, level)) in points.iter().zip(expected) {
            assert!((time - want).abs() < 0.5e-9, "{points:?}");
            assert_eq!(state, level, "{points:?}");
        }
    };
    near(
        &levels(&result, "ys"),
        &[
            (0.0, "Zero"),
            (10.0e-9, "One"),
            (20.0e-9, "Zero"),
            (70.0e-9, "One"),
            (80.2e-9, "Zero"),
            (110.1e-9, "One"),
        ],
    );
    near(
        &levels(&result, "zs"),
        &[(0.0, "Zero"), (20.0e-9, "One"), (70.0e-9, "Zero")],
    );
    let zs = waveform(&result, "zs");
    assert!(
        zs.iter().any(|volts| *volts > 1.0),
        "the D/A drives the forced one"
    );
}

/// A trial rejected while a force is in effect, or while one is being
/// installed or released, leaves the overrides exactly as it found them.
#[test]
fn rejected_timepoints_leave_forces_exactly_where_they_found_them() {
    let model = ModelFile::new("forced_boundary_rollback", FORCED_BOUNDARY);
    let deck = forced_boundary_deck(&model).replace(".tran 0.2n 120n", ".tran 1n 200n");
    let (coarse, coarse_rejections) = run_divider_with_rejection_count(&deck, 4.0e-9);
    let (fine, _) = run_divider_with_rejection_count(&deck, 2.0e-11);
    assert!(
        coarse_rejections > 0,
        "this test is vacuous unless the coarse run actually rejected timepoints"
    );
    for net in ["ys", "zs"] {
        let coarse = levels(&coarse, net);
        let fine = levels(&fine, net);
        assert_eq!(
            coarse.len(),
            fine.len(),
            "{net}: {coarse:?} against {fine:?}"
        );
        for (coarse, fine) in coarse.iter().zip(&fine) {
            assert_eq!(coarse.1, fine.1, "{net}");
            assert!(
                (coarse.0 - fine.0).abs() < 1.0e-15,
                "{net}: {coarse:?} {fine:?}"
            );
        }
    }
}

/// A toggling output variable, forced high from 25 ns to 55 ns; after the
/// release it keeps the forced value until its next procedural write.
const FORCED_OUTPUT: &str = r#"
`include "disciplines.vams"
`timescale 1ns/1ns
module forced_output(p, n, z);
    inout p, n;
    electrical p, n;
    output z;
    reg z;
    initial z = 1'b0;
    always #10 z = ~z;
    initial begin #25 force z = 1'b1; #30 release z; end
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;

/// A checkpoint taken while a force is in effect resumes with it in effect,
/// and the release after the seam happens as in the unbroken run.
#[test]
fn a_mixed_checkpoint_resumes_with_the_forces_in_effect() {
    use rspice_core::engine::{TransientCheckpoint, TransientStartupMode};
    let model = ModelFile::new("forced_output_checkpoint", FORCED_OUTPUT);
    let deck = format!(
        "* a forced output across a checkpoint\n\
         x1 p 0 zs forced_output\n\
         rp p 0 1meg\n\
         rz zs 0 10k\n\
         .va \"{}\" forced_output\n\
         .tran 0.2n 120n\n\
         .end\n",
        model.deck_path()
    );
    let baseline = run(&deck, 120.0e-9, 0.2e-9);
    let near = levels(&baseline, "zs");
    let expected = [
        (0.0, "Zero"),
        (10.0e-9, "One"),
        (20.0e-9, "Zero"),
        (25.0e-9, "One"),
        (60.0e-9, "Zero"),
        (70.0e-9, "One"),
    ];
    for ((time, state), (want, level)) in near.iter().zip(expected) {
        assert!((time - want).abs() < 0.5e-9 && state == level, "{near:?}");
    }
    let netlist = Netlist::parse(&deck).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let (baseline, scheduled) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &netlist,
            120e-9,
            0.2e-9,
            TransientStartupMode::OperatingPoint,
            &[40e-9],
            &rspice_core::NoAbort,
        )
        .unwrap();
    let saved = &scheduled[0].checkpoint;
    let text = saved
        .to_bytes(rspice_core::engine::TransientCheckpointEncoding::Unpacked)
        .unwrap();
    let restored = TransientCheckpoint::from_bytes(&text).unwrap();
    let (resumed, _) = engine
        .run_tran_resume_with_abort(&netlist, &restored, 120e-9, 0.2e-9, &rspice_core::NoAbort)
        .unwrap();
    let after = |points: Vec<(f64, String)>| {
        points
            .into_iter()
            .filter(|(at, _)| *at > saved.time)
            .collect::<Vec<_>>()
    };
    let expected = after(levels(&baseline, "zs"));
    assert!(!expected.is_empty(), "zs must move after the seam");
    assert_eq!(after(levels(&resumed, "zs")), expected);
}

const ASSIGNED_INPUT: &str = r#"
`include "disciplines.vams"
`timescale 1ns/1ns
module assigned_input(p, n, a, y, z);
    inout p, n;
    electrical p, n;
    input a;
    output y, z;
    wire a, y, z;
    reg zr;
    assign y = a;
    assign z = zr;
    initial zr = 1'b0;
    analog I(p, n) <+ V(p, n) / 1000000.0;
endmodule
"#;

/// A mixed checkpoint of a module whose A/D-fed input drives an `assign`
/// saves, restores and resumes onto the uninterrupted run's edges. The
/// instance's driver map is part of the coordinator's topology identity; a
/// driver is keyed by a (signal, index) pair, which once failed the capture
/// with "key must be a string".
#[test]
fn a_mixed_checkpoint_round_trips_an_assign_fed_by_an_a_d_input() {
    use rspice_core::engine::{TransientCheckpoint, TransientStartupMode};
    let model = ModelFile::new("assigned_input_checkpoint", ASSIGNED_INPUT);
    let deck = format!(
        "* an A/D-fed input into an assign across a checkpoint\n\
         vin in 0 pulse(0 3.3 10n 0.1n 0.1n 20n 50n)\n\
         x1 p 0 in ys zs assigned_input\n\
         rp p 0 1meg\n\
         ry ys 0 10k\n\
         rz zs 0 10k\n\
         .va \"{}\" assigned_input\n\
         .tran 0.2n 120n\n\
         .end\n",
        model.deck_path()
    );
    let netlist = Netlist::parse(&deck).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let (baseline, scheduled) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &netlist,
            120e-9,
            0.2e-9,
            TransientStartupMode::OperatingPoint,
            &[40e-9],
            &rspice_core::NoAbort,
        )
        .unwrap();
    let saved = &scheduled[0].checkpoint;
    let text = saved
        .to_bytes(rspice_core::engine::TransientCheckpointEncoding::Unpacked)
        .unwrap();
    let restored = TransientCheckpoint::from_bytes(&text).unwrap();
    let (resumed, _) = engine
        .run_tran_resume_with_abort(&netlist, &restored, 120e-9, 0.2e-9, &rspice_core::NoAbort)
        .unwrap();
    let after = |points: Vec<(f64, String)>| {
        points
            .into_iter()
            .filter(|(at, _)| *at > saved.time)
            .collect::<Vec<_>>()
    };
    let expected = after(levels(&baseline, "ys"));
    assert!(
        expected.len() >= 2,
        "ys must follow the input after the seam: {expected:?}"
    );
    assert_eq!(after(levels(&resumed, "ys")), expected);
}

/// The analog solution dates an A/D crossing between two femtoseconds nearly
/// always, and the input net's trace keeps that instant. The VCD export
/// refused the whole run over it, after simulating, because no timescale
/// held the instant exactly. The HDL saw each edge at its nearest tick of the
/// design precision (`timescale 1ns/1ps`), so the dump writes it there, at
/// `1 ps`, the tick the HDL's own `$dumpvars` uses; the trace keeps the
/// physical instant.
#[test]
fn a_mixed_run_dumps_crossings_dated_between_two_femtoseconds() {
    let model = ModelFile::new(
        "crossing_reader",
        "`timescale 1ns/1ps\n\
         module rx(in, o);\n\
         input in; output o; reg o;\n\
         initial o = 0;\n\
         always @(in) o = in;\n\
         endmodule\n",
    );
    let result = run(
        &format!(
            "* A/D crossings between two femtoseconds\n\
             v1 in 0 pwl(0 0 10n 0 17n 2.9 20n 2.9 27n 0)\nx1 in o rx\nr1 o 0 1k\n\
             .hdl \"{}\" module=rx\n.end\n",
            model.deck_path()
        ),
        30e-9,
        1e-9,
    );
    let changes: Vec<f64> = result
        .digital_trace_named("in")
        .expect("the input net is traced")
        .iter()
        .skip(1)
        .map(|point| point.time)
        .collect();
    assert_eq!(changes.len(), 2, "one rise and one fall: {changes:?}");
    assert!(
        changes
            .iter()
            .any(|time| (time * 1e15 - (time * 1e15).round()).abs() > 1e-3),
        "a crossing between two femtoseconds: {changes:?}"
    );

    let document = rspice_core::execution::event_vcd_document(
        "tran",
        &result.digital_traces,
        &result.real_traces,
        &result.digital_buses,
    )
    .expect("the run dumps");
    assert_eq!(
        result
            .digital_traces
            .iter()
            .find(|trace| trace.node_name.eq_ignore_ascii_case("in"))
            .and_then(|trace| trace.hdl_time_precision),
        Some(1e-12),
        "the HDL reads the input net"
    );
    assert_eq!(document.timescale.to_string(), "1 ps");
    let input = document
        .signals
        .iter()
        .find(|signal| {
            signal
                .variables
                .iter()
                .any(|variable| variable.name.eq_ignore_ascii_case("in"))
        })
        .expect("the input net is dumped");
    let ticks: Vec<u64> = input
        .changes
        .iter()
        .skip(1)
        .map(|change| change.tick)
        .collect();
    assert_eq!(
        ticks,
        changes
            .iter()
            .map(|time| (time / 1e-12).round() as u64)
            .collect::<Vec<_>>()
    );
}

/// A real event net between two HDL instances is an `E(node)` column of the
/// table projection: `.save E(n)` selects it, where it was "unavailable for
/// TRAN analysis", and an unrestricted export carries it beside the `D(node)`
/// columns, where it was left out without a word. Each value holds until the
/// next event, as a `D(node)` level does.
#[test]
fn a_real_event_net_is_a_held_e_column_a_save_can_select() {
    use rspice_core::execution::{
        AnalysisResultKind, ProjectionSource, SignalProjection, transient_projection_signals,
    };
    let model = ModelFile::new(
        "real_event_column",
        "`timescale 1ns/1ps\n\
         module src(o);\n output o; wreal o; real r;\n initial r = 0.1;\n assign o = r;\n \
         always #5 r = r * 2.0;\nendmodule\n\
         module snk(i, d);\n input i; wreal i; output d; reg d;\n initial d = 0;\n \
         always @(i) d = (i > 1.0);\nendmodule\n",
    );
    for save in ["", ".save E(n) D(d)\n", ".save e(n)\n"] {
        let netlist = Netlist::parse(&format!(
            "* a real event net\nx1 n src\nx2 n d snk\n{save}\
             .hdl \"{path}\" module=src\n.hdl \"{path}\" module=snk\n.end\n",
            path = model.deck_path()
        ))
        .expect("the deck parses");
        let result = Engine::new(SimulationConfig::default())
            .run_tran(&netlist, 27e-9, 1e-9)
            .expect("the run completes");
        let source = ProjectionSource::new(AnalysisResultKind::Transient, "TRAN")
            .with_axis(result.time.as_slice())
            .with_signals(transient_projection_signals(&result).expect("the inventory"));
        let projected = SignalProjection::from_netlist(&netlist)
            .expect("the projection builds")
            .project(&netlist.params, &source, &rspice_core::NoAbort)
            .unwrap_or_else(|error| panic!("{save:?}: {error}"));
        let names: Vec<&str> = projected
            .signals()
            .iter()
            .map(|signal| signal.descriptor().display_name())
            .collect();
        let column = projected
            .signals()
            .iter()
            .find(|signal| {
                signal
                    .descriptor()
                    .display_name()
                    .eq_ignore_ascii_case("E(n)")
            })
            .unwrap_or_else(|| panic!("{save:?}: no E(n) among {names:?}"));
        if save.contains("D(d)") {
            assert_eq!(names.len(), 2, "{names:?}");
        }
        assert!(column.validity().iter().all(|&valid| valid));
        let values = column.real().expect("a real column");
        assert_eq!(values.len(), result.time.len());
        for (time, value) in result.time.iter().zip(values) {
            let doublings = ((time + 1e-15) / 5e-9).floor() as i32;
            let expected = 0.1 * 2f64.powi(doublings);
            assert!(
                (value - expected).abs() <= 1e-12 * expected,
                "{save:?}: E(n) at {time:e} s is {value}, not {expected}"
            );
        }
    }
}

/// A `wreal` output no HDL module reads leaves its deck net analog: a
/// converter drives the net from a private endpoint. The value is recorded
/// under the deck net's own name, as a converted digital bit is, so `E(w)`
/// reads it there.
#[test]
fn a_real_output_with_no_hdl_reader_is_recorded_on_its_deck_net() {
    use rspice_core::execution::{
        AnalysisResultKind, ProjectionSource, SignalProjection, transient_projection_signals,
    };
    let model = ModelFile::new(
        "real_on_deck_net",
        "`include \"disciplines.vams\"\n`timescale 1ns/1ps\n\
         module src(d, w);\n  output d; reg d;\n  output w; wreal w; real wv;\n\
         assign w = wv;\n  initial begin d = 0; wv = 0.5; #2 d = 1; wv = 1.5; end\n\
         endmodule\n",
    );
    let netlist = Netlist::parse(&format!(
        "* a real boundary on an analog net\n.hdl \"{}\"\nX1 d w src\nR1 d 0 1k\nR2 w 0 1k\n\
         .save E(w)\n.end\n",
        model.deck_path()
    ))
    .expect("the deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 4e-9, 1e-9)
        .expect("the run completes");
    let points: Vec<(f64, f64)> = result
        .real_trace_named("w")
        .unwrap_or_else(|| {
            panic!(
                "no real trace on the deck net among {:?}",
                result
                    .real_traces
                    .iter()
                    .map(|trace| &trace.node_name)
                    .collect::<Vec<_>>()
            )
        })
        .iter()
        .map(|point| (point.time, point.value))
        .collect();
    assert_eq!(points, [(0.0, 0.5), (2e-9, 1.5)]);
    let source = ProjectionSource::new(AnalysisResultKind::Transient, "TRAN")
        .with_axis(result.time.as_slice())
        .with_signals(transient_projection_signals(&result).expect("the inventory"));
    let projected = SignalProjection::from_netlist(&netlist)
        .expect("the projection builds")
        .project(&netlist.params, &source, &rspice_core::NoAbort)
        .unwrap_or_else(|error| panic!("{error}"));
    let column = projected
        .signals()
        .iter()
        .find(|signal| {
            signal
                .descriptor()
                .display_name()
                .eq_ignore_ascii_case("E(w)")
        })
        .expect("E(w) is projected");
    let values = column.real().expect("a real column");
    for (time, value) in result.time.iter().zip(values) {
        let expected = if *time >= 2e-9 { 1.5 } else { 0.5 };
        assert_eq!(*value, expected, "E(w) at {time:e} s");
    }
}
