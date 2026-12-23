//! The multi-bit `adc` and `dac` code models end to end: a ramp sampled by
//! the converter on a clock and rebuilt by the D/A converter.

use rspice_core::engine::{Engine, TransientResult};
use rspice_core::netlist::Netlist;
use rspice_core::notice::{EngineNotice, NoticeCollector};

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

const DAC_BIAS: &str = r#"* clocked and unclocked DACs at code eight
vin in 0 dc 0.5
aadc in null null null [b0 b1 b2 b3] null null adc4
.model adc4 adc(quantize="floor")
adac1 [b0 b1 b2 b3] null null null out1 dac4
adac2 [b0 b1 b2 b3] b0 null null out2 dac4
.model dac4 dac(settle=10n)
r1 out1 0 1k
r2 out2 0 1k
.end
"#;

#[test]
fn dac_bias_is_the_start_of_the_first_settling_interval() {
    let result = run(DAC_BIAS, 20e-9, 0.1e-9);
    assert!(result.time.len() > 1);
    for node in ["out1", "out2"] {
        for (&time, &value) in result.time.iter().zip(node_series(&result, node)) {
            assert!((value - 0.5).abs() < 1e-10, "{node} = {value} at {time}");
        }
    }
}

#[test]
fn dac_bias_changes_only_on_a_real_event_and_holds_through_settling() {
    // The MSB remains high while code eight advances to twelve. Use it
    // as a clock with no edges so only the unclocked output changes.
    let deck = DAC_BIAS
        .replace("dc 0.5", "pwl(0 0.51 2n 0.51 2.01n 0.76 20n 0.76)")
        .replace("] b0 null", "] b3 null");
    let result = run(&deck, 20e-9, 0.05e-9);
    assert!((value_at(&result, "out1", 1e-9) - 0.5).abs() < 1e-10);
    let middle = value_at(&result, "out1", 7e-9);
    assert!(
        (middle - 0.625).abs() < 0.005,
        "halfway through ramp: {middle}"
    );
    assert!((value_at(&result, "out1", 15e-9) - 0.75).abs() < 1e-10);
    assert!(
        node_series(&result, "out2")
            .iter()
            .all(|v| (v - 0.5).abs() < 1e-10)
    );
}

