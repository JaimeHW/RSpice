//! The multi-bit `adc` and `dac` code models end to end: a ramp sampled by
//! the converter on a clock and rebuilt by the D/A converter.

use rspice_core::engine::{Engine, TransientResult};
use rspice_core::netlist::Netlist;

fn run(deck: &str, tstop: f64, max_step: f64) -> TransientResult {
    let netlist = Netlist::parse(deck).expect("deck parses");
    Engine::default()
        .run_tran(&netlist, tstop, max_step)
        .expect("transient solves")
}

fn node_series<'a>(result: &'a TransientResult, node: &str) -> &'a [f64] {
    let index = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} missing from {:?}", result.node_names));
    &result.voltages[index]
}

/// `(time, level)` of every event on a digital node, `None` for unknown.
fn events(result: &TransientResult, node: &str) -> Vec<(f64, Option<bool>)> {
    result
        .digital_trace_named(node)
        .unwrap_or_else(|| panic!("digital trace {node} missing"))
        .iter()
        .map(|point| {
            let token = point.value.to_ngspice_token();
            let level = match token.chars().next() {
                Some('0') => Some(false),
                Some('1') => Some(true),
                _ => None,
            };
            (point.time, level)
        })
        .collect()
}

/// The level a digital node holds at `time` (after every event at or
/// before it).
fn level_at(trace: &[(f64, Option<bool>)], time: f64) -> Option<bool> {
    trace
        .iter()
        .take_while(|(at, _)| *at <= time)
        .last()
        .and_then(|(_, level)| *level)
}

fn word_at(traces: &[Vec<(f64, Option<bool>)>], time: f64) -> Option<i64> {
    traces
        .iter()
        .enumerate()
        .try_fold(0i64, |word, (bit, trace)| {
            level_at(trace, time).map(|on| word | (i64::from(on) << bit))
        })
}

fn value_at(result: &TransientResult, node: &str, time: f64) -> f64 {
    let values = node_series(result, node);
    let index = result
        .time
        .iter()
        .position(|at| *at >= time)
        .unwrap_or(result.time.len() - 1);
    values[index]
}

const BITS: [&str; 8] = ["b0", "b1", "b2", "b3", "b4", "b5", "b6", "b7"];

const STAIRCASE: &str = "\
* 8-bit ADC on a ramp into an 8-bit DAC
vin in 0 pwl(0 0.9765625m 256u 1.0009765625)
vcntl cntl 0 dc 1
aclk cntl clk osc
.model osc d_osc(cntl_array=[0 1] freq_array=[1e6 1e6] duty_cycle=0.5)
aadc in null null clk [b0 b1 b2 b3 b4 b5 b6 b7] ovr rdy adc8
.model adc8 adc(vmin=0 vmax=1 delay=100n rdy_delay=50n)
adac [b0 b1 b2 b3 b4 b5 b6 b7] null null null out dac8
.model dac8 dac(vmin=0 vmax=1 settle=10n)
rload out 0 1k
.end
";

#[test]
fn a_clocked_adc_samples_a_ramp_and_a_dac_rebuilds_the_staircase() {
    let result = run(STAIRCASE, 258e-6, 0.2e-6);
    let bits: Vec<_> = BITS.iter().map(|bit| events(&result, bit)).collect();
    let clock = events(&result, "clk");
    let rising: Vec<f64> = clock
        .windows(2)
        .filter(|pair| pair[0].1 == Some(false) && pair[1].1 == Some(true))
        .map(|pair| pair[1].0)
        .collect();
    assert!(rising.len() > 200, "clock edges: {rising:?}");

    for &edge in rising.iter().filter(|edge| **edge < 255e-6) {
        // v(t) * 256 = t[us] + 0.25: never half an LSB from a transition.
        let expected = (edge / 1e-6 + 0.25).round() as i64;
        // The word the edge sampled stands from `delay` after it.
        let word = word_at(&bits, edge + 100e-9 + 1e-12);
        assert_eq!(word, Some(expected), "word after the edge at {edge:e}");
        // ... and the old word is still there just before.
        if edge > 1e-6 {
            let before = word_at(&bits, edge + 99e-9);
            assert_eq!(
                before,
                Some(expected - 1),
                "word before the edge at {edge:e} lands"
            );
        }
        // The DAC has settled 10 ns after the word changed.
        let out = value_at(&result, "out", edge + 100e-9 + 10e-9 + 1e-12);
        assert!(
            (out - expected as f64 / 256.0).abs() < 1e-9,
            "DAC output {out} for code {expected} after the edge at {edge:e}"
        );
    }

    // rdy falls at the edge and rises 50 ns after the word.
    let rdy = events(&result, "rdy");
    let edge = rising[100];
    assert_eq!(
        level_at(&rdy, edge + 50e-9),
        Some(false),
        "rdy during conversion"
    );
    assert_eq!(
        level_at(&rdy, edge + 151e-9),
        Some(true),
        "rdy after the word"
    );
    assert_eq!(level_at(&events(&result, "ovr"), 100e-6), Some(false));
}

