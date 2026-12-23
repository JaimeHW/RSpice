//! A behavioral source's `sdt` in the small-signal analyses. About an
//! operating point an integral answers by `1/(jw)` of its input, so every
//! gain here has a closed form.

use num_complex::Complex64;
use rspice_core::analysis::stb::StbConfig;
use rspice_core::constants::K_BOLTZMANN;
use rspice_core::{Engine, Netlist, NoAbort};
use std::f64::consts::TAU;

/// An algebraic network of a few unit-scale rows: its solution carries a
/// handful of roundings of the gain itself.
const ROUNDING: f64 = 64.0 * f64::EPSILON;

fn deck(body: &str) -> Netlist {
    Netlist::parse(&format!("* integrals\n{body}\n.end\n")).expect("deck parses")
}

fn voltage(result: &rspice_core::analysis::ac::AcResult, node: &str) -> Complex64 {
    let index = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .expect("node is saved");
    result.voltages[index]
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn sdt_answers_a_small_signal_by_its_integral() {
    let netlist = deck(
        "VA a 0 0.5 AC 1\n\
         VS a s 0\n\
         RS s 0 1\n\
         B1 one 0 V=sdt(1k*V(a))\n\
         B2 nested 0 V=2*V(a)+sdt(1k*V(a)+sdt(4meg*V(a)))\n\
         B3 sine 0 V=sin(6.283185307179586*sdt(1k*V(a)))\n\
         B4 product 0 V=V(a)*sdt(1k*V(a))\n\
         B5 0 current I=sdt(I(VS))\n\
         B6 forced 0 V=sdt(1k*V(a))+spice_sin(0,1,1k)\n\
         B7 phase 0 V=sin(6.283185307179586*idtmod(1k*V(a),0.2,1))\n\
         R1 one 0 1k\n\
         R2 nested 0 1k\n\
         R3 sine 0 1k\n\
         R4 product 0 1k\n\
         R5 current 0 1k\n\
         R6 forced 0 1k\n\
         R7 phase 0 1k",
    );
    let frequencies = [1.0, 100.0, 1e6];
    let results = Engine::default().run_ac(&netlist, &frequencies).unwrap();
    for (result, frequency) in results.iter().zip(frequencies) {
        let integral = Complex64::new(0.0, TAU * frequency).inv();
        for (node, expected) in [
            ("one", 1e3 * integral),
            ("nested", 2.0 + 1e3 * integral + 4e6 * integral * integral),
            ("sine", TAU * 1e3 * integral),
            ("product", 0.5 * 1e3 * integral),
            ("current", 1e3 * integral),
            // `spice_sin` has no analytic partial for the integral, so this
            // source is differenced there: about 0, where the difference of
            // `z + 0` over the step is exact.
            ("forced", 1e3 * integral),
            // Between two wraps a phase moves as its integral does.
            ("phase", (TAU * 0.2).cos() * TAU * 1e3 * integral),
        ] {
            let gain = voltage(result, node);
            assert!(
                (gain - expected).norm() <= ROUNDING * expected.norm(),
                "{node} at {frequency} Hz: {gain}, expected {expected}"
            );
        }
    }
}

/// `V(o) = wc * sdt(V(in) - V(o))` is a first-order low-pass filter with its
/// pole at `wc`; a 1 kOhm resistor at its input is the only noise.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn sdt_filters_noise() {
    let netlist = deck(
        "V1 in 0 0 AC 1\n\
         R1 in x 1k\n\
         B1 o 0 V=1e4*sdt(V(x)-V(o))\n\
         RL o 0 1k noisy=0",
    );
    let frequencies = [100.0, 1e4 / TAU, 1e5];
    let results = Engine::default()
        .run_noise_named_with_input_source_and_abort(
            &netlist,
            "o",
            None,
            "V1",
            &frequencies,
            300.15,
            &NoAbort,
        )
        .unwrap();
    for (result, frequency) in results.iter().zip(frequencies) {
        let gain = (1.0 + (TAU * frequency / 1e4).powi(2)).recip();
        let expected = 4.0 * K_BOLTZMANN * 300.15 * 1e3 * gain;
        assert!(
            (result.output_noise_density - expected).abs() <= ROUNDING * expected,
            "{frequency} Hz: {} V^2/Hz, expected {expected}",
            result.output_noise_density
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn sdt_is_the_loop_gain_of_an_integrating_loop() {
    let netlist = deck(
        "B1 o 0 V=-1e4*sdt(V(f)-1)\n\
         RL o 0 1k\n\
         VPROBE o f 0\n\
         RF f 0 1k",
    );
    let config = StbConfig::new()
        .with_sweep(10.0, 1e5, 5)
        .with_probe("VPROBE");
    let analysis = Engine::default().run_stb(&netlist, config).unwrap();
    for (&frequency, &gain) in analysis.frequencies.iter().zip(&analysis.loop_gains) {
        let expected = 1e4 / Complex64::new(0.0, TAU * frequency);
        assert!(
            (gain - expected).norm() <= ROUNDING * expected.norm(),
            "{frequency} Hz: {gain}, expected {expected}"
        );
    }
}

/// An integral of a constant answers nothing at any frequency.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn the_gain_of_an_integral_at_zero_frequency_is_refused_by_name() {
    let run = |source: &str| {
        let netlist = deck(&format!("VA a 0 0.5 AC 1\nB7 y 0 V={source}\nR1 y 0 1k"));
        Engine::default().run_ac(&netlist, &[0.0])
    };
    let error = run("sdt(V(a))").unwrap_err().to_string();
    assert!(error.contains("'B7' is infinite at 0 Hz"), "{error}");
    let held = run("3*V(a)+sdt(5)").unwrap();
    assert_eq!(voltage(&held[0], "y"), Complex64::new(3.0, 0.0));
}
