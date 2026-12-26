//! Event-domain cases where a Verilog-A/AMS module, an XSPICE code model and
//! the analog solution meet on the same net.
//!
//! Three shapes live here:
//!
//! * bare HDL event nets — a Verilog module with no analog half at all,
//!   driving another HDL module, an XSPICE code model, or an RC load;
//! * the D/A boundary a discrete output crosses when the deck gives it an
//!   analog node, with and without a load on that node;
//! * the six mixed-signal expectations an earlier audit wrote, in their
//!   ORIGINAL unloaded form. The copies that live in
//!   `veriloga_mixed_signal_regressions.rs` each carry a load the original did
//!   not have (`Rload q 0 1e12` and friends), which is exactly the shape the
//!   unloaded-output defect hides behind, so the unloaded originals are kept
//!   here.
//!
//! Pinned quantities print as `TRIFAMILY <key>=<value>`; set
//! `RSPICE_TRI_FAMILY_EMIT=1` and run with `--nocapture` to re-measure them all
//! in one pass without asserting any of them.

use super::determinism_fingerprint;
use super::digital_trace_invariants;

use determinism_fingerprint::{
    EMIT_ENV, Fingerprint, assert_fingerprints_survive_new_processes, assert_grid_survives_a_nudge,
    emitting, fingerprint, pin_fingerprint,
};
use rspice_core::engine::TransientResult;
use rspice_core::xspice::DigitalState;
use rspice_core::{Engine, Netlist};
use std::sync::atomic::{AtomicU64, Ordering};

/// `out` of deck E, four nanoseconds after the divider's first rise.
const DECK_E_OUT_EARLY: f64 = 1.140300;
/// `out` of deck E, eight nanoseconds after the divider's first rise.
const DECK_E_OUT_LATE: f64 = 1.828464;

/// Deck E's accepted grid and analog solution, first measured 2026-09-13.
///
/// The two sampled voltages beside it are a tolerance pin: they say the RC
/// charges through the driven level, to a millivolt. This says the whole run
/// reproduces — every accepted timepoint and every node, bit for bit — which
/// is the claim a tolerance cannot make and the one a determinism gate needs.
/// Deck E is the only fixture in this file whose analog half is charged by a
/// bare HDL event net, so its grid is the event schedule and the RC together.
///
/// Re-measured twice at the same 267 points (02921aeeb moved `qdiv`'s drive
/// into an XSPICE converter, faaf0e809 centred the capacitor current), with
/// `out` against the analytic 1020-ohm x 10 pF response to its transitions
/// erring exactly as before in both: worst 0.1335 V at the 5 ns edge, which
/// was integrated over the step that ends on it.
///
/// Re-measured a third time for the left-limit D/A drive, which
/// solves each edge's own point with the drive from before it and restarts
/// the step leaving it: 267 -> 271 points, all 20 `clk` and 11 `qdiv`
/// transitions bit-identical, and `out` worst 0.1335 -> 1.08e-3 V, mean
/// 5.75e-2 -> 4.88e-4 V. The two sampled voltages beside this moved with it:
/// they are read at the first accepted point at or after their instants, so
/// what moved is the edge's head start rather than the sampling, and each is
/// now within that 1.08e-3 V of the analytic response at its own point.
///
/// Re-measured a fourth time when zero-time D/A edges began completing at a
/// breakpoint one picosecond past their instant: 271 -> 278 points, every
/// `qdiv` transition bit-identical. Each window between `qdiv` edges gains
/// that completion. The first loses three points besides, one each in three
/// places: the step after the 5 ns edge's completion resumes at 50 ps where
/// the restart after the edge was 6.7 ps; the grid that moves reaches `clk`'s
/// 10 ns activation from 0.62 ns out rather than 0.83 ns, in two steps rather
/// than three; and the restart after that activation is 50 ps rather than
/// 31 ps. The two sampled voltages beside this moved with the grid
/// (1.107262 -> 1.151593 and 1.859483 -> 1.827762), because each is read at
/// the first accepted point at or after its instant. Against the analytic
/// response at their own points, the early one erred +1.57e-4 V and now
/// +1.34e-4 V. The late one erred -3.99e-4 V and now -5.15e-4 V. That error
/// is not the edge's. It is set by the order-one step that lands on `clk`'s
/// 10 ns activation, which changes no analog drive: one step of 0.311 ns,
/// local error -9.2e-4 V, where there were two of 0.208 ns before (-4.2e-4 V
/// each). The step leaving the edge's completion adds -3.9e-5 V. With
/// RELTOL tightened tenfold both runs land within 1.2e-5 V of the analytic
/// value, and within 3e-7 V of each other.
///
/// Re-measured a fifth time when the default dialect stopped solving every
/// breakpoint landing at order one: the same 278 points, on a grid that
/// moved, every `clk` and `qdiv` transition bit-identical. The landing on
/// `clk`'s 10 ns activation is now trapezoidal, which takes out the error
/// described above: the late sample (1.827762 -> 1.828458) erred -5.15e-4 V
/// against the analytic response and now +1.61e-4 V; the early one is
/// unchanged at +1.34e-4 V. `out`'s worst error over the run is 1.94e-4 V.
///
/// Re-measured a sixth time when an HDL tick's seconds became the double
/// nearest its decimal (`ticks / 1e9` where it was `ticks * 1e-9`), which
/// moves each HDL activation by at most one ulp: the same 278 points and both
/// samples unchanged to six places.
///
/// Re-measured a seventh time when TRTOL came to default to 2 and the step
/// rule to read a trace's curvature without the trapezoid's ripple: 278 points
/// again, on a grid that moved. The early sample is read at 9.3237 ns where it
/// was at 9.3772 ns (1.151593 -> 1.140300) and errs +1.40e-4 V against the
/// analytic response where it erred +1.34e-4 V; the late one (1.828458 ->
/// 1.828464) errs +1.67e-4 V where it erred +1.61e-4 V. `out`'s worst error
/// over the run is 1.99e-4 V, from 1.94e-4 V.
const DECK_E_FINGERPRINT: Fingerprint = Fingerprint {
    points: 278,
    grid_hash: 0xd26a_e8b4_c905_5a53,
    volt_hash: 0x0979_8151_4772_eb7e,
};

/// First transition of the flop output in deck E3, and the delay every one of
/// its transitions sits behind the HDL clock rise that caused it: the model's
/// 0.1 ns `clk_delay` composed with its own default 1 ns output delay.
const DECK_E3_FIRST_EDGE: f64 = 1.61e-8;
const DECK_E3_FLOP_DELAY: f64 = 1.1e-9;

