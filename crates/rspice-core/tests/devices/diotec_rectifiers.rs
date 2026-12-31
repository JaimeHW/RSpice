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
fn schottky_pulse_curves_include_both_ends_of_each_trace() {
    // Typical forward voltage at 25 C. Each pair is (A, V). The upper
    // endpoints are isolated pulses, not continuous ratings. 5.25 mV
    // is less than half the narrowest printed stroke at fixed current.
    let mut errors = Vec::new();
    for (part, pairs) in [
        (
            "1N5817",
            &[
                (0.010151, 0.29332),
                (7., 0.75006),
                (10., 0.78895),
                (15., 0.84435),
                (16.43159, 0.86067),
            ][..],
        ),
        (
            "1N5818",
            &[
                (0.010196, 0.30736),
                (7., 0.84537),
                (8., 0.86479),
                (8.87823, 0.88468),
            ],
        ),
        (
            "1N5819",
            &[(0.010015, 0.31862), (5.3, 0.90238), (5.54871, 0.91083)],
        ),
        (
            "1N5820",
            &[
                (0.0104294, 0.44345),
                (9.4, 0.79635),
                (12., 0.81393),
                (15., 0.83033),
                (20., 0.85285),
                (35., 0.90228),
                (50., 0.93875),
                // At the top of this trace the 1 V tick lies just below
                // 1 V on an axis interpolated from the two plot borders.
                (70., 0.98187),
                (78.60153, 0.99905),
                (78.60, 1.0),
                (78.600415, 1.0),
            ],
        ),
        (
            "1N5821",
            &[
                (0.0100001, 0.46450),
                (9.4, 0.87812),
                (12., 0.89866),
                (15., 0.91825),
                (20., 0.94534),
                (35., 1.00487),
                (50., 1.05110),
                (52.35527, 1.05743),
            ],
        ),
        (
            "1N5822",
            &[
                (0.0100001, 0.49110),
                (9.4, 0.95182),
                (12., 0.97626),
                (15., 0.99984),
                (20., 1.03276),
                (30., 1.08596),
                (36.48360, 1.11541),
            ],
        ),
    ] {
        for &(amps, volts) in pairs {
            let actual = forward(part, 25., amps);
            if !actual.is_finite() || (actual - volts).abs() > 0.00525 {
                errors.push(format!("{part} at {amps} A: {actual:.6} V vs {volts} V"));
            }
        }
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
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
fn schottky_charges_a_reservoir_on_a_single_connection() {
    // Single pulse, fixed 25 C. Integrate 100 uF dV/dt = I - V/100
    // with 0.36 I + VF(I) = Vin - V, using the digitized VF curves.
    // A 5.25 mV shift can move V by up to 5.25 mV and I by twice
    // that divided by 0.36 ohm. Round up for interpolation and turn-on.
    for (part, points) in [
        (
            "1N5820",
            [(0.58127, 29.2595), (6.14974, 13.9592), (10.49691, 2.2193)],
        ),
        (
            "1N5821",
            [(0.57442, 29.0055), (6.09850, 13.8627), (10.42785, 2.2282)],
        ),
        (
            "1N5822",
            [(0.56796, 28.7559), (6.05016, 13.7762), (10.36669, 2.2388)],
        ),
    ] {
        for step in [100e-9, 20e-9] {
            let result = transient(
                &format!(
                    "Vplug in 0 PWL(0 0 2u 12 110u 12)
Rsrc in a 0.36
D1 a cap {part}
C1 cap 0 100u
Rload cap 0 100"
                ),
                102e-6,
                step,
            );
            let t = &result.time;
            let v = result.try_voltage_waveform_named("cap").unwrap();
            let i = result.try_branch_current_waveform_named("vplug").unwrap();
            for (time, (volts, amps)) in [3e-6, 30e-6, 100e-6].into_iter().zip(points) {
                let j = t.partition_point(|&x| x < time);
                let f = (time - t[j - 1]) / (t[j] - t[j - 1]);
                let sample = |x: &[f64]| x[j - 1] + f * (x[j] - x[j - 1]);
                near(sample(v), volts, 0.006);
                near(-sample(i), amps, 0.030);
            }
        }
    }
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

// Diotec 1N4001 ... 1N4007, 2026-03-19. The reverse-current chart
// uses a fraction of each part's VRRM, while the Cj chart is in volts.
const STANDARD: [(&str, f64); 7] = [
    ("1N4001", 50.),
    ("1N4002", 100.),
    ("1N4003", 200.),
    ("1N4004", 400.),
    ("1N4005", 600.),
    ("1N4006", 800.),
    ("1N4007", 1000.),
];

#[test]
fn standard_rectifier_limits_at_rated_bias() {
    for (part, rating) in STANDARD {
        let vf = forward(part, 25., 1.);
        assert!(vf > 0. && vf <= 1.1, "{part}: {vf} V");
        for (temp, limit) in [(25., 5e-6), (100., 50e-6)] {
            let current = leakage(part, temp, rating);
            assert!(
                current > 0. && current <= limit,
                "{part} at {temp} C and {rating} V: {current} A"
            );
        }
    }
}

#[test]
fn standard_rectifier_typical_curves() {
    for (part, rating) in STANDARD {
        // Forward voltage is read at a fixed junction temperature.
        // Currents above 1 A represent pulses, with no self-heating.
        for (amps, room, hot) in [
            (0.02, 0.783, 0.715),
            (0.1, 0.850, 0.795),
            (0.5, 0.925, 0.879),
            (1., 0.964, 0.922),
            (3., 1.044, 1.005),
            (10., 1.234, 1.194),
            (20., 1.423, 1.383),
        ] {
            near(forward(part, 25., amps), room, 0.012);
            near(forward(part, 125., amps), hot, 0.012);
        }
        // Mid-curve anchors. At 150 C the fit is less accurate,
        // particularly at the ends of the plotted range.
        for (temp, ua, tolerance) in [(25., 0.0914, 0.005), (100., 3.89, 0.2), (150., 120., 14.)] {
            near(leakage(part, temp, rating * 0.5) * 1e6, ua, tolerance);
        }
        // The 4 V table value is 15 pF, with the plot near 14.2 pF.
        // Check the low-bias slope as well as the nominal point.
        for (bias, pf, tolerance) in [
            (0.1, 32.9, 2.5),
            (0.2, 29.56, 1.1),
            (0.5, 24.86, 1.4),
            (1., 21.38, 1.4),
            (4., 14.22, 0.43),
            (4., 15., 0.9),
            (10., 9.27, 0.5),
            (50., 4.68, 0.33),
        ] {
            let net = deck(&format!(
                "V1 a 0 -{bias} AC 1\nD1 a 0 {part}\n.ac lin 1 1Meg 1Meg"
            ));
            let ac = engine(25.).run_ac(&net, &[1e6]).unwrap();
            let c = -ac[0].currents[0].im / (std::f64::consts::TAU * 1e6);
            near(c * 1e12, pf, tolerance);
        }
    }
}

fn recovery_measurement(
    part: &str,
    resistance: f64,
    low: f64,
    edge: f64,
    start: f64,
    stop: f64,
    step: f64,
) -> (f64, f64) {
    // A 0.5 A initial forward current and an actual 1 A reverse peak,
    // with recovery measured from zero to the return through 0.25 A.
    // Source impedance, edge times and drive levels are fixture choices.
    let high = 0.5 * resistance + forward(part, 25., 0.5);
    let result = transient(
        &format!(
            "V1 src 0 PULSE({high} {low} {start} {edge} {edge} 15u 30u)\n\
         R1 src a {resistance}\nD1 a 0 {part}"
        ),
        stop,
        step,
    );
    let t = &result.time;
    let i = result.try_branch_current_waveform_named("v1").unwrap();
    near(i[0], -0.5, 0.0005);
    let peak = i
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .unwrap()
        .0;
    near(i[peak], 1., 0.001);
    let crossing = |k: usize, level: f64| {
        t[k - 1] + (t[k] - t[k - 1]) * (level - i[k - 1]) / (i[k] - i[k - 1])
    };
    let zero = i.iter().position(|&v| v >= 0.).unwrap();
    let end = peak + i[peak..].iter().position(|&v| v <= 0.25).unwrap();
    let q: f64 = i
        .windows(2)
        .zip(t.windows(2))
        .map(|(i, t)| (i[0].max(0.) + i[1].max(0.)) * (t[1] - t[0]) * 0.5)
        .sum();
    (crossing(end, 0.25) - crossing(zero, 0.), q)
}

#[test]
fn standard_recovery_timing_under_forced_commutation() {
    for (part, _) in STANDARD {
        let (resistance, low) = match part {
            "1N4001" => (20., -19.10265),
            "1N4007" => (50., -49.10271),
            _ => (40., -39.10271),
        };
        let (time, _) = recovery_measurement(part, resistance, low, 2e-9, 1e-6, 5.5e-6, 0.5e-9);
        near(time, 1.5e-6, 0.005e-6);
    }
}

#[test]
fn full_wave_bridge_charges_a_loaded_reservoir() {
    let t = transient(
        "Vline s b SIN(0 16.97056275 50)
Rwind s a 2
D1 a out 1N4007
D2 b out 1N4007
D3 0 a 1N4007
D4 0 b 1N4007
Rload out 0 47
Resr out cap 0.1
C1 cap 0 1000u",
        0.24,
        10e-6,
    );
    // Independent charge balance using the published forward curve.
    let (mean, ripple) = output(&t, 0.20);
    near(mean, 12.545, 0.030);
    near(ripple, 1.757, 0.015);
}
