//! The shipped behavioral Verilog-A modules, each against its closed form.
//!
//! `models/veriloga/behavioral` holds source an engineer places, opens and
//! copies. Every module is compiled here from that source, as a project's own
//! module is, and checked in each analysis it means something in. A bound is
//! the solver's own tolerance at the values the deck produces, or a stated
//! property of the module; none is fitted to an answer.

use std::path::PathBuf;

use rspice_core::Complex64;
use rspice_core::analysis::NoiseResult;
use rspice_core::engine::{Engine, SimulationConfig, TransientResult};
use rspice_core::netlist::Netlist;

const K_BOLTZMANN: f64 = 1.380649e-23;
/// Boltzmann's constant as `constants.vams` gives it to a module (LRM 2.4,
/// Annex D); the engine's own resistors use today's value.
const P_K: f64 = 1.3806503e-23;
/// 27 °C, the temperature a deck runs at unless it says otherwise.
const T_NOM: f64 = 300.15;

/// The modules' folder, one subfolder per module, each holding its source.
fn modules() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../models/veriloga/behavioral")
}

/// A deck that loads `module` from its source.
fn deck(module: &str, cards: &str) -> Netlist {
    let source = modules().join(module).join(format!("{module}.va"));
    let source = source.display().to_string().replace('\\', "/");
    let text = format!("* {module}\n.va \"{source}\" {module}\n{cards}\n.end\n");
    Netlist::parse(&text).unwrap_or_else(|error| panic!("{module}: {error}\n{text}"))
}

fn engine() -> Engine {
    Engine::new(SimulationConfig::default())
}

fn place(names: &[String], node: &str) -> usize {
    names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("no node {node} in {names:?}"))
}

/// The operating-point voltage of `node`.
fn op(netlist: &Netlist, node: &str) -> f64 {
    let result = engine()
        .run_dc_op(netlist)
        .expect("the operating point solves");
    result.node_voltages[place(&result.node_names, node)]
}

/// The small-signal response of `node` at each of `frequencies`.
fn ac(netlist: &Netlist, frequencies: &[f64], node: &str) -> Vec<Complex64> {
    engine()
        .run_ac(netlist, frequencies)
        .expect("the small-signal analysis solves")
        .iter()
        .map(|point| point.voltages[place(&point.node_names, node)])
        .collect()
}

/// The noise at `node` and referred to `source`, at each of `frequencies`.
fn noise(netlist: &Netlist, frequencies: &[f64], node: &str, source: &str) -> Vec<NoiseResult> {
    engine()
        .run_noise_named_with_input_source_and_abort(
            netlist,
            node,
            None,
            source,
            frequencies,
            T_NOM,
            &rspice_core::NoAbort,
        )
        .expect("the noise analysis solves")
}

/// A transient run of `stop` seconds with no step above `step`.
fn tran(netlist: &Netlist, stop: f64, step: f64) -> TransientResult {
    engine()
        .run_tran(netlist, stop, step)
        .expect("the transient solves")
}

fn wave<'a>(run: &'a TransientResult, node: &str) -> &'a [f64] {
    run.try_voltage_waveform_named(node)
        .unwrap_or_else(|| panic!("no node {node}"))
}

/// The voltage of `node` at `time`, on the straight line between two accepted
/// points, which is what a waveform viewer reads.
fn at(run: &TransientResult, node: &str, time: f64) -> f64 {
    let wave = wave(run, node);
    let next = run.time.partition_point(|&t| t < time);
    if next == 0 {
        return wave[0];
    }
    let (t0, t1) = (run.time[next - 1], run.time[next]);
    wave[next - 1] + (wave[next] - wave[next - 1]) * (time - t0) / (t1 - t0)
}

#[track_caller]
fn assert_close(actual: f64, expected: f64, bound: f64, what: &str) {
    assert!(
        (actual - expected).abs() <= bound,
        "{what}: got {actual:e}, expected {expected:e} within {bound:e}"
    );
}