#[test]
fn a_clocked_adc_reads_its_input_at_the_clock_edge_itself() {
    // One LSB is 1 V and the input climbs 1 V per ns, half an LSB above a
    // code at every whole nanosecond: a sample taken even half a nanosecond
    // before the edge reads the code below.
    let deck = "\
* 10-bit conversion of a fast ramp
vin in 0 pwl(0 0.5 1u 1000.5)
vcntl cntl 0 dc 1
aclk cntl clk osc
.model osc d_osc(cntl_array=[0 1] freq_array=[10e6 10e6] duty_cycle=0.5)
aadc in null null clk [b0 b1 b2 b3 b4 b5 b6 b7 b8 b9] null null adc10
.model adc10 adc(vmin=0 vmax=1024 quantize=\"floor\")
.end
";
    let result = run(deck, 1e-6, 1e-6);
    let names = ["b0", "b1", "b2", "b3", "b4", "b5", "b6", "b7", "b8", "b9"];
    let bits: Vec<_> = names.iter().map(|bit| events(&result, bit)).collect();
    let clock = events(&result, "clk");
    let rising: Vec<f64> = clock
        .windows(2)
        .filter(|pair| pair[0].1 == Some(false) && pair[1].1 == Some(true))
        .map(|pair| pair[1].0)
        .collect();
    assert!(rising.len() >= 5, "clock edges: {clock:?}");
    for &edge in &rising {
        let expected = (edge / 1e-9 + 0.5).floor() as i64;
        assert_eq!(
            word_at(&bits, edge + 2e-12),
            Some(expected),
            "edge at {edge:e}"
        );
    }
}

#[test]
fn an_unclocked_adc_tracks_its_input_and_flags_over_range() {
    let deck = "\
* 4-bit flash conversion of a ramp past full scale
vin in 0 pwl(0 -0.1 10u 1.1)
aadc in null null null [b0 b1 b2 b3] ovr null adc4
.model adc4 adc(vmin=0 vmax=1 quantize=\"floor\")
.end
";
    let result = run(deck, 10e-6, 10e-9);
    let bits: Vec<_> = BITS[..4].iter().map(|bit| events(&result, bit)).collect();
    let ovr = events(&result, "ovr");
    // v(t) = -0.1 + 0.12 t[us]: code k spans [k/16, (k+1)/16) V.
    for k in 0..16i64 {
        let mid = ((k as f64 + 0.5) / 16.0 + 0.1) / 0.12 * 1e-6;
        assert_eq!(word_at(&bits, mid), Some(k), "code {k} at {mid:e}");
        assert_eq!(level_at(&ovr, mid), Some(false));
    }
    assert_eq!(level_at(&ovr, 0.2e-6), Some(true), "below the span");
    assert_eq!(word_at(&bits, 0.2e-6), Some(0));
    assert_eq!(level_at(&ovr, 9.9e-6), Some(true), "above the span");
    assert_eq!(word_at(&bits, 9.9e-6), Some(15));
}

#[test]
fn reference_pins_make_the_conversion_ratiometric() {
    // Half of a 2 V reference reads mid-scale whatever the reference is.
    let deck = "\
* ratiometric 8-bit conversion
vref refp 0 dc 2
vin in 0 dc 1
aadc in refp 0 null [b0 b1 b2 b3 b4 b5 b6 b7] null null adc8
.model adc8 adc(quantize=\"floor\")
adac [b0 b1 b2 b3 b4 b5 b6 b7] null refp 0 out dac8
.model dac8 dac
rload out 0 1k
.end
";
    let result = run(deck, 1e-6, 10e-9);
    let bits: Vec<_> = BITS.iter().map(|bit| events(&result, bit)).collect();
    assert_eq!(word_at(&bits, 0.5e-6), Some(128));
    let out = value_at(&result, "out", 0.5e-6);
    assert!((out - 1.0).abs() < 1e-9, "DAC output {out}");
}

#[test]
fn a_dc_sweep_draws_the_transfer_staircase() {
    // Every sweep point converts its DC input, so the DAC output against the
    // swept input is the quantizer's staircase, transitions at half an LSB.
    let deck = "\
* 4-bit ADC into a 4-bit DAC, swept
vin in 0 dc 0
aadc in null null null [b0 b1 b2 b3] ovr null adc4
.model adc4 adc(vmin=0 vmax=1)
adac [b0 b1 b2 b3] null null null out dac4
.model dac4 dac(vmin=0 vmax=1)
rload out 0 1k
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let sweep = Engine::default()
        .run_dc_sweep(&netlist, "vin", -0.1, 1.1, 0.01)
        .expect("the sweep solves");
    for (vin, point) in &sweep {
        let code = (vin * 16.0 + 0.5).floor().clamp(0.0, 15.0);
        let out = point.try_voltage_named("out").expect("V(out)");
        assert!(
            (out - code / 16.0).abs() < 1e-9,
            "at vin={vin} the DAC reads {out}, expected code {code}"
        );
    }
}