#[test]
fn dac_checkpoint_rejects_a_missing_network_or_an_old_event_schema() {
    use rspice_core::engine::TransientCheckpoint;

    let netlist = Netlist::parse(DAC_BIAS).unwrap();
    let engine = Engine::default();
    let (_, checkpoint) = engine
        .run_tran_checkpointed_with_abort(&netlist, 7e-9, 0.1e-9, &rspice_core::NoAbort)
        .unwrap();
    let text = checkpoint.into_checkpoint().unwrap().to_text();
    let missing = text
        .lines()
        .filter(|line| {
            !line.starts_with("mixed_runtime ") && !line.starts_with("mixed_runtime_bytes ")
        })
        .map(|line| {
            if line == "mixed_runtime_image 1" {
                "mixed_runtime_image 0"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let old = text.replacen(r#""events":{"version":1"#, r#""events":{"version":0"#, 1);
    assert_ne!(old, text);
    for (invalid, reason) in [
        (missing, "event network"),
        (old, "code-model checkpoint schema"),
    ] {
        let image = TransientCheckpoint::from_text(&invalid).unwrap();
        let error = engine
            .run_tran_resume_with_abort(&netlist, &image, 20e-9, 0.1e-9, &rspice_core::NoAbort)
            .unwrap_err()
            .to_string();
        assert!(error.contains(reason), "{error}");
    }
}

/// A delayed multi-bit change with both a clocked DAC and a settling
/// unclocked DAC. Compare every accepted analog point and digital edge.
#[test]
fn dac_checkpoints_resume_pending_coincident_events_and_settling() {
    use rspice_core::engine::{
        TransientCheckpoint, TransientCheckpointEncoding, TransientStartupMode,
    };

    let source = DAC_BIAS
        .replace("dc 0.5", "pwl(0 0.51 2n 0.51 2.01n 0.96 20n 0.96)")
        .replace("adc(quantize", "adc(delay=2n quantize");
    let netlist = Netlist::parse(&source).unwrap();
    let engine = Engine::default();
    let (stop, step) = (20e-9, 0.05e-9);
    let whole = engine.run_tran(&netlist, stop, step).unwrap();
    let edge = events(&whole, "b0").last().unwrap().0;
    assert_eq!(edge, events(&whole, "b1").last().unwrap().0);
    assert!((edge - 4.01e-9).abs() < 1e-18);
    let at = whole.time.iter().position(|&time| time == edge).unwrap();
    let splits = &whole.time[at - 1..=at + 1];
    let (_, scheduled) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &netlist,
            stop,
            step,
            TransientStartupMode::OperatingPoint,
            splits,
            &rspice_core::NoAbort,
        )
        .unwrap();
    assert_eq!(scheduled.len(), splits.len());
    for node in ["out1", "out2"] {
        assert!((0.51..0.94).contains(&value_at(&whole, node, 7e-9)));
    }
    for (&split, entry) in splits.iter().zip(scheduled) {
        assert_eq!(entry.checkpoint.time, split);
        let bytes = entry
            .checkpoint
            .to_bytes(TransientCheckpointEncoding::Packed)
            .unwrap();
        let image = TransientCheckpoint::from_bytes(&bytes).unwrap();
        let (suffix, _) = engine
            .run_tran_resume_with_abort(&netlist, &image, stop, step, &rspice_core::NoAbort)
            .unwrap();
        let start = whole.time.iter().position(|&time| time == split).unwrap();
        assert_eq!(suffix.time, &whole.time[start..]);
        assert_eq!(suffix.node_names, whole.node_names);
        assert_eq!(suffix.branch_names, whole.branch_names);
        assert_eq!(suffix.step_sizes[1..], whole.step_sizes[start + 1..]);
        for (actual, expected) in suffix
            .voltages
            .iter()
            .chain(&suffix.branch_currents)
            .zip(whole.voltages.iter().chain(&whole.branch_currents))
        {
            // Event-only nets have no analog waveform.
            assert_eq!(
                actual,
                expected.get(start..).unwrap_or_default(),
                "split {split:e}"
            );
        }
        for bit in &BITS[..4] {
            let after = |result: &TransientResult| {
                result
                    .digital_trace_named(bit)
                    .unwrap()
                    .iter()
                    .copied()
                    .filter(|point| point.time > split)
                    .collect::<Vec<_>>()
            };
            assert_eq!(after(&suffix), after(&whole), "{bit} at {split:e}");
        }
        // Delivered charge through the clocked DAC's 1 kΩ load.
        let charge = |result: &TransientResult, first: usize| {
            result.time[first..]
                .windows(2)
                .zip(node_series(result, "out2")[first..].windows(2))
                .map(|(t, v)| (t[1] - t[0]) * (v[0] + v[1]) / 2000.0)
                .sum::<f64>()
        };
        assert_eq!(charge(&suffix, 0), charge(&whole, start));
    }
}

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

fn edges(result: &TransientResult, node: &str, rising: bool) -> Vec<f64> {
    events(result, node)
        .windows(2)
        .filter(|pair| pair[0].1 == Some(!rising) && pair[1].1 == Some(rising))
        .map(|pair| pair[1].0)
        .collect()
}

#[test]
fn a_falling_edge_adc_samples_on_the_falling_edge_only() {
    let deck = STAIRCASE
        .replace(
            "adc8\n.model adc8 adc(vmin=0 vmax=1 delay=100n rdy_delay=50n)",
            "adc8\n.model adc8 adc(vmin=0 vmax=1 delay=100n rdy_delay=50n edge=\"falling\")",
        )
        .replace(
            "adac [b0 b1 b2 b3 b4 b5 b6 b7] null null null out dac8\n",
            "",
        )
        .replace(
            ".model dac8 dac(vmin=0 vmax=1 settle=10n)\nrload out 0 1k\n",
            "",
        );
    assert!(deck.contains("edge=\"falling\""), "{deck}");
    let result = run(&deck, 20e-6, 0.2e-6);
    let bits: Vec<_> = BITS.iter().map(|bit| events(&result, bit)).collect();
    let falling = edges(&result, "clk", false);
    let rising = edges(&result, "clk", true);
    assert!(falling.len() > 15 && rising.len() > 15, "clock edges");
    for &edge in falling
        .iter()
        .filter(|edge| **edge > 1e-6 && **edge < 19e-6)
    {
        let expected = (edge / 1e-6 + 0.25).round() as i64;
        assert_eq!(
            word_at(&bits, edge + 100e-9 + 1e-12),
            Some(expected),
            "word after the falling edge at {edge:e}"
        );
    }
    // A rising edge converts nothing: the word stands across it.
    for &edge in rising.iter().filter(|edge| **edge > 1e-6 && **edge < 19e-6) {
        assert_eq!(
            word_at(&bits, edge - 1e-9),
            word_at(&bits, edge + 200e-9),
            "the word moved at the rising edge at {edge:e}"
        );
    }
}

#[test]
fn a_falling_edge_dac_latches_its_word_on_the_falling_edge_only() {
    // A flash ADC follows the ramp; the DAC takes its word at each falling
    // edge and holds it through the rising one. Code transitions fall at a
    // quarter past each half microsecond, clear of every clock edge.
    let deck = "\
* flash ADC into a DAC clocked on its falling edge
vin in 0 pwl(0 0.9765625m 256u 1.0009765625)
vcntl cntl 0 dc 1
aclk cntl clk osc
.model osc d_osc(cntl_array=[0 1] freq_array=[1e6 1e6] duty_cycle=0.5)
aadc in null null null [b0 b1 b2 b3 b4 b5 b6 b7] null null adc8
.model adc8 adc(vmin=0 vmax=1 quantize=\"floor\")
adac [b0 b1 b2 b3 b4 b5 b6 b7] clk null null out dac8
.model dac8 dac(vmin=0 vmax=1 settle=10n edge=\"falling\")
rload out 0 1k
.end
";
    let result = run(deck, 20e-6, 0.1e-6);
    let bits: Vec<_> = BITS.iter().map(|bit| events(&result, bit)).collect();
    let falling = edges(&result, "clk", false);
    let rising = edges(&result, "clk", true);
    assert!(falling.len() > 15 && rising.len() > 15, "clock edges");
    for &edge in falling
        .iter()
        .filter(|edge| **edge > 1e-6 && **edge < 19e-6)
    {
        let word = word_at(&bits, edge).expect("a resolved word");
        let out = value_at(&result, "out", edge + 10e-9 + 1e-12);
        assert!(
            (out - word as f64 / 256.0).abs() < 1e-9,
            "after the falling edge at {edge:e} the DAC reads {out}, its word is {word}"
        );
    }
    for &edge in rising.iter().filter(|edge| **edge > 1e-6 && **edge < 19e-6) {
        let before = value_at(&result, "out", edge - 1e-9);
        let after = value_at(&result, "out", edge + 20e-9);
        assert!(
            (before - after).abs() < 1e-12,
            "the DAC moved from {before} to {after} at the rising edge at {edge:e}"
        );
    }
}

#[test]
fn a_clocked_adc_in_a_dc_sweep_converts_at_every_point() {
    // A DC sweep has no edges: every point converts its DC input whatever
    // the clock holds, as an unclocked converter does.
    let deck = "\
* clocked 4-bit ADC into a 4-bit DAC, swept
vin in 0 dc 0
vclk vc 0 dc 1
aclkb [vc] [clk] clkbridge
.model clkbridge adc_bridge(in_low=0.5 in_high=0.5)
aadc in null null clk [b0 b1 b2 b3] ovr rdy adc4
.model adc4 adc(vmin=0 vmax=1 delay=1u)
adac [b0 b1 b2 b3] null null null out dac4
.model dac4 dac(vmin=0 vmax=1)
rload out 0 1k
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let sweep = Engine::default()
        .run_dc_sweep(&netlist, "vin", -0.1, 1.1, 0.01)
        .expect("the sweep solves");
    assert_eq!(sweep.len(), 121);
    for (vin, point) in &sweep {
        let code = (vin * 16.0 + 0.5).floor().clamp(0.0, 15.0);
        let out = point.try_voltage_named("out").expect("V(out)");
        assert!(
            (out - code / 16.0).abs() < 1e-9,
            "at vin={vin} the DAC reads {out}, expected code {code}"
        );
    }
}

/// `V(out)` at the operating point and its AC magnitude under a 1 mA AC
/// current into `out`, for a code-8 word from a 4-bit ADC on 0.5 V.
fn held_dac(output: &str) -> (f64, f64) {
    let deck = format!(
        "\
* a held DAC as the schematic writes it
vin in 0 dc 0.5
aadc in null null null [b0 b1 b2 b3] null null adc4
.model adc4 adc(quantize=\"floor\")
{output}
rload out 0 1k
iac 0 out dc 0 ac 1m
.end
"
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");
    let op = Engine::default()
        .run_dc_op(&netlist)
        .expect("the operating point solves");
    let bias = op.try_voltage_named("out").expect("V(out)");
    let ac = Engine::default()
        .run_ac(&netlist, &[1.0e3])
        .expect("ac solves")
        .into_iter()
        .next()
        .expect("one ac result");
    let index = ac
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("out in the AC result");
    (bias, ac.voltages[index].norm())
}

#[test]
fn dac_reference_gains_follow_the_held_word_with_either_reference_polarity() {
    for code in [0, 8, 15] {
        for (high, low) in [(2.0, 0.0), (0.0, 2.0)] {
            let fraction = f64::from(code) / 16.0;
            let mut sum = [0.0; 3];
            for (acp, acn, expected) in [(1, 0, fraction), (0, 1, 1.0 - fraction)] {
                let deck = format!(
                    r#"* Two independently driven references at a fixed code
vin in 0 dc {fraction}
vp rp 0 dc {high} ac {acp}
vn rn 0 dc {low} ac {acn}
aadc in null null null [b0 b1 b2 b3] null null adc4
.model adc4 adc(quantize="floor")
adac1 [b0 b1 b2 b3] null rp rn out1 dac4
adac2 [b0 b1 b2 b3] b0 rp rn out2 dac4
adac3 [b0 b1 b2 b3] null rp rn %id(0 out3) dac4
.model dac4 dac(settle=0)
r1 out1 0 1k
r2 out2 0 1k
r3 out3 0 1
.end
"#
                );
                let netlist = Netlist::parse(&deck).unwrap();
                let engine = Engine::default();
                let op = engine.run_dc_op(&netlist).unwrap();
                let ac = engine.run_ac(&netlist, &[1e3]).unwrap().remove(0);
                for (index, node) in ["out1", "out2", "out3"].into_iter().enumerate() {
                    let bias = op.try_voltage_named(node).unwrap();
                    assert!((bias - (low + fraction * (high - low))).abs() < 1e-9);
                    let column = ac
                        .node_names
                        .iter()
                        .position(|name| name.eq_ignore_ascii_case(node))
                        .unwrap();
                    let gain = ac.voltages[column];
                    assert!(
                        (gain.re - expected).abs() < 1e-9 && gain.im.abs() < 1e-9,
                        "{node} code={code}, refp={high}, acp={acp}, gain={gain}"
                    );
                    sum[index] += gain.re;
                }
            }
            assert!(sum.iter().all(|v| (v - 1.0).abs() < 1e-9));
        }
    }
}

#[test]
fn a_current_output_sources_its_level_into_the_circuit() {
    // `%id(0 out)` drives the current from ground through the DAC into
    // `out`, the direction of a SPICE source `I 0 out`: 0.5 mA into 1 kΩ.
    let (bias, ac) = held_dac(
        "adac [b0 b1 b2 b3] null null null %id(0 out) idac\n.model idac dac(vmin=0 vmax=1m)",
    );
    assert!((bias - 0.5).abs() < 1e-9, "V(out) = {bias}");
    // An ideal current source is open to the AC current: 1 kΩ alone.
    assert!((ac - 1.0).abs() < 1e-9, "|v(out)| = {ac}");
}

#[test]
fn an_output_resistance_is_a_resistor_beside_the_converter() {
    // In series with a voltage output: half of 0.5 V across the divider,
    // and 1 kΩ || 1 kΩ to the AC current, the ideal source a short.
    let (bias, ac) =
        held_dac("adac [b0 b1 b2 b3] null null null mid vdac\n.model vdac dac\nrout mid out 1k");
    assert!((bias - 0.25).abs() < 1e-9, "series: V(out) = {bias}");
    assert!((ac - 0.5).abs() < 1e-9, "series: |v(out)| = {ac}");
    // Across a current output: half of 0.5 mA reaches the load.
    let (bias, ac) = held_dac(
        "adac [b0 b1 b2 b3] null null null %id(0 out) idac\n\
         .model idac dac(vmin=0 vmax=1m)\nrout out 0 1k",
    );
    assert!((bias - 0.25).abs() < 1e-9, "parallel: V(out) = {bias}");
    assert!((ac - 0.5).abs() < 1e-9, "parallel: |v(out)| = {ac}");
}

fn reference_notices(collector: &NoticeCollector) -> Vec<(String, f64, usize)> {
    collector
        .take()
        .into_iter()
        .filter_map(|recorded| match recorded.notice {
            EngineNotice::ConverterReference { element, time } => {
                Some((element, time, recorded.occurrences))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn a_sample_with_the_references_crossed_is_reported_once_with_its_time() {
    // REF+ falls through REF- at 12.5 us; the first sample past it, at the
    // edge after, clamps the word low, raises OVR and is reported once.
    let deck = "\
* references crossing mid-run
vin in 0 dc 0.55
vrefp refp 0 pwl(0 1 25u 0)
vrefn refn 0 dc 0.5
vcntl cntl 0 dc 1
aclk cntl clk osc
.model osc d_osc(cntl_array=[0 1] freq_array=[1e6 1e6] duty_cycle=0.5)
aadc in refp refn clk [b0 b1 b2 b3] ovr null adc4
.model adc4 adc
.end
";
    let collector = NoticeCollector::new();
    let _installed = collector.install();
    let result = run(deck, 20e-6, 0.1e-6);
    let notices = reference_notices(&collector);
    assert_eq!(notices.len(), 1, "{notices:?}");
    let (element, time, occurrences) = &notices[0];
    assert!(element.eq_ignore_ascii_case("aadc"), "{element}");
    assert_eq!(*occurrences, 1);
    let rising = edges(&result, "clk", true);
    let first = rising
        .iter()
        .copied()
        .find(|edge| *edge >= 12.5e-6)
        .expect("an edge after the crossing");
    assert!(
        (time - first).abs() < 1e-9,
        "reported at {time:e}, first sample {first:e}"
    );
    // 0.55 V is at or above REF- = 0.5 V, so the word clamps to the top.
    let bits: Vec<_> = BITS[..4].iter().map(|bit| events(&result, bit)).collect();
    assert_eq!(word_at(&bits, 19e-6), Some(15));
    assert_eq!(level_at(&events(&result, "ovr"), 19e-6), Some(true));
    assert_eq!(level_at(&events(&result, "ovr"), 10e-6), Some(false));
}

#[test]
fn a_bias_point_with_the_references_crossed_clamps_but_reports_nothing() {
    // Its iterations read unsolved references, all at zero to begin with,
    // so a bias point shows crossed references only by OVR and the word:
    // 0.7 V is at or above REF- = 0.6 V, so the word clamps to the top,
    // which a DAC reads back as 15/16 V.
    let deck = "\
* references crossed at the bias
vin in 0 dc 0.7
vrefp refp 0 dc 0.4
vrefn refn 0 dc 0.6
aadc in refp refn null [b0 b1 b2 b3] ovr null adc4
.model adc4 adc
adac [b0 b1 b2 b3] null null null out dac4
.model dac4 dac
rl out 0 1k
.end
";
    let collector = NoticeCollector::new();
    let _installed = collector.install();
    let netlist = Netlist::parse(deck).expect("deck parses");
    let op = Engine::default()
        .run_dc_op(&netlist)
        .expect("the operating point solves");
    assert_eq!(reference_notices(&collector), []);
    let out = op.try_voltage_named("out").expect("V(out)");
    assert!((out - 0.9375).abs() < 1e-12, "V(out) = {out}");
}

#[test]
fn a_bias_point_reports_each_converter_word_and_level() {
    // 0.3 V of 1 V reads 76.8 LSB of 8 bits: code 77, or -51 in two's
    // complement, which the DAC reads back the same way.
    let deck = "\
* converters at the bias
vin in 0 dc 0.3
aadc in null null null [b0 b1 b2 b3 b4 b5 b6 b7] ovr null adc8
.model adc8 adc(coding=\"twos_complement\")
adac [b0 b1 b2 b3 b4 b5 b6 b7] null null null out dac8
.model dac8 dac(coding=\"twos_complement\")
aidac [b0 b1 b2 b3 b4 b5 b6 b7] null null null %id(0 iout) idac8
.model idac8 dac(coding=\"twos_complement\" vmax=1m)
rl out 0 1k
ri iout 0 1k
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let (_, report) = Engine::default()
        .run_dc_op_with_report(&netlist)
        .expect("the operating point solves");
    let entry = |name: &str| {
        report
            .entries
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("no entry for {name} in {report:?}"))
    };
    let adc = entry("aadc");
    assert_eq!(adc.device_kind, "adc");
    assert_eq!(adc.params[0], ("code", -51.0));
    assert_eq!(adc.params[1], ("ovr", 0.0));
    assert_eq!(adc.params[2].0, "in");
    assert!((adc.params[2].1 - 0.3).abs() < 1e-12, "{adc:?}");
    let dac = entry("adac");
    assert_eq!(dac.device_kind, "dac");
    assert_eq!(dac.params[0], ("code", -51.0));
    assert_eq!(dac.params[1].0, "out");
    assert!((dac.params[1].1 - 77.0 / 256.0).abs() < 1e-12, "{dac:?}");
    let current = entry("aidac");
    assert_eq!(current.params[1].0, "iout");
    assert!(
        (current.params[1].1 - 77e-3 / 256.0).abs() < 1e-15,
        "{current:?}"
    );
}

#[test]
fn a_clocked_adc_biases_from_its_solved_reference_pins() {
    // The first iterations of the bias read REF+ and REF- at zero; the word
    // a run starts from is the one the solved references give: 0.35 V of
    // [0.25, 1.25] reads 1.6 LSB of 4 bits, code 2.
    let deck = "\
* a clocked adc on reference pins
vin in 0 dc 0.35
vrefp refp 0 dc 1.25
vrefn refn 0 dc 0.25
vcntl cntl 0 dc 1
aclk cntl clk osc
.model osc d_osc(cntl_array=[0 1] freq_array=[1e6 1e6] duty_cycle=0.5 init_phase=180)
aadc in refp refn clk [b0 b1 b2 b3] ovr null adc4
.model adc4 adc
.end
";
    let collector = NoticeCollector::new();
    let _installed = collector.install();
    let result = run(deck, 3e-6, 0.1e-6);
    assert_eq!(reference_notices(&collector), []);
    let bits: Vec<_> = BITS[..4].iter().map(|bit| events(&result, bit)).collect();
    assert_eq!(word_at(&bits, 0.0), Some(2), "the bias word");
    assert_eq!(word_at(&bits, 2.9e-6), Some(2));
    assert_eq!(level_at(&events(&result, "ovr"), 0.0), Some(false));
}

#[test]
fn a_span_whose_top_is_not_above_its_bottom_is_refused() {
    let deck = "\
* an empty span
vin in 0 dc 0.3
aadc in null null null [b0 b1 b2 b3] null null adc4
.model adc4 adc(vmin=1 vmax=1)
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let error = Engine::default()
        .run_dc_op(&netlist)
        .expect_err("vmax at vmin is refused");
    assert!(
        error.to_string().contains("vmax must be above vmin"),
        "{error}"
    );
}

#[test]
fn a_xyce_yadc_converts_like_xyce_into_bits_of_its_own() {
    // Xyce 7.10 ran this deck and printed N(YADC!ADC1_STATE) = floor(256 V)
    // at all 2561 of its points: whole-LSB bins over the span 1 V - 0 V. The
    // card comes after the instance, as Xyce allows.
    let deck = "\
* Xyce YADC: 8-bit state of a 0..1 V ramp over 256 us
VIN in 0 PWL(0 0.9765625m 256u 1.0009765625)
YADC ADC1 in 0 adc8 R=1T
.model adc8 ADC(settlingtime=10ns uppervoltagelimit=1 lowervoltagelimit=0 width=8)
.end
";
    let result = run(deck, 256e-6, 0.1e-6);
    let bits: Vec<_> = (0..8)
        .map(|bit| events(&result, &format!("YADC!ADC1#{bit}")))
        .collect();
    // v(t) * 256 = t[us] + 0.25: mid-bin at every whole microsecond plus a half.
    for step in 1..255 {
        let time = (step as f64 + 0.5) * 1e-6;
        assert_eq!(
            word_at(&bits, time),
            Some(step as i64),
            "the word at {time:e}"
        );
    }
    assert_eq!(word_at(&bits, 255.9e-6), Some(255), "clamped at the top");
}

#[test]
fn a_yadc_takes_its_width_from_the_instance_over_the_card_and_loads_its_input() {
    let deck = "\
* YADC defaults and an instance WIDTH
VIN in 0 DC 3.1
RS in a 1k
YADC ADC1 a 0 adcm R=1k WIDTH=2
.model adcm ADC(width=8)
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let op = Engine::default()
        .run_dc_op(&netlist)
        .expect("the operating point solves");
    // R loads the input: 1 kΩ against the 1 kΩ source resistance.
    let v_a = op.try_voltage_named("a").expect("V(a)");
    assert!((v_a - 1.55).abs() < 1e-9, "V(a) = {v_a}");
    // The default span is 5 V - 0 V: 1.55 V of it in 2 bits is code 1.
    let result = run(deck, 1e-6, 0.1e-6);
    let bits: Vec<_> = (0..2)
        .map(|bit| events(&result, &format!("YADC!ADC1#{bit}")))
        .collect();
    assert_eq!(word_at(&bits, 0.5e-6), Some(1));
    assert!(result.digital_trace_named("YADC!ADC1#2").is_none());
}

#[test]
fn a_yadc_naming_a_card_that_is_not_an_adc_is_refused_and_ydac_still_is() {
    let wrong = "\
* YADC naming a diode card
VIN in 0 DC 1
YADC ADC1 in 0 dmod
.model dmod D
.end
";
    let error = Netlist::parse(wrong).expect_err("a diode card is not an ADC card");
    assert!(error.to_string().contains("not an ADC card"), "{error}");
    let missing = "* YADC naming no card\nVIN in 0 DC 1\nYADC ADC1 in 0 nomodel\n.end\n";
    let error = Netlist::parse(missing).expect_err("the card is missing");
    assert!(error.to_string().contains("no model NOMODEL"), "{error}");
    let ydac = "* YDAC\nYDAC dac1 out 0 dacm\n.model dacm DAC(tr=5n tf=5n)\n.end\n";
    let error = Netlist::parse(ydac).expect_err("YDAC stays refused");
    assert!(
        error.to_string().contains("digital-to-analog converter"),
        "{error}"
    );
}

#[test]
fn a_multi_bit_adc_bridge_truncates_into_a_word_whose_first_bit_is_the_msb() {
    // ngspice-47's single-input, several-output adc_bridge.
    let deck = "\
* multi-bit adc_bridge on a ramp past both ends
vin in 0 pwl(0 -0.05 10u 1.05)
abr [in] [b2 b1 b0] adcb
.model adcb adc_bridge(in_low=0 in_high=1)
.end
";
    let result = run(deck, 10e-6, 10e-9);
    let bits: Vec<_> = ["b0", "b1", "b2"]
        .iter()
        .map(|bit| events(&result, bit))
        .collect();
    // v(t) = -0.05 + 0.11 t[us]: code k spans [k/8, (k+1)/8) V.
    for k in 0..8i64 {
        let mid = ((k as f64 + 0.5) / 8.0 + 0.05) / 0.11 * 1e-6;
        assert_eq!(word_at(&bits, mid), Some(k), "code {k} at {mid:e}");
    }
    assert_eq!(word_at(&bits, 0.2e-6), Some(0), "all zeros below in_low");
    assert_eq!(word_at(&bits, 9.9e-6), Some(7), "all ones above in_high");
}

#[test]
fn a_multi_bit_dac_bridge_slews_to_its_word_at_the_full_span_per_rise_time() {
    // ngspice-47's several-input, single-output dac_bridge: 0.9 V reads code
    // 7 of 8, and the output climbs to 7/8 V at 1 V per microsecond.
    let deck = "\
* multi-bit adc_bridge into a multi-bit dac_bridge
vin in 0 pwl(0 0.1 1u 0.1 1.000001u 0.9)
abr [in] [b2 b1 b0] adcb
.model adcb adc_bridge(in_low=0 in_high=1)
adb [b2 b1 b0] [out] dacb
.model dacb dac_bridge(out_low=0 out_high=1 t_rise=1u t_fall=1u)
rload out 0 1k
.end
";
    let result = run(deck, 3e-6, 10e-9);
    assert!(value_at(&result, "out", 0.5e-6).abs() < 1e-12, "code 0");
    let start = 1.000001e-6 + 1e-9;
    let mid = value_at(&result, "out", start + 0.4e-6);
    assert!((mid - 0.4).abs() < 5e-3, "mid-slew {mid}");
    let end = value_at(&result, "out", start + 1e-6);
    assert!((end - 0.875).abs() < 1e-12, "settled at {end}");
    let netlist = Netlist::parse(deck).expect("deck parses");
    let op = Engine::default()
        .run_dc_op(&netlist)
        .expect("the operating point solves");
    let bias = op.try_voltage_named("out").expect("V(out)");
    assert!(bias.abs() < 1e-12, "code 0 at the bias: {bias}");
}

/// PSpice's 4-bit ADC and DAC primitives in one loop, reading single-ended
/// against a ground pin at 0.25 V and a span V(ref, gnd) of 1 V.
const PSPICE_CONVERTERS: &str = "\
* PSpice ADC(4) into DAC(4)
VG g 0 DC 0.25
VREF ref 0 DC 1.25
VIN in 0 PWL(0 0.2875 16u 1.2875)
VCK ck 0 PULSE(0 1 1u 1n 1n 0.5u 1u)
ACK [ck] [conv] clkb
.model clkb adc_bridge(in_low=0.5 in_high=0.5)
U1 ADC(4) $G_DPWR $G_DGND in ref g conv stat over d3 d2 d1 d0 ADCMOD IO_STD
.model ADCMOD UADC(TPCSTY=10n TPSDTY=20n TPDSTY=5n)
U2 DAC(4) $G_DPWR $G_DGND out ref g d3 d2 d1 d0 DACMOD IO_STD
.model DACMOD UDAC(TSWTY=100n)
RL out 0 10k
.end
";

#[test]
fn a_pspice_adc_rounds_its_sample_and_a_pspice_dac_rebuilds_it() {
    let result = run(PSPICE_CONVERTERS, 16.5e-6, 20e-9);
    let bits: Vec<_> = ["d0", "d1", "d2", "d3"]
        .iter()
        .map(|bit| events(&result, bit))
        .collect();
    let (status, over) = (events(&result, "stat"), events(&result, "over"));
    let convert = edges(&result, "conv", true);
    assert_eq!(convert.len(), 16, "{convert:?}");
    assert_eq!(word_at(&bits, 0.0), Some(1), "the bias reads 0.6 LSB");
    // At edge k the input reads (k + 0.6)/16 of the span: nearest code k + 1,
    // past the top at k = 15.
    for k in 1..=15i64 {
        let edge = convert[k as usize - 1];
        let code = (k + 1).min(15);
        assert_eq!(
            word_at(&bits, edge + 31e-9),
            Some(code),
            "word after edge {k}"
        );
        // The word before stands until TPCS + TPSD after the edge.
        assert_eq!(
            word_at(&bits, edge + 29e-9),
            Some(k),
            "word before TPCS + TPSD"
        );
        assert_eq!(
            level_at(&status, edge + 20e-9),
            Some(true),
            "busy at edge {k}"
        );
        assert_eq!(
            level_at(&status, edge + 40e-9),
            Some(false),
            "done after TPDS"
        );
        assert_eq!(
            level_at(&over, edge + 31e-9),
            Some(k == 15),
            "over-range {k}"
        );
        if k < 15 {
            let out = value_at(&result, "out", edge + 0.5e-6);
            let expected = 0.25 + code as f64 / 16.0;
            assert!((out - expected).abs() < 1e-9, "V(out) {out} after edge {k}");
        }
    }
}

/// The converters' digital pins meet no analog node, so PSpice would put no
/// interface on them, and the run says nothing of the I/O model the deck
/// does not define.
#[test]
fn a_pspice_converter_whose_pins_meet_no_analog_node_has_no_interfaces() {
    let collector = NoticeCollector::new();
    let _installed = collector.install();
    run(PSPICE_CONVERTERS, 2e-6, 20e-9);
    let interfaces: Vec<_> = collector
        .take()
        .into_iter()
        .filter(|recorded| matches!(recorded.notice, EngineNotice::DefaultInterfaces { .. }))
        .collect();
    assert!(interfaces.is_empty(), "{interfaces:#?}");
}

#[test]
fn a_pspice_converter_without_a_bit_count_is_refused() {
    let deck =
        "* no bit count\nU1 ADC $G_DPWR $G_DGND in ref 0 conv stat over d0 ADCMOD IO_STD\n.end\n";
    let error = Netlist::parse(deck).expect_err("ADC needs a bit count");
    assert!(error.to_string().contains("as ADC(8)"), "{error}");
}

#[test]
fn a_run_declares_each_converter_word_once_and_a_gate_on_a_bit_leaves_it_whole() {
    // The ADC's word runs straight into the DAC, and a gate reads two of its
    // bits listed before either converter: the word is the ADC's, MSB first,
    // read as two's complement, and neither the DAC nor the gate declares
    // another over the same nets.
    let deck = "\
* converter words as buses
vin in 0 pwl(0 0 1u 1)
agate [b3 b2] g and2
.model and2 d_and
aadc in null null null [b0 b1 b2 b3] ovr null adc4
.model adc4 adc(coding=\"twos_complement\")
adac [b0 b1 b2 b3] null null null out dac4
.model dac4 dac
rl out 0 1k
.end
";
    let result = run(deck, 1e-6, 10e-9);
    let words = result
        .digital_buses
        .iter()
        .map(|bus| {
            (
                bus.name.to_ascii_lowercase(),
                bus.msb,
                bus.lsb,
                bus.members
                    .iter()
                    .map(|member| member.to_ascii_lowercase())
                    .collect::<Vec<_>>(),
                bus.coding,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        words,
        [(
            "aadc.d".to_owned(),
            3,
            0,
            vec![
                "b3".to_owned(),
                "b2".to_owned(),
                "b1".to_owned(),
                "b0".to_owned()
            ],
            rspice_core::engine::WordCoding::TwosComplement,
        )]
    );
}
