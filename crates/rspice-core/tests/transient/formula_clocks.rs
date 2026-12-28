//! Formulas of time beside a circuit that shares nothing with them.
//!
//! The stepper lands on the turning points and zeros of a formula so that no
//! step passes over a cycle. Nothing restarts there, so a circuit elsewhere in
//! the deck keeps the second-order rule. A parallel resonator measures the
//! order of every step: its decaying mode is multiplied by exactly `R(zh)` in
//! a step `h`, where `z` is its natural frequency and `R` is
//! `(2 + zh)/(2 - zh)` for the trapezoidal rule and `1/(1 - zh)` for backward
//! Euler.

use rspice_core::NoAbort;
use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect, TransientResult};
use rspice_core::netlist::Netlist;

const L: f64 = 1e-6;
const C: f64 = 63.3e-12;
const R: f64 = 37e3;
/// How far rounding moves the growth of the mode in one step.
const ROUNDING: f64 = 1e-9;
/// The kick that starts the resonator is over by now.
const START: f64 = 0.5e-6;

fn run(devices: &str, dialect: SpiceDialect) -> TransientResult {
    let deck = format!(
        "* resonator beside a formula of time\n\
         I1 0 a PULSE(0 1m 0.45u 1n 1n 24n 1)\n\
         L1 a 0 {L:e}\nC1 a 0 {C:e}\nR1 a 0 {R:e}\n\
         Vin y 0 SIN(0 1 3meg)\nRy y 0 1k\n\
         {devices}\nRx x 0 1k\n.options reltol=1e-3 trtol=2\n.tran 120n 4u\n.end\n"
    );
    let netlist = Netlist::parse(&deck).unwrap();
    Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
        .run_tran_with_abort(&netlist, 4e-6, 120e-9, &NoAbort)
        .unwrap()
}

/// A step after the kick, by the rule its growth of the resonator's mode shows.
struct Step {
    from: f64,
    to: f64,
    second_order: bool,
}

/// Every step after the kick, and how much the mode decayed over them all,
/// as a fraction of what the circuit's own loss gives.
fn steps(result: &TransientResult) -> (Vec<Step>, f64) {
    // C dv/dt = -v/R - i and L di/dt = v: `v - i/(Cz)` grows as exp(zt).
    let damping = 1.0 / (2.0 * R * C);
    let frequency = (1.0 / (L * C) - damping * damping).sqrt();
    let voltage = result.try_voltage_waveform_named("a").unwrap();
    let current = result.try_branch_current_waveform_named("l1").unwrap();
    // 1/z = conj(z)/|z|^2, with |z|^2 = 1/(LC).
    let mode = |k: usize| {
        let scale = current[k] * L;
        (voltage[k] + scale * damping).hypot(scale * frequency)
    };
    let mut found = Vec::new();
    let first = result.time.iter().position(|&t| t > START).unwrap();
    for k in first..result.time.len() - 1 {
        let (from, to) = (result.time[k], result.time[k + 1]);
        let h = to - from;
        let (x, y) = (-damping * h, frequency * h);
        let trapezoidal = (2.0 + x).hypot(y) / (2.0 - x).hypot(y);
        let euler = 1.0 / (1.0 - x).hypot(y);
        let growth = mode(k + 1) / mode(k);
        let (second, one) = ((growth - trapezoidal).abs(), (growth - euler).abs());
        // A step under a picosecond grows the mode by the same under either
        // rule, to the rounding of the solution.
        let apart = (trapezoidal - euler).abs();
        if apart < ROUNDING {
            continue;
        }
        assert!(
            second.min(one) <= 0.1 * apart + ROUNDING,
            "the step from {from:e} to {to:e} grows the mode by {growth}, neither rule's \
             {trapezoidal} or {euler}"
        );
        found.push(Step {
            from,
            to,
            second_order: second < one,
        });
    }
    let last = result.time.len() - 1;
    let exact = damping * (result.time[last] - result.time[first]);
    let decay = (mode(first) / mode(last)).ln() / exact;
    (found, decay)
}

/// The trapezoidal rule decays the mode by `ln|R(zh)|`, which is
/// `-ah/(1 + (wh/2)^2)` for a damping `a` far below the frequency `w`: too
/// little, by at most `(wh/2)^2` of it for the longest step `h`. The next term
/// of the expansion is `(a/w)^2`, 3e-6 here. One backward Euler step of the
/// same length would add `(wh)^2/2` to a decay of `ah`, `w/a` = 600 times more.
fn assert_second_order_decay(devices: &str, dialect: SpiceDialect) {
    let result = run(devices, dialect);
    let (steps, decay) = steps(&result);
    let frequency = 1.0 / (L * C).sqrt();
    let longest = steps
        .iter()
        .map(|step| step.to - step.from)
        .fold(0.0, f64::max);
    let too_little = (frequency * longest / 2.0).powi(2);
    assert!(
        (1.0 - too_little - 1e-5..=1.0 + 1e-5).contains(&decay),
        "{dialect:?} {devices}: decay {decay} of the exact one, at most {too_little} too little"
    );
    for step in &steps {
        assert!(
            step.second_order,
            "{dialect:?} {devices}: order one from {:e} to {:e}",
            step.from, step.to
        );
    }
}