//=============================================================================
// Shared helpers
//=============================================================================

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct ModelFile(std::path::PathBuf);

impl ModelFile {
    fn new(source: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "rspice_tri_family_events_{}_{}.va",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, source).expect("write model file");
        Self(path)
    }

    fn path(&self) -> String {
        self.0.display().to_string().replace('\\', "/")
    }
}

impl Drop for ModelFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn pin_f64(key: &str, observed: f64, expected: f64, tolerance: f64) {
    println!("TRIFAMILY {key}={observed:.6e}");
    if emitting() {
        return;
    }
    assert!(
        (observed - expected).abs() <= tolerance,
        "{key} is {observed:e}, pinned at {expected:e} +/- {tolerance:e}; \
         re-measure with {EMIT_ENV}=1"
    );
}

fn waveform<'a>(result: &'a TransientResult, name: &str) -> &'a [f64] {
    let index = result
        .node_names
        .iter()
        .position(|node| node.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("no analog node {name} in {:?}", result.node_names));
    result.voltages[index].as_slice()
}

/// The first recorded value at or after `time`.
fn value_at(result: &TransientResult, name: &str, time: f64) -> f64 {
    let values = waveform(result, name);
    result
        .time
        .iter()
        .zip(values)
        .find(|(sample, _)| **sample >= time)
        .map(|(_, value)| *value)
        .unwrap_or_else(|| panic!("{name} has no sample at or after {time:e}"))
}

fn trace_points(result: &TransientResult, name: &str) -> Vec<(f64, DigitalState)> {
    result
        .digital_traces
        .iter()
        .find(|trace| trace.node_name.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| {
            panic!(
                "no digital trace {name} in {:?}",
                result
                    .digital_traces
                    .iter()
                    .map(|trace| trace.node_name.as_str())
                    .collect::<Vec<_>>()
            )
        })
        .points
        .iter()
        .map(|point| (point.time, point.value.state))
        .collect()
}

/// Times at which a trace takes the value one, having not held it before.
fn rising_edges(result: &TransientResult, name: &str) -> Vec<f64> {
    let mut edges = Vec::new();
    let mut previous = None;
    for (time, state) in trace_points(result, name) {
        if state == DigitalState::One && previous != Some(DigitalState::One) && time > 0.0 {
            edges.push(time);
        }
        previous = Some(state);
    }
    edges
}

/// Assert that consecutive rising edges of `name` are `period` apart.
fn assert_period(result: &TransientResult, name: &str, period: f64) {
    let edges = rising_edges(result, name);
    assert!(
        edges.len() >= 3,
        "{name} needs at least three rises to show a period, got {edges:?}"
    );
    for pair in edges.windows(2) {
        let gap = pair[1] - pair[0];
        assert!(
            (gap - period).abs() < 1e-12,
            "{name} rises {gap:e} apart, expected {period:e}; edges {edges:?}"
        );
    }
}

const CLOCK_MODULE: &str =
    "module dclk(q);\n output q; reg q;\n initial q=0;\n always #5 q=~q;\nendmodule\n";
const DIVIDER_MODULE: &str = "module ddiv(clk,q);\n input clk; wire clk; output q; reg q;\n initial q=0; always @(posedge clk) q<=~q;\nendmodule\n";

/// The clock and divider `.va` files both decks E..G share.
fn digital_pair() -> (ModelFile, ModelFile) {
    (ModelFile::new(CLOCK_MODULE), ModelFile::new(DIVIDER_MODULE))
}

fn run(deck: &str, tstop: f64, step: f64) -> TransientResult {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = Engine::default()
        .run_tran(&netlist, tstop, step)
        .unwrap_or_else(|error| panic!("{error}\n--- deck ---\n{deck}"));
    digital_trace_invariants::assert_one_digital_value_per_instant(&result, deck);
    result
}

//=============================================================================
// Deck E: a bare HDL event net with an RC load on the output
//=============================================================================

#[test]
fn deck_e_bare_hdl_event_net_divides_the_clock_and_drives_an_rc() {
    let (clock, divider) = digital_pair();
    let result = run(
        &format!(
            "* bare HDL event net into an analog RC\n\
             Xclock clk dclk\n\
             Xdiv clk qdiv ddiv\n\
             R1 qdiv out 1k\n\
             C1 out 0 10p\n\
             .va \"{}\" dclk\n\
             .va \"{}\" ddiv\n\
             .end\n",
            clock.path(),
            divider.path()
        ),
        100e-9,
        0.5e-9,
    );

    // The clock toggles every 5 ns, so it rises every 10 ns; the divider
    // toggles on each of those rises, so it rises every 20 ns.
    assert_period(&result, "clk", 10e-9);
    assert_period(&result, "qdiv", 20e-9);
    let clock_edges = rising_edges(&result, "clk").len();
    let divider_edges = rising_edges(&result, "qdiv").len();
    assert!(
        divider_edges * 2 >= clock_edges - 1 && divider_edges * 2 <= clock_edges + 1,
        "the divider must rise half as often as the clock, got {divider_edges} of {clock_edges}"
    );

    // The analog node charges toward the driven level through R1 and C1, which
    // is a 10.2 ns time constant once the bridge's own 20 ohm source is in it.
    let start = rising_edges(&result, "qdiv")[0];
    let early = value_at(&result, "out", start + 4e-9);
    let late = value_at(&result, "out", start + 8e-9);
    let level = value_at(&result, "qdiv", start + 8e-9);
    assert!(
        early > 0.1 && late > early && late < level,
        "out must climb toward the driven level {level}, got {early} then {late}"
    );
    let tau = 4e-9 / ((level - early) / (level - late)).ln();
    assert!(
        (tau - 10.2e-9).abs() < 3e-9,
        "out must charge with the 10.2 ns RC time constant, fitted {tau:e} \
         from {early} and {late} toward {level}"
    );
    pin_f64("deck_e_out_early", early, DECK_E_OUT_EARLY, 1e-3);
    pin_f64("deck_e_out_late", late, DECK_E_OUT_LATE, 1e-3);
    // Use the authored clock, independent of the simulated edge times.
    // The divider drives alternating 3.3 V steps at 5, 15, ... 95 ns.
    let out = waveform(&result, "out");
    assert_eq!(result.time.len(), out.len());
    for (&t, &v) in result.time.iter().zip(out) {
        let mut exact = 0.0;
        for i in 0..10 {
            let edge = f64::from(5 + 10 * i) / 1e9;
            if edge >= t {
                break;
            }
            let step = if i % 2 == 0 { 3.3 } else { -3.3 };
            exact -= step * ((edge - t) / 10.2e-9).exp_m1();
        }
        assert!(
            (v - exact).abs() < 2e-4,
            "OUT at {t:e} s: {v} V vs {exact} V"
        );
    }
    pin_fingerprint("deck_e", fingerprint(&result), DECK_E_FINGERPRINT);
}