#[track_caller]
fn assert_complex(actual: Complex64, expected: Complex64, relative: f64, what: &str) {
    assert!(
        (actual - expected).norm() <= relative * expected.norm(),
        "{what}: got {actual}, expected {expected} within {relative:e} of its size"
    );
}

/// The address picks the channel, `en` low opens all four, and what reaches
/// `d` is the divider of the four switch resistances and the load.
#[test]
fn an_analog_multiplexer_joins_the_addressed_channel() {
    let load = 1e-4;
    let sources = [1.0, 2.0, -3.0, 4.0];
    for address in 0..5 {
        let (enable, a1, a0) = (address < 4, address & 2 != 0, address & 1 != 0);
        let logic = |high: bool| if high { 5 } else { 0 };
        let netlist = deck(
            "analog_mux",
            &format!(
                "V0 s0 0 1\nV1 s1 0 DC 2 AC 1\nV2 s2 0 -3\nV3 s3 0 4\n\
                 Va0 a0 0 {}\nVa1 a1 0 {}\nVen en 0 {}\n\
                 X1 s0 s1 s2 s3 a0 a1 en d analog_mux ron=100 roff=1Meg\nRl d 0 10k noisy=0",
                logic(a0),
                logic(a1),
                logic(enable),
            ),
        );
        let conductance = |channel: usize| {
            if enable && channel == address {
                1e-2
            } else {
                1e-6
            }
        };
        let total = (0..4).map(conductance).sum::<f64>();
        let current = (0..4)
            .map(|channel| conductance(channel) * sources[channel])
            .sum::<f64>();
        let expected = current / (total + load);
        assert_close(
            op(&netlist, "d"),
            expected,
            expected.abs() * 1e-9 + 1e-12,
            &format!("d at address {address}"),
        );

        let gain = conductance(1) / (total + load);
        assert_complex(
            ac(&netlist, &[1e3], "d")[0],
            Complex64::new(gain, 0.0),
            1e-9,
            &format!("s1 to d at address {address}"),
        );
        // Every switch carries 4kTG, and the load is silent.
        let expected = 4.0 * P_K * T_NOM * total / (total + load).powi(2);
        assert_close(
            noise(&netlist, &[1e3], "d", "V1")[0].output_noise_density,
            expected,
            expected * 1e-9,
            &format!("switch noise at address {address}"),
        );
    }
}

/// With `ton` above `toff` the old channel lets go before the new one joins,
/// and a closed switch passes a signal from `d` to its channel as well.
#[test]
fn an_analog_multiplexer_breaks_before_it_makes() {
    let netlist = deck(
        "analog_mux",
        "V0 s0 0 1\nV1 s1 0 2\nR2 s2 0 1k\nR3 s3 0 1k\n\
         Va0 a0 0 PULSE(0 5 1u 1n 1n 1 2)\nVa1 a1 0 0\nVen en 0 5\n\
         X1 s0 s1 s2 s3 a0 a1 en d analog_mux ron=100 roff=1g ton=40n toff=20n tr=5n\n\
         Rl d 0 100k",
    );
    let run = tran(&netlist, 1.2e-6, 20e-9);
    let closed = 1e-2 / (1e-2 + 1e-5);
    // The address reaches 2.5 V half way up its 1 ns edge.
    let change = 1.0005e-6;
    let leakage = 1e-9 / 1e-5 * 3.0 * 1.001;
    let d = |after: f64| at(&run, "d", change + after);
    assert_close(d(19.9e-9), closed, 1e-6 * closed, "s0 until toff");
    assert!(d(25.1e-9).abs() <= leakage, "both open: {}", d(25.1e-9));
    assert!(
        d(39.9e-9).abs() <= leakage,
        "still both open: {}",
        d(39.9e-9)
    );
    assert_close(
        d(45.1e-9),
        2.0 * closed,
        4e-6 * closed,
        "s1 after ton and its edge",
    );

    let backwards = deck(
        "analog_mux",
        "Vd d 0 3\nR0 s0 0 1k\nR1 s1 0 1k\nR2 s2 0 1k\nR3 s3 0 1k\n\
         Va0 a0 0 0\nVa1 a1 0 5\nVen en 0 5\n\
         X1 s0 s1 s2 s3 a0 a1 en d analog_mux ron=1k",
    );
    assert_close(
        op(&backwards, "s2"),
        1.5,
        1.5e-9,
        "d drives the addressed channel",
    );
}

