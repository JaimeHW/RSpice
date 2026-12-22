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