/// Deck E's fingerprint, re-derived in fresh processes.
///
/// The deck's whole timeline comes from two HDL modules' own schedules, so an
/// iteration order or a cache entry that reached the answer would move the
/// accepted grid rather than any one sampled voltage — which is what a
/// tolerance pin on two samples cannot see and this can.
///
/// Eight children, the count the audit's own determinism probe used. Measured
/// at 0.6 s for four on this deck, so eight is a second of the suite's run.
#[test]
fn deck_e_hashes_are_identical_across_processes() {
    assert_fingerprints_survive_new_processes(
        "deck_e",
        &["tri_family_events::deck_e_bare_hdl_event_net_divides_the_clock_and_drives_an_rc"],
        8,
        &DECK_E_FINGERPRINT.records("deck_e"),
    );
}

/// Deck E's `clk` is digital-only, and the analog namespace says so.
///
/// Two discrete endpoints meet on `clk` — the clock module's output and the
/// divider's input — and no analog element touches it, so the only thing the
/// analog solver holds for it is the placeholder row every assembly closes
/// with `v = 0` to restore rank. Publishing that row as `V(clk)` published
/// 0 V for a net that was toggling, which is what this pins shut: the NAME
/// stays in the MNA namespace, because the digital trace is named through it
/// and every consumer is aligned by index, and the voltage column is empty.
///
/// `qdiv` is the control. It is the same kind of discrete output, and `R1`
/// makes it physical, so it keeps its voltage and its trace both — the hybrid
/// ngspice publishes on both sides.
#[test]
fn deck_e_digital_only_net_carries_no_analog_channel() {
    let (clock, divider) = digital_pair();
    let result = run(
        &format!(
            "* bare HDL event net into an analog RC\n\
             Xclock clk dclk\n\
             Xdiv clk qdiv ddiv\n\
             R1 qdiv out 1k\n\
             C1 out 0 10p\n\
             .va \"{}\" dclk\n\
             .va \"{}\" ddiv\n\
             .end\n",
            clock.path(),
            divider.path()
        ),
        40e-9,
        0.5e-9,
    );

    assert!(
        result
            .node_names
            .iter()
            .any(|name| name.eq_ignore_ascii_case("clk")),
        "the digital-only net keeps its name in the MNA namespace, got {:?}",
        result.node_names
    );
    assert!(
        waveform(&result, "clk").is_empty(),
        "clk has no voltage to publish, got {} samples",
        waveform(&result, "clk").len()
    );
    assert!(
        !trace_points(&result, "clk").is_empty(),
        "clk must still reach the result as logic"
    );
    assert!(
        result.event_only_node_kind("clk").is_some(),
        "the result-side test must recognise clk"
    );

    assert!(
        !waveform(&result, "qdiv").is_empty(),
        "qdiv is loaded by R1, so it keeps its analog channel"
    );
    assert!(
        !trace_points(&result, "qdiv").is_empty(),
        "qdiv keeps its digital trace as well"
    );
    assert!(
        result.event_only_node_kind("qdiv").is_none(),
        "a loaded discrete output is not event-only"
    );
}

/// An authored `V()` of a digital-only net is refused before the run starts,
/// and a wildcard over the same namespace is not.
///
/// The card asserted something about a net the analog solver does not
/// resolve, so the only answer available was the placeholder zero. Refusing
/// names the carrier that does exist. A wildcard asserts nothing about any one
/// net, so it skips the same net in silence.
#[test]
fn deck_e_authored_voltage_of_a_digital_only_net_is_refused() {
    let (clock, divider) = digital_pair();
    let deck = |card: &str| {
        format!(
            "* an authored probe over a bare HDL event net\n\
             Xclock clk dclk\n\
             Xdiv clk qdiv ddiv\n\
             R1 qdiv out 1k\n\
             C1 out 0 10p\n\
             {card}\n\
             .va \"{}\" dclk\n\
             .va \"{}\" ddiv\n\
             .end\n",
            clock.path(),
            divider.path()
        )
    };

    let netlist = Netlist::parse(&deck(".print tran v(clk)")).expect("deck parses");
    let error = Engine::default()
        .run_tran(&netlist, 40e-9, 0.5e-9)
        .expect_err("an authored V() of a digital-only net must be refused");
    // The card, the operand, and one sentence. Compared case-insensitively
    // because the sentence names the net as the circuit spells it, and the
    // parser's namespace is upper-case.
    let rendered = error.to_string().to_ascii_uppercase();
    for expected in [
        "OUTPUT OPERAND 0 'V(CLK)'",
        "AT LINE 6",
        "AN EVENT-ONLY NET: IT CARRIES EVENT VALUES, NOT A VOLTAGE",
        "(D(CLK); DIGITAL_EVENTS('CLK'))",
    ] {
        assert!(
            rendered.contains(expected),
            "the refusal must mention {expected:?}, got: {rendered}"
        );
    }

    let netlist = Netlist::parse(&deck(".save all")).expect("wildcard deck parses");
    let wildcard = Engine::default()
        .run_tran(&netlist, 40e-9, 0.5e-9)
        .expect("a wildcard skips a digital-only net instead of refusing");
    assert!(
        waveform(&wildcard, "clk").is_empty(),
        "the wildcard must not manufacture a voltage for clk"
    );
    assert!(
        !trace_points(&wildcard, "clk").is_empty(),
        "the wildcard still retains the logic the net does carry"
    );
}

//=============================================================================
// Deck E2: HDL clock, XSPICE inverter, HDL divider on shared event nets
//=============================================================================