/// `H(z)` of a second-order section at `frequency`.
fn section(b: [f64; 3], a: [f64; 2], frequency: f64, rate: f64) -> Complex64 {
    let delay = Complex64::from_polar(1.0, -std::f64::consts::TAU * frequency / rate);
    (b[0] + delay * (b[1] + delay * b[2])) / (1.0 + delay * (a[0] + delay * a[1]))
}

/// The filter's gain at zero frequency, its response up to and past half the
/// sampling frequency, and its shaping of input noise are all `H(z)`.
#[test]
fn a_sampled_filter_has_the_response_of_its_coefficients() {
    let (b, a) = ([0.2, 0.3, 0.1], [-0.5, 0.25]);
    let netlist = deck(
        "zfilter",
        "V1 a 0 DC 2 AC 1\nRs a in 1k\n\
         X1 in q zfilter fs=1Meg b0=0.2 b1=0.3 b2=0.1 a1=-0.5 a2=0.25\nR1 q 0 1k noisy=0",
    );
    assert_close(
        op(&netlist, "q"),
        2.0 * 0.6 / 0.75,
        1e-9,
        "the gain at zero frequency",
    );

    let frequencies = [1e3, 1e5, 2.5e5, 4e5, 1.1e6];
    let responses = ac(&netlist, &frequencies, "q");
    let densities = noise(&netlist, &frequencies, "q", "V1");
    let source = 4.0 * K_BOLTZMANN * T_NOM * 1e3;
    for ((&frequency, response), density) in frequencies.iter().zip(responses).zip(densities) {
        let expected = section(b, a, frequency, 1e6);
        assert_complex(response, expected, 1e-9, &format!("H(z) at {frequency} Hz"));
        assert_close(
            density.output_noise_density,
            source * expected.norm_sqr(),
            source * expected.norm_sqr() * 1e-9,
            &format!("the source resistor's noise at {frequency} Hz"),
        );
    }

    // At half the sampling frequency the numerator is 0.2 - 0.3 + 0.1, so what
    // is left is the rounding of those terms over the denominator's 1.75.
    let null = ac(&netlist, &[5e5], "q")[0].norm();
    assert!(
        null <= 4.0 * f64::EPSILON * 0.6 / 1.75,
        "H(z) at its zero is {null:e}"
    );
}

/// In a transient each held output is the difference equation's, and the first
/// sample is at `tstart`.
#[test]
fn a_sampled_filter_follows_its_difference_equation() {
    let netlist = deck(
        "zfilter",
        "V1 a 0 PULSE(0 1 0.6u 1n 1n 1 2)\n\
         X1 a q zfilter fs=1Meg b0=0.2 b1=0.3 b2=0.1 a1=-0.5 a2=0.25 tstart=0.1u\nR1 q 0 1k",
    );
    let run = tran(&netlist, 12e-6, 0.1e-6);
    let (mut x, mut y) = ([0.0; 2], [0.0; 2]);
    for sample in 0..12 {
        let input = if sample == 0 { 0.0 } else { 1.0 };
        let output = 0.2 * input + 0.3 * x[0] + 0.1 * x[1] + 0.5 * y[0] - 0.25 * y[1];
        (x, y) = ([input, x[0]], [output, y[0]]);
        // Half a sample after it was taken, well past the output's 1 ns edge.
        let time = 0.1e-6 + sample as f64 * 1e-6 + 0.5e-6;
        assert_close(
            at(&run, "q", time),
            output,
            1e-9,
            &format!("output {sample}"),
        );
    }
}

