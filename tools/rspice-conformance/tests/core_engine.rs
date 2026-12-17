//! Public-API controls shared with the CLI replay in testdata/core-engine.
use rspice_core::NoAbort;
use rspice_core::engine::Engine;
use rspice_core::netlist::{AnalysisCommand, DcSweepSpec, Netlist};

const FIXTURES: &str = include_str!("../testdata/core-engine/fixtures.txt");

fn deck(name: &str) -> Netlist {
    let text = FIXTURES
        .split("@@ ")
        .filter_map(|part| part.split_once('\n'))
        .find_map(|(file, contents)| (file.trim_end() == name).then_some(contents))
        .expect("audit fixture");
    Netlist::parse(text).expect("audit fixture parses")
}

fn check_sweep(name: &str, node: &str, coordinates: &[f64], expected: &[f64]) {
    let netlist = deck(name);
    let [
        AnalysisCommand::Dc {
            source,
            start,
            stop,
            step,
            sweep2,
            ..
        },
    ] = netlist.analyses.as_slice()
    else {
        panic!("{name}: expected one .dc");
    };
    let points = Engine::default()
        .run_dc_sweep2_spec_with_report_and_abort(
            &netlist,
            source,
            &DcSweepSpec::linear(*start, *stop, *step),
            sweep2.as_ref(),
            &NoAbort,
        )
        .expect("sweep solves");
    assert_eq!(points.len(), expected.len());
    assert_eq!(points.len(), coordinates.len());
    for ((point, &coordinate), &target) in points.iter().zip(coordinates).zip(expected) {
        assert_eq!(point.sweep_value, coordinate);
        let voltage = point.result.try_voltage_named(node).expect("node voltage");
        assert!(
            (voltage - target).abs() <= 1e-10_f64.max(1e-5 * target.abs()),
            "{name} {source}={coordinate}: {voltage} expected {target}"
        );
    }
}

#[test]
fn nested_resistance_then_voltage() {
    check_sweep(
        "dc2R.cir",
        "out",
        &[1000., 2000., 1000., 2000.],
        &[0.5, 1. / 3., 1., 2. / 3.],
    );
}

#[test]
fn nested_voltage_then_resistance() {
    check_sweep(
        "dc2Rswap.cir",
        "out",
        &[1., 2., 1., 2.],
        &[0.5, 1., 1. / 3., 2. / 3.],
    );
}

#[test]
fn dc_temperature_reaches_both_folded_and_behavioral_expressions() {
    let temperatures = [20., 30., 40.];
    for node in ["in", "out"] {
        check_sweep("dctemp.cir", node, &temperatures, &temperatures);
    }
}

#[test]
fn multiplied_current_sweep() {
    check_sweep("dcm.cir", "a", &[0., 0.001, 0.002], &[0., 4., 8.]);
}

#[test]
fn multiplied_operating_point() {
    let op = Engine::default()
        .run_dc_op(&deck("dcmop.cir"))
        .expect("operating point");
    assert!((op.try_voltage_named("a").unwrap() - 8.).abs() < 1e-10);
}