#[test]
fn deck_e2_hdl_clock_through_an_xspice_inverter_still_divides() {
    let (clock, divider) = digital_pair();
    let result = run(
        &format!(
            "* HDL clock -> XSPICE inverter -> HDL divider\n\
             Xclock clk dclk\n\
             Ainv clk clkb inverter\n\
             .model inverter d_inverter(rise_delay=0.1n fall_delay=0.1n)\n\
             Xdiv clkb qdiv ddiv\n\
             R1 qdiv out 1k\n\
             C1 out 0 10p\n\
             .va \"{}\" dclk\n\
             .va \"{}\" ddiv\n\
             .end\n",
            clock.path(),
            divider.path()
        ),
        100e-9,
        0.5e-9,
    );

    assert_period(&result, "clk", 10e-9);
    assert_period(&result, "clkb", 10e-9);
    assert_period(&result, "qdiv", 20e-9);

    // The inverter's own delay is the only thing between the two event nets.
    let clock_edges = rising_edges(&result, "clk");
    let inverted = rising_edges(&result, "clkb");
    assert!(
        !inverted.is_empty(),
        "the XSPICE inverter published no rises"
    );
    for edge in &inverted {
        let nearest = clock_edges
            .iter()
            .map(|clock_edge| (edge - clock_edge - 5.1e-9).abs())
            .fold(f64::INFINITY, f64::min);
        assert!(
            nearest < 1e-12,
            "clkb must rise 0.1 ns after a clock fall, got {edge:e} against {clock_edges:?}"
        );
    }
}

//=============================================================================
// Deck E3: an HDL clock into an XSPICE flop with HDL data
//=============================================================================

#[test]
fn deck_e3_xspice_flop_follows_the_hdl_divider_through_its_clock_delay() {
    let (clock, divider) = digital_pair();
    let result = run(
        &format!(
            "* HDL clock and HDL data into an XSPICE d_dff\n\
             Xclock clk dclk\n\
             Xdiv clk qdiv ddiv\n\
             Aff qdiv clk d_low d_low q qn dff\n\
             .model dff d_dff(clk_delay=0.1n)\n\
             vlow lowa 0 0\n\
             Aad [lowa] [d_low] adc\n\
             .model adc adc_bridge(in_low=1.6 in_high=1.7)\n\
             Ada [q] [qa] dac\n\
             .model dac dac_bridge(out_low=0 out_high=3.3)\n\
             rq qa 0 10k\n\
             .va \"{}\" dclk\n\
             .va \"{}\" ddiv\n\
             .end\n",
            clock.path(),
            divider.path()
        ),
        100e-9,
        0.5e-9,
    );

    assert_period(&result, "qdiv", 20e-9);
    // The flop republishes the divider, so its own output divides too.
    assert_period(&result, "q", 20e-9);

    // Every flop transition is one of the HDL clock's own rises plus the
    // model's 0.1 ns clk_delay, and nothing else.
    let transitions: Vec<f64> = trace_points(&result, "q")
        .into_iter()
        .map(|(time, _)| time)
        .filter(|time| *time > 0.0)
        .collect();
    assert!(
        !transitions.is_empty(),
        "the flop published nothing after its initial value"
    );
    let clock_edges = rising_edges(&result, "clk");
    let offsets: Vec<f64> = transitions
        .iter()
        .map(|time| {
            clock_edges
                .iter()
                .map(|edge| time - edge)
                .filter(|delay| *delay >= 0.0)
                .fold(f64::INFINITY, f64::min)
        })
        .collect();
    for (time, offset) in transitions.iter().zip(&offsets) {
        assert!(
            (offset - DECK_E3_FLOP_DELAY).abs() < 1e-12,
            "flop transition {time:e} sits {offset:e} behind its HDL clock rise, not the \
             0.1 ns clk_delay composed with the model's output delay ({DECK_E3_FLOP_DELAY:e}); \
             clock rises at {clock_edges:?}"
        );
    }
    // The flop captures the value the divider held before the rise, so its
    // first transition is the second clock rise, not the first.
    assert!(
        transitions[0] > clock_edges[1],
        "the flop must publish the pre-edge value of the divider, first transition \
         {:e} against clock rises {clock_edges:?}",
        transitions[0]
    );
    pin_f64(
        "deck_e3_first_edge",
        transitions[0],
        DECK_E3_FIRST_EDGE,
        1e-12,
    );

    // The D/A bridge behind the flop follows it onto the analog node.
    let high = rising_edges(&result, "q")[0];
    assert!(
        value_at(&result, "qa", high + 1e-9) > 3.0,
        "the flop's analog image must follow it high"
    );
}

//=============================================================================
// A released XSPICE tristate on a net an HDL module reads
//=============================================================================

/// A `d_tristate` whose enable is low publishes its data level at high
/// impedance (`1z`), and the HDL module reading the net sees `z`: IEEE 1364
/// has no driven level at high impedance, and `1z` maps to what a disabled
/// `bufif1` drives. Icarus Verilog 13.0 reads that `bufif1` as `z`
/// (`io === 1'bz`). ngspice-46's `d_cosim` with Icarus is no oracle here: it
/// hands Icarus the level alone, so its module reads the released output as
/// `1`. While the enable is high the tristate drives `1s`, which reads `1`.
#[test]
fn an_hdl_module_reads_a_released_xspice_tristate_as_high_impedance() {
    let reader = ModelFile::new(
        "module rdz(io, isz);\n input io; wire io; output isz; wire isz;\n assign isz = (io === 1'bz);\nendmodule\n",
    );
    let result = run(
        &format!(
            "* a released XSPICE tristate read by an HDL module\n\
             .model up d_pullup\n\
             .model tri1 d_tristate\n\
             .model enable adc_bridge(in_low=0.5 in_high=0.5)\n\
             ven ven 0 pulse(0 1 4n 1p 1p 4n 100n)\n\
             aen [ven] [en] enable\n\
             aup din up\n\
             atri din en io tri1\n\
             Xrd io isz rdz\n\
             .va \"{}\" rdz\n\
             .end\n",
            reader.path()
        ),
        14e-9,
        0.1e-9,
    );
    let points = trace_points(&result, "isz");
    let at = |time: f64| {
        points
            .iter()
            .take_while(|(when, _)| *when <= time)
            .last()
            .map(|(_, state)| *state)
            .unwrap_or_else(|| panic!("isz has no value at {time:e}: {points:?}"))
    };
    assert_eq!(at(2e-9), DigitalState::One, "released: {points:?}");
    assert_eq!(at(7.5e-9), DigitalState::Zero, "enabled: {points:?}");
    assert_eq!(at(13e-9), DigitalState::One, "released again: {points:?}");
}

//=============================================================================
// Deck G: pure digital, with no analog node in the deck at all
//=============================================================================

