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
fn inductor_shunts_span_the_external_terminals() {
    let engine = Engine::default();
    let op = engine.run_dc_op(&deck("ind_dc.cir")).unwrap();
    assert!((op.try_voltage_named("out").unwrap() - 1. / 3.).abs() < 1e-10);
    assert!((op.branch_current_named("V1").unwrap() + 1. / 15.).abs() < 1e-10);
    let explicit = Netlist::parse(
        "explicit parasitics\nV1 in 0 AC 1\nR1 in out 10\nRs out x 10\n\
         L1 x 0 1n Rser=0\nRp out 0 10\nCp out 0 1n\n.end\n",
    )
    .unwrap();
    compare_ac(&deck("par_topo.cir"), &explicit, &[10., 1e9]);
}

fn compare_ac(actual: &Netlist, reference: &Netlist, frequencies: &[f64]) {
    let response = |netlist| {
        Engine::default()
            .run_ac(netlist, frequencies)
            .unwrap()
            .into_iter()
            .map(|p| {
                let out = p.node_names.iter().position(|name| name == "OUT").unwrap();
                let input = p.branch_names.iter().position(|name| name == "V1").unwrap();
                (p.voltages[out], p.currents[input])
            })
            .collect::<Vec<_>>()
    };
    let a = response(actual);
    let b = response(reference);
    assert_eq!(a.len(), frequencies.len());
    assert_eq!(a.len(), b.len());
    for ((v, i), (v_ref, i_ref)) in a.into_iter().zip(b) {
        assert!((v - v_ref).norm() < 1e-9);
        assert!((i - i_ref).norm() < 1e-9);
    }
}

#[test]
fn an_authored_node_cannot_short_a_private_series_node() {
    let circuit =
        Netlist::parse("collision\nV1 a 0 1\nL1 a 0 1m Rser=10\nR1 L1#SER 0 1k\n.end\n").unwrap();
    let error = rspice_core::netlist::flatten_netlist(&circuit).unwrap_err();
    assert!(error.to_string().contains("L1#SER"), "{error}");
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