/// A denominator that is zero at `z = 1` accumulates: each sample adds the
/// input to the output, and a loop around it settles where its input is zero.
#[test]
fn an_accumulating_filter_counts_and_has_an_operating_point_in_a_loop() {
    let netlist = deck(
        "zfilter",
        "V1 a 0 1\nX1 a q zfilter fs=1Meg b0=1 a1=-1 tstart=0.1u\nR1 q 0 1k",
    );
    let run = tran(&netlist, 12e-6, 0.1e-6);
    for sample in 0..12 {
        // The part gives up a billionth of what it holds at each sample.
        let count = sample as f64 + 1.0;
        assert_close(
            at(&run, "q", sample as f64 * 1e-6 + 0.6e-6),
            count,
            1e-9 * count * count,
            &format!("output {sample}"),
        );
    }

    let looped = deck(
        "zfilter",
        "V1 ref 0 1\nE1 e 0 ref out 1\nX1 e q zfilter fs=1Meg b0=0.55 b1=-0.5 a1=-1\n\
         R1 q out 1k\nC1 out 0 10n\nR2 out 0 9k",
    );
    assert_close(op(&looped, "out"), 1.0, 1e-6, "the regulated output");
}

/// Phase is `2π·Kvco` times the integral of the control voltage: `K/(jf)` in
/// ac, a straight ramp under a constant control voltage, and zero at the
/// operating point whatever the control voltage is.
#[test]
fn a_phase_domain_vco_integrates_its_control_voltage() {
    let netlist = deck(
        "phase_vco",
        "V1 c 0 DC 0.5 AC 1\nX1 c p phase_vco kvco=2Meg\nR1 p 0 1k",
    );
    assert_close(
        op(&netlist, "p"),
        0.0,
        1e-12,
        "the phase at the operating point",
    );

    let frequencies = [1.0, 1e3, 1e6];
    for (&frequency, actual) in frequencies.iter().zip(ac(&netlist, &frequencies, "p")) {
        let expected = Complex64::new(0.0, -2e6 / frequency);
        assert_complex(actual, expected, 1e-9, "2 pi K over s");
    }

    let run = tran(&netlist, 10e-6, 0.1e-6);
    for (&time, &phase) in run.time.iter().zip(wave(&run, "p")) {
        // The integral of a constant is exact in every integration rule.
        let expected = std::f64::consts::TAU * 2e6 * 0.5 * time;
        assert_close(
            phase,
            expected,
            expected * 1e-9,
            "the phase of a constant offset",
        );
    }
}

/// The phase noise is the one the data sheet gives: `pn` at `fpn`, 20 dB lower
/// each decade out, and 30 dB a decade inside the flicker corner. The density
/// a noise analysis reports is twice the single-sideband level.
#[test]
fn a_phase_domain_vco_has_the_phase_noise_it_is_given() {
    let netlist = deck(
        "phase_vco",
        "V1 c 0 DC 0 AC 1\nX1 c p phase_vco kvco=1Meg pn=-100 fpn=100k fc=10k\nR1 p 0 1k",
    );
    let sideband = |frequency: f64| {
        let white = 1e-10 * (1e5 / frequency).powi(2);
        10.0 * (white * (1.0 + 1e4 / frequency) / (1.0 + 1e4 / 1e5)).log10()
    };
    assert_close(
        sideband(1e5),
        -100.0,
        1e-9,
        "the level the oracle is anchored at",
    );

    let frequencies = [10.0, 100.0, 1e5, 1e8, 1e9];
    let measured = noise(&netlist, &frequencies, "p", "V1")
        .iter()
        .map(|point| 10.0 * (point.output_noise_density / 2.0).log10())
        .collect::<Vec<_>>();
    for (&frequency, &level) in frequencies.iter().zip(&measured) {
        assert_close(
            level,
            sideband(frequency),
            1e-6,
            "single-sideband phase noise in dBc/Hz",
        );
    }
    // Far inside the corner and far outside it the decade slopes are bare; what
    // is left of the other part a decade in is 10·log10 of 1 + f/fc.
    assert_close(
        measured[0] - measured[1],
        30.0,
        0.05,
        "flicker slope per decade",
    );
    assert_close(
        measured[3] - measured[4],
        20.0,
        0.001,
        "white slope per decade",
    );
}