#[test]
fn deck_g_pure_hdl_deck_runs_with_no_analog_node() {
    let (clock, divider) = digital_pair();
    let result = run(
        &format!(
            "* two HDL modules and nothing else\n\
             Xclock clk dclk\n\
             Xdiv clk qdiv ddiv\n\
             .va \"{}\" dclk\n\
             .va \"{}\" ddiv\n\
             .end\n",
            clock.path(),
            divider.path()
        ),
        100e-9,
        0.5e-9,
    );
    assert!(
        !result.time.is_empty(),
        "a deck with no analog device still has a time axis"
    );
    assert_period(&result, "clk", 10e-9);
    assert_period(&result, "qdiv", 20e-9);
}

//=============================================================================
// The D/A boundary, with and without a load
//=============================================================================

const TIMER_MODULE: &str =
    "module t4(q);\n output q; reg q;\n initial begin q=0; #4 q=1; end\nendmodule\n";

fn timer_deck(load: &str) -> (ModelFile, String) {
    let model = ModelFile::new(TIMER_MODULE);
    let deck = format!(
        "* a discrete output on a deck node\nX1 q t4\n.va \"{}\" t4\n{load}.end\n",
        model.path()
    );
    (model, deck)
}

#[test]
fn a_loaded_discrete_output_reaches_the_supply_level() {
    for (label, load) in [
        ("10k", "rq q 0 10k\n"),
        ("1G", "rq q 0 1G\n"),
        ("1p", "cq q 0 1p\n"),
    ] {
        let (_model, deck) = timer_deck(load);
        let result = run(&deck, 6e-9, 0.05e-9);
        let before = value_at(&result, "q", 1e-9);
        let after = value_at(&result, "q", 5e-9);
        assert!(
            before.abs() < 0.05,
            "{label}: the output is low before 4 ns, got {before}"
        );
        assert!(
            (after - 3.3).abs() < 0.02,
            "{label}: a driven output must read the 3.3 V supply level, got {after}"
        );
    }
}

#[test]
fn an_unloaded_discrete_output_reaches_the_supply_level() {
    let (_model, deck) = timer_deck("");
    let result = run(&deck, 6e-9, 0.05e-9);
    let after = value_at(&result, "q", 5e-9);
    assert!(
        (after - 3.3).abs() < 0.02,
        "a driven output must read 3.3 V whether or not the deck loads it, got {after}"
    );
}

//=============================================================================
// The earlier audit's six expectations, in their original unloaded form
//=============================================================================

#[test]
fn unloaded_scheduled_digital_read_uses_analog_value_at_its_own_time() {
    let model = ModelFile::new(
        "module sample_at_ten(p,q);\n input p; electrical p;\n output q; reg q;\n \
         initial begin q=0; #10 q=(V(p)>0.999); end\n analog I(p)<+0;\nendmodule\n",
    );
    let result = run(
        &format!(
            "* sample a known ramp at 10 ns\nV1 p 0 PWL(0 0 20n 2)\nX1 p q sample_at_ten\n\
             .va \"{}\" sample_at_ten\n.end\n",
            model.path()
        ),
        12e-9,
        0.2e-9,
    );
    let q = *waveform(&result, "q").last().unwrap();
    assert!(
        q > 3.0,
        "V(p) is 1 V at 10 ns, so the sampled comparison is true; final q={q}"
    );
}

#[test]
fn unloaded_digital_variable_drives_analog_equation() {
    let model = ModelFile::new(
        "module digital_to_analog(out);\n output out; electrical out;\n reg state;\n \
         initial begin state=0; #1 state=1; end\n analog V(out)<+state;\nendmodule\n",
    );
    let result = run(
        &format!(
            "* a discrete variable inside an analog contribution\nX1 out digital_to_analog\n\
             .va \"{}\" digital_to_analog\n.end\n",
            model.path()
        ),
        3e-9,
        0.2e-9,
    );
    let out = *waveform(&result, "out").last().unwrap();
    assert!(
        (out - 1.0).abs() < 1e-9,
        "state=1 must contribute 1 V, got {out}"
    );
}

#[test]
fn unloaded_mixed_instance_parameters_are_executable() {
    let model = ModelFile::new(
        "module param_device(p);\n inout p; electrical p;\n \
         parameter real resistance=1000;\n reg state; initial state=0;\n \
         analog I(p)<+V(p)/resistance;\nendmodule\n",
    );
    let result = run(
        &format!(
            "* an instance parameter on a module with a discrete half\nV1 p 0 1\n\
             X1 p param_device resistance=2000\n.va \"{}\" param_device\n.end\n",
            model.path()
        ),
        2e-9,
        0.2e-9,
    );
    // 1 V across a 2 kohm authored conductance is 0.5 mA out of the source.
    let branch = result
        .branch_names
        .iter()
        .position(|name| name.to_ascii_uppercase().contains("V1"))
        .unwrap_or_else(|| panic!("no V1 branch in {:?}", result.branch_names));
    let current = *result.branch_currents[branch]
        .last()
        .expect("the source branch has a waveform");
    assert!(
        (current.abs() - 0.5e-3).abs() < 1e-9,
        "the overridden 2 kohm must reach the analog half, source current {current:e}"
    );
}

#[test]
fn unloaded_high_impedance_output_releases_the_analog_net() {
    let model = ModelFile::new(
        "module released_output(p,q);\n input p; electrical p;\n output q; reg q;\n \
         initial q=1'bz;\n analog I(p)<+0;\nendmodule\n",
    );
    let result = run(
        &format!(
            "* pull up a released output\nV1 p 0 3.3\nRpull p q 1000\nX1 p q released_output\n\
             .va \"{}\" released_output\n.end\n",
            model.path()
        ),
        2e-9,
        0.2e-9,
    );
    let q = *waveform(&result, "q").last().unwrap();
    assert!(
        (q - 3.3).abs() < 1e-6,
        "a released output with a 1 kohm pull-up must reach 3.3 V, got {q}"
    );
}

#[test]
fn unloaded_crossing_does_not_execute_an_unrelated_future_timer_early() {
    let model = ModelFile::new(
        "module future_timer(p,clk,q);\n input p; electrical p;\n input clk; wire clk;\n \
         output q; reg q;\n reg seen;\n initial begin q=0; #4 q=1; end\n initial seen=0;\n \
         always @(posedge clk) seen=1;\n analog I(p)<+0;\nendmodule\n",
    );
    let result = run(
        &format!(
            "* a clock crossing must not pull an unrelated timer forward\nV1 p 0 1\n\
             Vclk clk 0 PWL(0 0 3.5n 0 3.6n 3.3 6n 3.3)\nX1 p clk q future_timer\n\
             .va \"{}\" future_timer\n.end\n",
            model.path()
        ),
        5e-9,
        0.05e-9,
    );
    let early: Vec<(f64, f64)> = result
        .time
        .iter()
        .zip(waveform(&result, "q"))
        .filter(|(time, value)| **time < 4e-9 - 1e-18 && **value > 3.0)
        .map(|(time, value)| (*time, *value))
        .collect();
    assert!(
        early.is_empty(),
        "an unrelated #4 timer must not drive the circuit before 4 ns, got {:?}",
        early.iter().take(4).collect::<Vec<_>>()
    );
}

