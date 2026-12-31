//! Terminal measurements of the named Diotec rectifiers. Limits and curves
//! are on page 2 of the 1N5817 (2026-03-20) and 1N5820 (2026-04-02)
//! series sheets. Temperatures are junction temperatures.

use rspice_core::analysis::transient::TransientResult;
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;

fn deck(body: &str) -> Netlist {
    Netlist::parse(&format!("* rectifier fixture\n{body}\n.end\n")).unwrap()
}

fn engine(celsius: f64) -> Engine {
    Engine::new(SimulationConfig {
        temperature: celsius + 273.15,
        ..SimulationConfig::default()
    })
}

fn forward(part: &str, celsius: f64, amps: f64) -> f64 {
    let net = deck(&format!("I1 0 a {amps}\nD1 a 0 {part}\n.op"));
    engine(celsius)
        .run_dc_op(&net)
        .unwrap()
        .try_voltage_named("a")
        .unwrap()
}

fn leakage(part: &str, celsius: f64, volts: f64) -> f64 {
    let net = deck(&format!("V1 a 0 -{volts}\nD1 a 0 {part}\n.op"));
    engine(celsius)
        .run_dc_op(&net)
        .unwrap()
        .branch_current_named("v1")
        .unwrap()
}

fn near(actual: f64, target: f64, allowance: f64) {
    assert!(
        (actual - target).abs() <= allowance,
        "got {actual:e}, expected {target:e} ± {allowance:e}"
    );
}

#[test]
fn maximum_forward_drop_and_rated_reverse_leakage() {
    for (name, current, max_vf, vr, cold_limit, hot_limit) in [
        ("1N5817", 3., 0.75, 20., 1e-3, 10e-3),
        ("1N5818", 3., 0.875, 30., 1e-3, 10e-3),
        ("1N5819", 3., 0.90, 40., 1e-3, 10e-3),
        ("1N5820", 9.4, 0.85, 20., 2e-3, 20e-3),
        ("1N5821", 9.4, 0.90, 30., 2e-3, 20e-3),
        ("1N5822", 9.4, 0.95, 40., 2e-3, 20e-3),
    ] {
        let v = forward(name, 25., current);
        assert!(v > 0. && v < max_vf, "{name} at {current} A: {v} V");
        for (temp, limit) in [(25., cold_limit), (100., hot_limit)] {
            let i = leakage(name, temp, vr);
            assert!(
                i > 0. && i < limit,
                "{name} at {temp} C and {vr} V reverse: {i} A"
            );
        }
    }
}

#[test]
fn typical_forward_curves_track_current_at_25_c() {
    // Voltages read from the log-current plots. Allow for line width and
    // interpolation. The Schottky sheets have no hot forward curves.
    for (name, volts) in [
        ("1N5817", [0.3295, 0.4255, 0.5329, 0.5835, 0.6716, 0.7173]),
        ("1N5818", [0.3529, 0.4699, 0.5957, 0.6533, 0.7524, 0.8051]),
        ("1N5819", [0.3709, 0.5015, 0.6449, 0.7105, 0.8260, 0.8924]),
        ("1N5820", [0.4720, 0.5449, 0.6228, 0.6589, 0.7220, 0.7538]),
        ("1N5821", [0.5008, 0.5854, 0.6760, 0.7177, 0.7908, 0.8282]),
        ("1N5822", [0.5286, 0.6202, 0.7204, 0.7675, 0.8505, 0.8932]),
    ] {
        for (amps, vf) in [0.02, 0.1, 0.5, 1., 3., 5.].into_iter().zip(volts) {
            near(forward(name, 25., amps), vf, 0.006);
        }
    }
}

#[test]
fn reverse_capacitance_from_terminal_admittance() {
    // Diotec gives a single typical value at 4 V. Use a 1 MHz small signal.
    for name in ["1N5817", "1N5818", "1N5819", "1N5820", "1N5821", "1N5822"] {
        let net = deck(&format!(
            "V1 a 0 -4 AC 1\nD1 a 0 {name}\n.ac lin 1 1Meg 1Meg"
        ));
        let ac = engine(25.).run_ac(&net, &[1e6]).unwrap();
        let c = -ac[0].currents[0].im / (std::f64::consts::TAU * 1e6);
        near(c * 1e12, 80., 1.);
    }
}

fn transient(body: &str, stop: f64, step: f64) -> TransientResult {
    let net = deck(&format!("{body}\n.tran {step} {stop} 0 {step}"));
    let sim = engine(25.);
    let result = sim.run_tran(&net, stop, step).unwrap();
    assert_eq!(sim.convergence_quality().force_accepted_points, 0);
    near(*result.time.last().unwrap(), stop, step * 1e-5);
    result
}

// Integrate on the adaptive time grid, clipping the first interval to the
// measurement window. A sample average would overweight switching edges.
fn output(t: &TransientResult, start: f64) -> (f64, f64) {
    let v = t.try_voltage_waveform_named("out").unwrap();
    let mut area = 0.;
    let mut low = f64::INFINITY;
    let mut high = f64::NEG_INFINITY;
    for (times, volts) in t.time.windows(2).zip(v.windows(2)) {
        if times[1] <= start {
            continue;
        }
        let dt = times[1] - times[0].max(start);
        let left = volts[1] + (volts[0] - volts[1]) * dt / (times[1] - times[0]);
        area += (left + volts[1]) * 0.5 * dt;
        low = low.min(left).min(volts[1]);
        high = high.max(left).max(volts[1]);
    }
    (area / (t.time.last().unwrap() - start), high - low)
}

#[test]
fn schottky_freewheels_in_a_100_khz_buck() {
    for (name, mean, ripple) in [
        ("1N5817", 4.998, 0.0401),
        ("1N5818", 4.965, 0.0403),
        ("1N5819", 4.939, 0.0405),
        ("1N5820", 4.948, 0.0404),
        ("1N5821", 4.920, 0.0406),
        ("1N5822", 4.895, 0.0407),
    ] {
        check_buck(name, mean, ripple);
    }
}

fn check_buck(name: &str, expected_mean: f64, expected_ripple: f64) {
    // Conductance ramps from 1 µS to 20 S in 100 ns. An instantaneous
    // switch instead forces an impulse through the junction capacitance.
    let t = transient(
        &format!(
            "Vin in 0 12
Vgate g 0 PULSE(0 5 1u 100n 100n 4.4u 10u)
Bswitch in sw I={{V(in,sw)*1e-6*exp(3.3622485663*V(g))}}
Rw sw winding 0.1
L1 winding out 100u
Vd 0 anode 0
D1 anode sw {name}
Rload out 0 10
Resr out cap 0.05
C1 cap 0 10u"
        ),
        2e-3,
        100e-9,
    );
    let (mean, ripple) = output(&t, 1.9e-3);
    near(mean, expected_mean, 0.010);
    near(ripple, expected_ripple, 0.002);
    let i = t.try_branch_current_waveform_named("vd").unwrap();
    let window = &i[t.time.partition_point(|&s| s < 1.9e-3)..];
    assert!(window.iter().all(|&x| x > -0.5 && x < 0.7));
    assert!(window.iter().any(|&x| x > 0.6));
}
