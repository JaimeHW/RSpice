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