#[test]
fn unloaded_connect_rules_survive_a_verilog_include_wrapper() {
    let mut source = String::from(
        "module rules_device(p,clk,q);\n input p; electrical p;\n input clk; wire clk;\n \
         output q; wire q;\n assign q=clk;\n analog I(p)<+0;\nendmodule\n",
    );
    for (_, module) in rspice_veriloga::connect::library::BUILTIN_CONNECT_MODULES {
        source.push_str(module);
    }
    source.push_str(
        "\nconnectrules supply_rules;\nconnect a2d #(.vsup(1.0));\nconnect d2a #(.vsup(1.0));\nendconnectrules\n",
    );
    let direct = ModelFile::new(&source);
    let wrapper = ModelFile::new(&format!("`include \"{}\"\n", direct.path()));
    let final_q = |model: &ModelFile| {
        let result = run(
            &format!(
                "* the selected connect rules must survive an include\nV1 p 0 1\nVclk clk 0 1\n\
                 X1 p clk q rules_device\n.va \"{}\" rules_device\n.end\n",
                model.path()
            ),
            2e-9,
            0.2e-9,
        );
        *waveform(&result, "q").last().unwrap()
    };
    let direct_q = final_q(&direct);
    let wrapped_q = final_q(&wrapper);
    assert!(
        (direct_q - 1.0).abs() < 1e-9,
        "the selected rules convert at 1 V, got {direct_q}"
    );
    assert!(
        (wrapped_q - direct_q).abs() < 1e-9,
        "an include wrapper must not discard the selected connect rules; \
         direct {direct_q}, wrapped {wrapped_q}"
    );
}

//=============================================================================
// A converter the coupled run roots, dated at its crossings
//=============================================================================

/// A register that follows each rising edge of its clock by two ticks.
const EDGE_FOLLOWER: &str = "`timescale 1ns/1ps\n\
module follower(clk, q); input clk; wire clk; output q; reg q;\n\
initial q = 1'b0;\n\
always @(posedge clk) q <= #2 ~q;\n\
endmodule\n";

/// The sigma-delta modulator's clock path: a 2 ns ramp through a
/// single-threshold `adc_bridge` whose output a module reads. The coupled run
/// roots the converter and lands up to 64 ulps past each crossing
/// (`root_landing`), where the input reads past the threshold; the root's
/// crossing decides there, so every edge the converter publishes is
/// its crossing plus its 1 ns delay, landed in one point, and the module's
/// `#2` after each rising edge falls on the tick image.
#[test]
fn a_converter_read_by_a_module_dates_every_edge_at_its_crossing() {
    let periods = 100;
    let result = run_clock_through_a_converter(1.0, periods);
    let ns = 1e-9;
    let mut previous = None;
    let mut edges = Vec::new();
    for (time, state) in trace_points(&result, "dclk") {
        if time > 0.0 && previous.is_some_and(|previous| previous != state) {
            edges.push((time, state));
        }
        previous = Some(state);
    }
    assert_eq!(edges.len(), 2 * periods, "{edges:?}");
    let mut late = Vec::new();
    for (index, &(time, state)) in edges.iter().enumerate() {
        let period = (index / 2) as f64 * 200.0;
        // The ramp crosses 0.5 V 1 ns into each 2 ns edge; the bridge adds 1 ns.
        let exact = match state {
            DigitalState::One => (100.0 + period + 2.0) * ns,
            _ => (100.0 + period + 102.0) * ns,
        };
        if (time - exact).abs() > 64.0 * f64::EPSILON * exact {
            late.push((time, time - exact));
        }
        assert!(
            result.time.binary_search_by(|t| t.total_cmp(&time)).is_ok(),
            "the edge at {time:.17e} s is an accepted point"
        );
    }
    assert!(
        late.is_empty(),
        "{} of {} converter edges are not at their crossing plus 1 ns: {late:?}",
        late.len(),
        edges.len()
    );
    let followed = rising_edges(&result, "q")
        .into_iter()
        .chain(
            trace_points(&result, "q")
                .windows(2)
                .filter(|pair| pair[0].1 == DigitalState::One && pair[1].1 == DigitalState::Zero)
                .map(|pair| pair[1].0),
        )
        .collect::<Vec<_>>();
    assert_eq!(followed.len(), periods, "{followed:?}");
    for time in followed {
        let picoseconds = (time * 1e12).round();
        assert_eq!(
            time,
            picoseconds / 1e12,
            "the register moves on a tick image, 2 ns after a rising clock edge"
        );
        assert_eq!(
            (picoseconds as u64 - 104_000) % 200_000,
            0,
            "the register moves 2 ns after a rising clock edge: {time:.17e} s"
        );
    }
}

/// The sigma-delta modulator's clock path, `periods` periods of a 2 ns ramp
/// to `amplitude` through a single-threshold `adc_bridge` a module reads.
fn run_clock_through_a_converter(amplitude: f64, periods: usize) -> TransientResult {
    let follower = ModelFile::new(EDGE_FOLLOWER);
    run(
        &format!(
            "* converter edges dated at their crossings\n\
             vclk aclk 0 dc 0 pulse(0 {amplitude:?} 0.1u 2n 2n 98n 200n)\n\
             abridge [aclk] [dclk] adc_buff\n\
             .model adc_buff adc_bridge(in_low=0.5 in_high=0.5)\n\
             Xf dclk q follower\n\
             .va \"{}\" follower\n\
             .end\n",
            follower.path()
        ),
        0.1e-6 + periods as f64 * 200e-9,
        0.1e-6,
    )
}

