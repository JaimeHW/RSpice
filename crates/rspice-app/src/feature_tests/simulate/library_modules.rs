//! The parts whose circuit is a shipped Verilog-A module, worked from the
//! window: each is found on the shelf, placed, given a value in the
//! inspector and run, and runs the same once the project is saved and
//! reopened.

use rspice_app_state::state::SimulationRun;

use crate::feature_tests::engineer::Engineer;

/// The last value of `V(node)` in `run`.
fn ends_at(run: &SimulationRun, node: &str) -> f64 {
    let wave = run
        .analyses
        .iter()
        .flat_map(|analysis| &analysis.waveforms)
        .find(|wave| wave.name.eq_ignore_ascii_case(&format!("V({node})")))
        .unwrap_or_else(|| panic!("no V({node}) in the run"));
    let last = wave.y.read_whole().expect("its samples").len() - 1;
    wave.y.sample(last).expect("a last sample")
}

#[test]
fn parts_with_a_verilog_a_module_are_placed_edited_run_and_reopened() {
    let mut e = Engineer::new_project("modules");
    e.top_sheet();
    let source = e.place(
        "voltage source",
        "Voltage Source",
        (100, 100),
        &[("Name", "v1"), ("DC voltage, V", "5")],
    );
    e.connect(&source, &["in", "0"]);
    let mux = e.place(
        "analog switch",
        "Analog Multiplexer",
        (350, 150),
        &[("On resistance, \u{3a9}", "300")],
    );
    e.connect(&mux, &["in", "0", "0", "0", "0", "0", "in", "d"]);
    let load = e.place(
        "resistor",
        "Resistor",
        (600, 100),
        &[("Resistance, \u{3a9}", "100")],
    );
    e.connect(&load, &["d", "0"]);
    let vco = e.place(
        "pll",
        "Phase-Domain VCO",
        (350, 350),
        &[("Tuning gain, Hz/V", "1k")],
    );
    e.connect(&vco, &["in", "phase"]);
    let filter = e.place(
        "biquad",
        "Sampled Filter",
        (350, 450),
        &[("Numerator b0", "0.2")],
    );
    e.connect(&filter, &["in", "held"]);
    let between = e.place(
        "resistor",
        "Resistor",
        (600, 400),
        &[("Resistance, \u{3a9}", "1k")],
    );
    e.connect(&between, &["phase", "held"]);
    e.transient("100n", "10.5u");

    // S0 through 300 Ohm into 100 Ohm, the three open switches' nanosiemens
    // beside it; 2 pi times 1 kHz/V times 5 V times 10.5 us; and the eleven
    // samples from 0 to 10 us of a filter that settles at 5 V times
    // 0.2/(1 - 0.9).
    let expected = [
        ("d", 5.0 / 300.0 / (1.0 / 300.0 + 0.01 + 3e-9)),
        ("phase", std::f64::consts::TAU * 1e3 * 5.0 * 1.05e-5),
        ("held", 10.0 * (1.0 - 0.9_f64.powi(11))),
    ];
    let first = e.run();
    for (node, volts) in expected {
        let found = ends_at(&first, node);
        assert!(
            (found - volts).abs() <= 1e-6 * volts,
            "V({node}) is {found}, not {volts}"
        );
    }

    e.replay.app = e.reopened();
    e.step(Vec::new());
    e.top_sheet();
    let again = e.run();
    for (node, _) in expected {
        assert_eq!(
            ends_at(&again, node),
            ends_at(&first, node),
            "V({node}) after the project is reopened"
        );
    }
}