/// In a loop with a proportional phase detector the oscillator follows its
/// reference as a one-pole low-pass at `Kd·Kvco` and its own noise is high-pass
/// filtered at the same frequency.
#[test]
fn a_loop_of_phase_domain_parts_filters_as_a_phase_locked_loop() {
    // 0.1 V per radian into 1 MHz per volt closes the loop at 100 kHz.
    let netlist = deck(
        "phase_vco",
        "Vref r 0 DC 0 AC 1\nEpd c 0 r p 0.1\n\
         X1 c p phase_vco kvco=1Meg pn=-100 fpn=100k fc=0\nR1 p 0 1k",
    );
    let corner = 1e5;
    let frequencies = [1e2, 1e5, 1e7];
    let transfer = ac(&netlist, &frequencies, "p");
    let noise = noise(&netlist, &frequencies, "p", "Vref");
    for ((&frequency, transfer), noise) in frequencies.iter().zip(transfer).zip(noise) {
        let expected = Complex64::new(1.0, frequency / corner).inv();
        assert_complex(
            transfer,
            expected,
            1e-9,
            "the reference's path to the output",
        );
        // Open-loop noise 2e-10·(1e5/f)², times |jf/corner / (1 + jf/corner)|².
        let expected = 2e-10 / (1.0 + (frequency / corner).powi(2));
        assert_close(
            noise.output_noise_density,
            expected,
            expected * 1e-9,
            "the oscillator's noise inside the loop",
        );
    }
}

/// A deck places a shipped module by its library name with no source line,
/// at the top level and inside a subcircuit. The names its source uses stay
/// the deck's own: a module the deck loads may be called `zfilter` too, and a
/// subcircuit the deck defines under the library name is the one it runs.
#[test]
fn a_deck_places_a_library_module_by_name() {
    let path = std::env::temp_dir().join(format!("rspice-own-zfilter-{}.va", std::process::id()));
    std::fs::write(
        &path,
        "`include \"disciplines.vams\"\nmodule zfilter(p, q);\ninput p; output q; \
         electrical p, q;\nanalog V(q) <+ 3 * V(p);\nendmodule\n",
    )
    .expect("the module is written");
    let source = path.display().to_string().replace('\\', "/");
    let placed = format!(
        "* placed by name\n.va \"{source}\"\nV1 in 0 2\n\
         X1 in top RSPICE_FN_ZFILTER b0=0.2\nX2 in inner stage\nX3 in own zfilter\n\
         .subckt stage a b\nX1 a b rspice_fn_zfilter b0=0.4\n.ends\n\
         R1 top 0 1k\nR2 inner 0 1k\nR3 own 0 1k\n.end\n"
    );
    let netlist = Netlist::parse(&placed).expect("the deck parses");
    assert_close(op(&netlist, "top"), 4.0, 1e-9, "a gain of 0.2/0.1");
    assert_close(op(&netlist, "inner"), 8.0, 1e-9, "a gain of 0.4/0.1");
    assert_close(op(&netlist, "own"), 6.0, 1e-9, "the deck's own module");
    std::fs::remove_file(&path).ok();

    let redefined = Netlist::parse(
        "* the deck's own part\nV1 in 0 2\nX1 in q RSPICE_FN_ZFILTER\n\
         .subckt RSPICE_FN_ZFILTER a b\nE1 b 0 a 0 7\n.ends\nR1 q 0 1k\n.end\n",
    )
    .expect("the deck parses");
    assert!(redefined.veriloga_includes.is_empty());
    assert_close(op(&redefined, "q"), 14.0, 1e-9, "the deck's subcircuit");
}
