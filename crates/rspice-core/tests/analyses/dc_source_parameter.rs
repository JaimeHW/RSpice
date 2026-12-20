use std::sync::Arc;

use rspice_core::{Engine, Netlist, config::PhaseTimings, engine::SimulationConfig};

fn engine() -> (Engine, Arc<PhaseTimings>) {
    let timings = Arc::new(PhaseTimings::default());
    (
        Engine::new(SimulationConfig {
            phase_timings: Some(timings.clone()),
            ..Default::default()
        }),
        timings,
    )
}

#[test]
fn a_parameter_driving_a_ladder_reuses_the_linear_circuit() {
    let mut text = "* linear parameter\n.param drive=1\nV1 x0 0 {drive}\n".to_string();
    for n in 1..=128 {
        text.push_str(&format!("R{n} x{} x{n} 1k\n", n - 1));
    }
    text.push_str("RL x128 0 1k\n.save V(x128)\n.dc drive 0 2 0.01\n.end");
    let deck = Netlist::parse(&text).unwrap();
    let (engine, timings) = engine();
    let points = engine.run_dc_sweep(&deck, "drive", 0., 2., 0.01).unwrap();
    let builds = timings.take().circuit_builds;
    assert_eq!(points.len(), 201);
    let direct = engine.run_dc_sweep(&deck, "V1", 0., 2., 0.01).unwrap();
    for ((v, p), (w, q)) in points.iter().zip(&direct) {
        assert_eq!(v, w);
        let out = p.try_voltage_named("x128").unwrap();
        assert_eq!(out, q.try_voltage_named("x128").unwrap());
        assert!((out - v / 129.).abs() < 1e-12);
    }
    assert!(builds <= 2, "{builds} circuit builds");
}

#[test]
fn descending_current_coordinates_keep_the_parameter_axis_and_multiplicity() {
    let deck=Netlist::parse(
        "* transformed current\n.param drive=1\nI1 0 x {2m*drive-1m} M=3\nR1 x 0 1k\n.dc drive 1 -1 -.25\n.end"
    ).unwrap();
    let (engine, timings) = engine();
    let points = engine.run_dc_sweep(&deck, "drive", 1., -1., -0.25).unwrap();
    let builds = timings.take().circuit_builds;
    assert_eq!(points.len(), 9);
    for (i, (value, result)) in points.iter().enumerate() {
        assert_eq!(*value, 1. - i as f64 * 0.25);
        let current = (2e-3 * value - 1e-3) * 3.;
        assert!((result.try_voltage_named("x").unwrap() - current * 1e3).abs() < 1e-10);
        assert!((result.try_dc_observable_named("I(I1)").unwrap() - current).abs() < 1e-12);
    }
    assert!(builds <= 2, "{builds} circuit builds");
}

#[test]
fn a_changing_current_multiplier_falls_back_to_point_builds() {
    let deck=Netlist::parse(
        "* changing copies\n.param copies=1\nI1 0 x 1m M={copies}\nR1 x 0 1k\n.dc copies 1 4 1\n.end"
    ).unwrap();
    let (engine, timings) = engine();
    let points = engine.run_dc_sweep(&deck, "copies", 1., 4., 1.).unwrap();
    assert_eq!(points.len(), 4);
    assert!(timings.take().circuit_builds >= 4);
    for (copies, op) in points {
        assert!((op.try_voltage_named("x").unwrap() - copies).abs() < 1e-10);
        assert!((op.try_dc_observable_named("I(I1)").unwrap() - copies * 1e-3).abs() < 1e-12);
    }
}

#[test]
fn nested_transformed_parameter_preserves_saves_and_outer_coordinates() {
    use rspice_core::netlist::{DcSecondSweep, DcSweepSpec};
    let deck = Netlist::parse(
        "* nested parameter\n.param drive=1\nV1 top mid {2*drive+1}\nV2 mid 0 0\nR1 top 0 1k\n\
         .save I(R1)\n.dc drive 1 -1 -0.25 V2 -1 1 1\n.end",
    )
    .unwrap();
    let (engine, timings) = engine();
    let points = engine
        .run_nested_dc_sweep_spec_keeping_saves_with_report_and_abort(
            &deck,
            "drive",
            &DcSweepSpec::linear(1., -1., -0.25),
            &[DcSecondSweep::linear("V2".into(), -1., 1., 1.)],
            &rspice_core::NoAbort,
        )
        .unwrap();
    assert_eq!(points.len(), 27);
    let builds = timings.take().circuit_builds;
    assert!(builds <= 6, "{builds} builds");
    for (index, point) in points.iter().enumerate() {
        let outer = (index / 9) as f64 - 1.;
        let drive = 1. - (index % 9) as f64 * 0.25;
        assert_eq!(point.sweep_value, drive);
        let want = 2. * drive + 1. + outer;
        assert!((point.result.try_voltage_named("top").unwrap() - want).abs() < 1e-12);
        assert!(
            (point.result.try_dc_observable_named("I(R1)").unwrap() - want * 1e-3).abs() < 1e-12
        );
    }
}