/// The converter's landings do not hinge on the last bits of its input. A
/// clock one ulp taller or shorter moves every crossing by about an ulp, and
/// each landing reads the threshold a rounding to one side or the other of
/// where it read it before. The crossing the root located decides the landing
/// either way, so the run lands the same edges on the same steps.
#[test]
fn a_converter_read_by_a_module_lands_alike_under_a_one_ulp_nudge() {
    let periods = 100;
    let base = run_clock_through_a_converter(1.0, periods);
    for (what, amplitude) in [
        ("clock amplitude up", 1.0f64.next_up()),
        ("clock amplitude down", 1.0f64.next_down()),
    ] {
        let nudged = run_clock_through_a_converter(amplitude, periods);
        assert_grid_survives_a_nudge(
            &format!("the converter's clock path, {what}"),
            &base.time,
            &nudged.time,
        );
        assert_eq!(
            trace_points(&nudged, "dclk").len(),
            trace_points(&base, "dclk").len(),
            "{what}: the converter published a different number of values"
        );
    }
}

/// The follower, with a copy of the clock it reads on an output of its own,
/// so a converter the build inserted on its input can be traced.
const COPYING_FOLLOWER: &str = "`timescale 1ns/1ps\n\
module follower(clk, q, ck); input clk; wire clk; output q; reg q; output ck; wire ck;\n\
assign ck = clk;\n\
initial q = 1'b0;\n\
always @(posedge clk) q <= #2 ~q;\n\
endmodule\n";

/// Connect rules that read the clock as the sigma-delta modulator's
/// `adc_bridge` does: one threshold at 0.5 V, 1 ns each way.
const SINGLE_THRESHOLD_RULES: &str = "connectrules deck;\n\
connect a2d #(.vsup(1.0), .vthi(0.5), .vtlo(0.5), .tdrise(1n), .tdfall(1n));\n\
connect d2a #(.vsup(1.0), .trise(100p), .tfall(100p));\n\
endconnectrules\n";

/// The shipped 1 V rules' A/D: a band from 0.3 V to 0.7 V that times out
/// to X after 1 ns, and no delay.
const BAND_RULES: &str = "connectrules deck;\n\
connect a2d #(.vsup(1.0), .ftlo(0.3), .fthi(0.7), .txdel(1n));\n\
connect d2a #(.vsup(1.0), .trise(100p), .tfall(100p));\n\
endconnectrules\n";

/// The sigma-delta modulator's clock path with the module reading the analog
/// clock itself, through the connect converter `rules` select.
fn run_clock_through_a_connect_converter(
    rules: &str,
    amplitude: f64,
    periods: usize,
) -> TransientResult {
    let mut source = String::from(COPYING_FOLLOWER);
    for (_, module) in rspice_veriloga::connect::library::BUILTIN_CONNECT_MODULES {
        source.push_str(module);
    }
    source.push_str(rules);
    let design = ModelFile::new(&source);
    run(
        &format!(
            "* connect converter edges dated at their crossings\n\
             vclk aclk 0 dc 0 pulse(0 {amplitude:?} 0.1u 2n 2n 98n 200n)\n\
             .hdl \"{}\" module=follower\n\
             .options connectrules=deck\n\
             Xf aclk q ck follower\n\
             .end\n",
            design.path()
        ),
        0.1e-6 + periods as f64 * 200e-9,
        0.1e-6,
    )
}

/// The edges of the clock copy `ck`, after time zero.
fn clock_copy_edges(result: &TransientResult) -> Vec<(f64, DigitalState)> {
    let mut previous = None;
    let mut edges = Vec::new();
    for (time, state) in trace_points(result, "ck") {
        if time > 0.0 && previous.is_some_and(|previous| previous != state) {
            edges.push((time, state));
        }
        previous = Some(state);
    }
    edges
}

/// The same clock path through the connect converter the build inserts on
/// the module's own input. The root lands up to 64 ulps past each crossing
/// (`root_landing`), where the input reads past the threshold, so the
/// converter decides by the crossing there, as
/// `adc_bridge` does: every edge is its crossing plus 1 ns, landed in one
/// point, and the module's `#2` after each rising edge falls on the tick
/// image. Decided by the landed sample, 7 of these 200 edges came a solver
/// floor (1.0e-18 s) late, and on the modulator's own deck 1,345 of 19,999.
#[test]
fn a_connect_converter_on_a_module_input_dates_every_edge_at_its_crossing() {
    let periods = 100;
    let result = run_clock_through_a_connect_converter(SINGLE_THRESHOLD_RULES, 1.0, periods);
    let ns = 1e-9;
    let edges = clock_copy_edges(&result);
    assert_eq!(edges.len(), 2 * periods, "{edges:?}");
    let mut late = Vec::new();
    for (index, &(time, state)) in edges.iter().enumerate() {
        let period = (index / 2) as f64 * 200.0;
        let exact = match state {
            DigitalState::One => (100.0 + period + 2.0) * ns,
            _ => (100.0 + period + 102.0) * ns,
        };
        if (time - exact).abs() > 64.0 * f64::EPSILON * exact {
            late.push((time, time - exact));
        }
        assert!(
            result.time.binary_search_by(|t| t.total_cmp(&time)).is_ok(),
            "the edge at {time:.17e} s is an accepted point"
        );
    }
    assert!(
        late.is_empty(),
        "{} of {} converter edges are not at their crossing plus 1 ns: {late:?}",
        late.len(),
        edges.len()
    );
    for time in rising_edges(&result, "q") {
        let picoseconds = (time * 1e12).round();
        assert_eq!(
            time,
            picoseconds / 1e12,
            "the register moves on a tick image, 2 ns after a rising clock edge"
        );
        assert_eq!(
            (picoseconds as u64 - 104_000) % 400_000,
            0,
            "the register rises 2 ns after every other rising clock edge: {time:.17e} s"
        );
    }
}

/// The connect converter's landings do not hinge on the last bits of its
/// input either: a clock one ulp taller or shorter lands the same edges on
/// the same steps.
#[test]
fn a_connect_converter_on_a_module_input_lands_alike_under_a_one_ulp_nudge() {
    let periods = 100;
    let base = run_clock_through_a_connect_converter(SINGLE_THRESHOLD_RULES, 1.0, periods);
    for (what, amplitude) in [
        ("clock amplitude up", 1.0f64.next_up()),
        ("clock amplitude down", 1.0f64.next_down()),
    ] {
        let nudged =
            run_clock_through_a_connect_converter(SINGLE_THRESHOLD_RULES, amplitude, periods);
        assert_grid_survives_a_nudge(
            &format!("the connect converter's clock path, {what}"),
            &base.time,
            &nudged.time,
        );
        let (base_edges, nudged_edges) = (clock_copy_edges(&base), clock_copy_edges(&nudged));
        assert_eq!(
            nudged_edges.len(),
            base_edges.len(),
            "{what}: the converter published a different number of edges"
        );
        for (&(time, state), &(at, expected)) in nudged_edges.iter().zip(&base_edges) {
            assert!(
                state == expected && (time - at).abs() <= 64.0 * f64::EPSILON * at,
                "{what}: an edge moved from {at:.17e} s ({expected:?}) to {time:.17e} s ({state:?})"
            );
        }
    }
}