#[test]
fn a_smooth_formula_of_time_leaves_the_rest_of_the_circuit_at_second_order() {
    for dialect in [SpiceDialect::BestAvailable, SpiceDialect::Ngspice] {
        for devices in [
            "B1 x 0 V=V(y)*sin(2*pi*20meg*time)",
            "B1 x 0 V=sin(2*pi*20meg*time+3*sin(2*pi*1meg*time))",
            "B1 x 0 V=exp(0-time/1u)*sin(2*pi*20meg*time)",
            "B1 x 0 V=exp(0-((time-3u)/50n)*((time-3u)/50n))*sin(2*pi*20meg*time)",
            "B1 x 0 V=exp(0-((time-3u)/50n)*((time-3u)/50n))",
            "B1 x 0 V=V(y)\nC2 x 0 C={1p*(1+0.1*exp(0-time/1u)*sin(2*pi*20meg*time))}",
        ] {
            assert_second_order_decay(devices, dialect);
        }
    }
}

/// A formula that steps between two of its samples: the step that lands on the
/// step and the one that leaves it are at order one, as they are wherever a
/// formula may jump, and no step beyond the samples on either side is.
#[test]
fn a_corner_among_the_samples_of_a_formula_still_restarts() {
    let corner = 2.03e-6;
    let quarter = 12.5e-9;
    let result = run(
        "B1 x 0 V=V(y)*if(time<2.03u,1,0.25)*sin(2*pi*20meg*time)",
        SpiceDialect::BestAvailable,
    );
    let (steps, _) = steps(&result);
    let near = |time: f64, target: f64| (time - target).abs() < 1e-15;
    let landing = steps
        .iter()
        .position(|step| near(step.to, corner))
        .expect("a step lands on the corner");
    assert!(!steps[landing].second_order, "the landing is at order one");
    assert!(
        !steps[landing + 1].second_order,
        "and the step that leaves it is"
    );
    let (before, after) = (162.0 * quarter, 163.0 * quarter);
    for step in steps.iter().filter(|step| !step.second_order) {
        assert!(
            step.from > before - 1e-15 && step.to < after + 1e-15,
            "order one from {:e} to {:e}",
            step.from,
            step.to
        );
    }
    for sample in 1..=320 {
        let time = f64::from(sample) * quarter;
        assert!(
            result.time.iter().any(|&point| near(point, time)),
            "no point at the sample {time:e}"
        );
    }
}

#[test]
fn periodic_formula_clocks_keep_both_edges_of_each_short_pulse() {
    // Ten 10 ns pulses into 1 nF with a one-second leakage time.
    // A comparison crosses once on the ramp and once at the remainder reset.
    for (gate, offset) in [
        ("if(mod(time+50u,100u)<10n,1,0)", 0.0),
        ("if((-time-50u)%100u > -10n,1,0)", 0.0),
        ("if((time+50u)%100u > 99.99u,1,0)", -10e-9),
        ("floor(1e4*time+.5)-floor(1e4*time+.4999)", 0.0),
        ("ceil(-1e4*time-.4999)-ceil(-1e4*time-.5)", 0.0),
        ("trunc(-1e4*time-.4999)-trunc(-1e4*time-.5)", 0.0),
        ("round(1e4*time)-round(1e4*time-.0001)", 0.0),
    ] {
        let net = Netlist::parse(&format!(
            "* clock\nB1 0 out I=1m*({gate})\nR1 out 0 1G\nC1 out 0 1n\n.tran 0 1m\n.end"
        ))
        .unwrap();
        let engine = Engine::default();
        let trace = engine.run_tran(&net, 1e-3, 1e-3 / 1024.).unwrap();
        let mut expected = 0.0;
        for cycle in 0..10 {
            let start = 50e-6 + offset + f64::from(cycle) * 100e-6;
            for edge in [start, start + 10e-9] {
                assert!(
                    trace.time.iter().any(|t| (t - edge).abs() < 1e-15),
                    "{gate}: {edge}"
                );
            }
            expected += -1e6 * (-10e-9_f64).exp_m1() * (start + 10e-9 - 1e-3).exp();
        }
        let last = trace
            .try_voltage_waveform_named("out")
            .unwrap()
            .last()
            .unwrap();
        assert!(
            (last - expected).abs() < 1e-5,
            "{gate}: {last} V, expected {expected} V"
        );
        assert_eq!(engine.convergence_quality().force_accepted_points, 0);
    }
}