/// A connect converter with a timed band: the clock passes 0.3 V to 0.7 V
/// in 0.8 ns, inside the 1 ns timeout, so it publishes no X, and each level
/// at the crossing that leaves the band, with no delay: 1.4 ns into the
/// rising ramp at 0.7 V and 1.4 ns into the falling one at 0.3 V.
#[test]
fn a_connect_converter_with_a_timed_band_dates_each_level_at_the_band_exit() {
    let periods = 20;
    let result = run_clock_through_a_connect_converter(BAND_RULES, 1.0, periods);
    let ns = 1e-9;
    let edges = clock_copy_edges(&result);
    let expected: Vec<(f64, DigitalState)> = (0..periods)
        .flat_map(|period| {
            let start = 100.0 + 200.0 * period as f64;
            [
                (start + 1.4, DigitalState::One),
                (start + 101.4, DigitalState::Zero),
            ]
        })
        .collect();
    assert_eq!(
        edges.iter().map(|edge| edge.1).collect::<Vec<_>>(),
        expected.iter().map(|edge| edge.1).collect::<Vec<_>>(),
        "the clock never times out in the band: {edges:?}"
    );
    for (&(time, _), &(at, _)) in edges.iter().zip(&expected) {
        let exact = at * ns;
        assert!(
            (time - exact).abs() <= 64.0 * f64::EPSILON * exact,
            "a converter edge at {time:.17e} s is not at its band exit, {exact:.17e} s"
        );
    }
}

/// The same clock through a converter with an unknown band, 0.4 V to 0.6 V,
/// on steps long enough to cross both edges at once. The root locates the
/// first edge crossed and the converter takes the state just past it there,
/// so every clock edge publishes X at its first edge and the new level at its
/// second, each at its crossing plus 1 ns, as ngspice's `adc_bridge` does.
#[test]
fn a_converter_crossing_its_unknown_band_publishes_x_at_the_first_edge() {
    let follower = ModelFile::new(EDGE_FOLLOWER);
    let periods = 20;
    let result = run(
        &format!(
            "* converter band edges dated at their crossings\n\
             vclk aclk 0 dc 0 pulse(0 1 0.1u 2n 2n 98n 200n)\n\
             abridge [aclk] [dclk] adc_band\n\
             .model adc_band adc_bridge(in_low=0.4 in_high=0.6)\n\
             Xf dclk q follower\n\
             .va \"{}\" follower\n\
             .end\n",
            follower.path()
        ),
        0.1e-6 + periods as f64 * 200e-9,
        0.1e-6,
    );
    let ns = 1e-9;
    let mut previous = None;
    let mut edges = Vec::new();
    for (time, state) in trace_points(&result, "dclk") {
        if time > 0.0 && previous.is_some_and(|previous| previous != state) {
            edges.push((time, state));
        }
        previous = Some(state);
    }
    let expected: Vec<(f64, DigitalState)> = (0..periods)
        .flat_map(|period| {
            let start = 100.0 + 200.0 * period as f64;
            [
                (start + 1.8, DigitalState::Unknown),
                (start + 2.2, DigitalState::One),
                (start + 101.8, DigitalState::Unknown),
                (start + 102.2, DigitalState::Zero),
            ]
        })
        .collect();
    assert_eq!(
        edges.iter().map(|edge| edge.1).collect::<Vec<_>>(),
        expected.iter().map(|edge| edge.1).collect::<Vec<_>>(),
        "every clock edge passes through X: {edges:?}"
    );
    for (&(time, _), &(at, _)) in edges.iter().zip(&expected) {
        let exact = at * ns;
        assert!(
            (time - exact).abs() <= 64.0 * f64::EPSILON * exact,
            "a converter edge at {time:.17e} s is not at its crossing plus 1 ns, {exact:.17e} s"
        );
    }
}

/// A sine through a single-threshold converter a module reads. Its crossings
/// of 0.5 V are curved. On the rising one the sine bends away from the
/// threshold, so it crosses before the step's chord says and the landing reads
/// past the threshold by more than rounding; on the falling one it bends
/// towards it, so it crosses after the chord and the landing reads short.
/// Either way the root refines from the landed sample until a landing reads
/// the crossing to within its window, so every edge is the sine's own
/// crossing plus 1 ns. Deciding by the chord's instant wherever the landing
/// read past the threshold dated every rising edge 30 ps late; deciding by
/// the sample alone left the falling ones a solver floor late.
#[test]
fn a_converter_on_a_curved_signal_dates_its_edges_at_the_signal_crossing() {
    let follower = ModelFile::new(EDGE_FOLLOWER);
    let periods = 10;
    let result = run(
        &format!(
            "* converter edges on a curved signal\n\
             vs ain 0 sin(0 1 1meg)\n\
             abridge [ain] [dclk] adc_buff\n\
             .model adc_buff adc_bridge(in_low=0.5 in_high=0.5)\n\
             Xf dclk q follower\n\
             .va \"{}\" follower\n\
             .end\n",
            follower.path()
        ),
        periods as f64 * 1e-6,
        10e-9,
    );
    let mut previous = None;
    let mut edges = Vec::new();
    for (time, state) in trace_points(&result, "dclk") {
        if time > 0.0 && previous.is_some_and(|previous| previous != state) {
            edges.push((time, state));
        }
        previous = Some(state);
    }
    assert_eq!(edges.len(), 2 * periods, "{edges:?}");
    let mut misdated = Vec::new();
    for (index, &(time, state)) in edges.iter().enumerate() {
        // sin(2π·1e6·t) = 0.5 at a twelfth and five twelfths of each period.
        let period = (index / 2) as f64;
        let exact = match state {
            DigitalState::One => (period + 1.0 / 12.0) * 1e-6 + 1e-9,
            _ => (period + 5.0 / 12.0) * 1e-6 + 1e-9,
        };
        // A refined root is within its window of the crossing, under 2e-19 s
        // on this run; the chord's error is 3e-11 s.
        if (time - exact).abs() > 1.0e-18 {
            misdated.push((state, time, time - exact));
        }
    }
    assert!(
        misdated.is_empty(),
        "{} of {} converter edges are not at the sine's crossing plus 1 ns: {misdated:?}",
        misdated.len(),
        edges.len()
    );
}
