use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect};
use rspice_core::netlist::Netlist;
use rspice_core::numerics::integration::IntegrationMethod;

/// ngspice 46 (`set numdgt=12`) on these decks. Negative C and L are valid
/// elements there (capsetup.c/indsetup.c check no sign), and a K coupling a
/// negative inductor uses M = k*sqrt(|L1*L2|) (muttemp.c:56).
#[test]
fn negative_capacitance_and_inductance_match_ngspice46_in_ac_and_transient() {
    let ac = "* negative C and L, AC\n\
              v1 1 0 dc 0 ac 1\n\
              r1 1 2 1k\n\
              c1 2 0 -1n\n\
              c2 2 0 3n\n\
              v2 3 0 dc 0 ac 1\n\
              r3 3 4 1\n\
              l1 4 0 -1u\n\
              rl 4 8 0.1\n\
              l2 8 0 0.5u\n\
              v5 5 0 dc 0 ac 1\n\
              r5 5 6 10\n\
              l5 6 0 -2u\n\
              l6 7 0 3u\n\
              r6 7 0 50\n\
              k1 l5 l6 0.5\n\
              .end\n";
    let tran = "* negative C and L, transient\n\
                .options reltol=1e-6 abstol=1e-15 vntol=1e-9\n\
                v1 1 0 pulse(0 1 0 10n 10n 200n 500n)\n\
                r1 1 2 1k\n\
                c1 2 0 -1n\n\
                c2 2 0 3n\n\
                v2 3 0 pulse(0 1 0 10n 10n 200n 500n)\n\
                r3 3 4 2\n\
                l1 4 8 -1u\n\
                l2 8 0 3u\n\
                v5 5 0 pulse(0 1 0 10n 10n 200n 500n)\n\
                r5 5 6 10\n\
                l7 6 9 5u\n\
                l5 9 0 -2u\n\
                l6 7 0 3u\n\
                r6 7 0 50\n\
                k1 l5 l6 0.5\n\
                .end\n";
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::BestAvailable] {
        let netlist = Netlist::parse(ac).unwrap();
        let point = Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
            .run_ac(&netlist, &[1.0e6])
            .unwrap_or_else(|error| panic!("{dialect:?}: {error}"))
            .pop()
            .unwrap();
        let voltage = |name: &str| {
            let index = point
                .node_names
                .iter()
                .position(|node| node.eq_ignore_ascii_case(name))
                .unwrap_or_else(|| panic!("missing node {name}"));
            point.voltages[index]
        };
        let current = |name: &str| {
            let index = point
                .branch_names
                .iter()
                .position(|branch| branch.eq_ignore_ascii_case(name))
                .unwrap_or_else(|| panic!("missing branch {name}"));
            point.currents[index]
        };
        for (label, actual, expected) in [
            (
                "v(2)",
                voltage("2"),
                (6.292_724_832_126e-3, -7.907_671_241_47e-2),
            ),
            (
                "i(v2)",
                current("v2"),
                (-3.390_688_555_39e-2, 1.519_096_218_285e-1),
            ),
            (
                "i(v5)",
                current("v5"),
                (-3.809_709_569_85e-2, -4.472_561_808_75e-2),
            ),
            (
                "v(7)",
                voltage("7"),
                (-2.045_797_251_09e-1, 3.702_932_810_835e-1),
            ),
        ] {
            let expected = rspice_core::Complex64::new(expected.0, expected.1);
            assert!(
                (actual - expected).norm() <= 1.0e-9 * expected.norm(),
                "{dialect:?} AC {label}: {actual} against ngspice {expected}"
            );
        }

        // Both simulators run this stable transient (each negative element
        // sits beside a larger positive one) with a 0.1 ns ceiling, so the
        // remaining difference is truncation error, about 1e-8 here.
        let mut config = SimulationConfig::default().with_spice_dialect(dialect);
        config.max_timestep = 0.1e-9;
        let netlist = Netlist::parse(tran).unwrap();
        let result = Engine::new(config)
            .run_tran(&netlist, 300.0e-9, 1.0e-9)
            .unwrap_or_else(|error| panic!("{dialect:?}: {error}"));
        let at = |values: &[f64], time: f64| {
            let upper = result.time.partition_point(|&t| t < time);
            let (t0, t1) = (result.time[upper - 1], result.time[upper]);
            let weight = (time - t0) / (t1 - t0);
            values[upper - 1] + weight * (values[upper] - values[upper - 1])
        };
        let voltage = |name: &str| result.try_voltage_waveform_named(name).unwrap();
        let current = |name: &str| result.try_branch_current_waveform_named(name).unwrap();
        for (label, values, time, expected) in [
            ("v(2)", voltage("2"), 100e-9, 4.638_853_543_259e-2),
            ("v(2)", voltage("2"), 250e-9, 9.794_643_257_930e-2),
            ("i(v2)", current("v2"), 100e-9, -4.531_163_962_33e-2),
            ("i(v2)", current("v2"), 250e-9, -9.145_081_986_28e-2),
            ("v(8)", voltage("8"), 100e-9, 1.364_065_081_131),
            ("i(v5)", current("v5"), 100e-9, -2.895_500_745_96e-2),
            ("i(v5)", current("v5"), 250e-9, -4.397_684_525_45e-2),
            ("v(7)", voltage("7"), 100e-9, 2.778_536_512_574e-1),
            ("v(9)", voltage("9"), 100e-9, -4.835_833_691_55e-1),
        ] {
            let actual = at(values, time);
            assert!(
                (actual - expected).abs() <= 1.0e-5 * expected.abs(),
                "{dialect:?} {label} at {time:e}: {actual:.12e} against ngspice {expected:.12e}"
            );
        }
    }
}

#[test]
fn a_finite_trapezoidal_conductance_preserves_the_ramp_response() {
    use rspice_core::NoAbort;
    use rspice_core::engine::TransientStartupMode;

    // Scale the current and capacitance together. The shunt's time
    // constant exceeds the 24 s run by at least nine orders of magnitude.
    let run = |peak, capacitance| {
        let deck = Netlist::parse(&format!(
            "capacitor ramp\nI1 0 x PWL(0 0 24 {peak:e})\nC1 x 0 {capacitance:e}\n\
             R1 x 0 1k\n.ic V(x)=0\n.end",
        ))
        .unwrap();
        let engine = Engine::new(SimulationConfig {
            integration_method: IntegrationMethod::Trapezoidal,
            locked_time_grid: Some(std::sync::Arc::new(
                (0..=12).map(|i| 2.0 * f64::from(i)).collect(),
            )),
            max_timestep: 2.0,
            ..SimulationConfig::default()
        });
        let result = engine
            .run_tran_with_startup_mode_and_abort(
                &deck,
                24.0,
                2.0,
                TransientStartupMode::Uic,
                &NoAbort,
            )
            .unwrap();
        assert_eq!(engine.convergence_quality().timestep_reductions, 0);
        result.try_voltage_waveform_named("x").unwrap().to_vec()
    };
    let reference = run(1e6, 1e8);
    let scaled = run(1e306, 1e308);
    assert_eq!(scaled.len(), reference.len());
    for (v, expected) in scaled.iter().zip(reference) {
        assert!((v - expected).abs() < 1e-9, "{v} vs {expected}");
    }
}

#[test]
fn tied_passive_and_diode_terminals_preserve_dc_and_transient_voltages() {
    for dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ] {
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        for terminals in ["out out", "0 0"] {
            for device in [
                format!("R2 {terminals} 1e-16"),
                format!("R2 {terminals} 1e-20"),
                format!("C2 {terminals} 1e6"),
                format!("D2 {terminals} dm\n.model dm D(IS=1e20 CJO=1e20)"),
            ] {
                let netlist = Netlist::parse(&format!(
                    "tied passive terminals\nI1 0 out 1\nR1 out 0 1\n{device}\n.end\n"
                ))
                .unwrap();
                let dc = engine
                    .run_dc_op(&netlist)
                    .unwrap_or_else(|error| panic!("{dialect:?}, {device}: {error}"));
                assert!(
                    (dc.try_voltage_named("out").unwrap() - 1.0).abs() < 1e-12,
                    "{dialect:?}, {device}"
                );
                let result = engine
                    .run_tran(&netlist, 2e-9, 1e-9)
                    .unwrap_or_else(|error| panic!("{dialect:?}, {device}: {error}"));
                assert_eq!(result.time.last().copied(), Some(2e-9));
                assert!(
                    result
                        .try_voltage_waveform_named("out")
                        .unwrap()
                        .iter()
                        .all(|value| (value - 1.0).abs() < 1e-12),
                    "{dialect:?}, {device}"
                );
                if device.starts_with('R') || device.starts_with('C') {
                    let branch = if device.starts_with('R') { "r2" } else { "c2" };
                    assert!(
                        result
                            .try_branch_current_waveform_named(branch)
                            .unwrap()
                            .iter()
                            .all(|current| *current == 0.0),
                        "{dialect:?}, {device}: tied lead current"
                    );
                }
                assert_eq!(engine.convergence_quality().force_accepted_points, 0);
            }
        }
    }
}

fn modified_trapezoidal_rc_step_response(xmu: f64) -> rspice_core::engine::TransientResult {
    let deck = format!(
        "\
* modified-trapezoidal RC step response
v1 supply 0 dc 0 pulse(0 1 500u 1u 1u 10m 20m)
r1 supply n 1k
c1 n 0 1u
.options method=trap trtol=1e6 xmu={xmu}
.tran 100u 5m 0 100u
.end
"
    );
    let netlist = Netlist::parse(&deck).expect("modified-trapezoidal deck parses");
    Engine::new(SimulationConfig {
        integration_method: IntegrationMethod::Trapezoidal,
        spice_dialect: SpiceDialect::Ngspice,
        ..SimulationConfig::default()
    })
    .run_tran(&netlist, 5.0e-3, 100.0e-6)
    .expect("modified-trapezoidal RC step response solves")
}

#[test]
fn authored_xmu_changes_the_order_two_transient_companion() {
    let backward_euler_endpoint = modified_trapezoidal_rc_step_response(0.0);
    let damped = modified_trapezoidal_rc_step_response(0.49);
    let standard = modified_trapezoidal_rc_step_response(0.5);

    for result in [&backward_euler_endpoint, &damped, &standard] {
        assert!(result.time.len() >= 3, "order-two path was never reached");
        assert!(result.time.windows(2).all(|times| times[1] > times[0]));
        assert!(
            result
                .voltages
                .iter()
                .flatten()
                .all(|value| value.is_finite())
        );
    }

    let final_voltage = |result: &rspice_core::engine::TransientResult| {
        *result
            .try_voltage_waveform_named("n")
            .expect("node N waveform exists")
            .last()
            .expect("transient has a final point")
    };
    let be = final_voltage(&backward_euler_endpoint);
    let modified = final_voltage(&damped);
    let trap = final_voltage(&standard);
    assert!(
        (be - trap).abs() > 1.0e-6,
        "XMU endpoints unexpectedly produced the same waveform: {be} vs {trap}; \
         BE points={}, trap points={}",
        backward_euler_endpoint.time.len(),
        standard.time.len(),
    );
    assert!(
        modified > be.min(trap) && modified < be.max(trap),
        "XMU=0.49 should interpolate between its 0 and 0.5 endpoints: \
         BE={be}, modified={modified}, trap={trap}"
    );
}

/// A capacitor's current is that of the rule its step was taken with, so it
/// is the current of the resistor in series with it, damped trapezoid or not.
#[test]
fn a_damped_trapezoid_keeps_the_node_currents_in_balance() {
    let (resistance, capacitance) = (1.0e3, 1.0e-9);
    for xmu in [0.0_f64, 0.2, 0.4, 0.5] {
        let netlist = Netlist::parse(&format!(
            "\
* RC edge under the damped trapezoid
v1 in 0 pulse(0 1 1u 10n 10n 5u 12u)
r1 in a {resistance}
c1 a 0 {capacitance}
.options method=trap xmu={xmu}
.tran 50n 20u
.end
"
        ))
        .expect("deck parses");
        let result = Engine::new(SimulationConfig {
            integration_method: IntegrationMethod::Trapezoidal,
            spice_dialect: SpiceDialect::Ngspice,
            ..SimulationConfig::default()
        })
        .run_tran(&netlist, 20.0e-6, 50.0e-9)
        .expect("RC edge solves");
        let current = |name: &str| {
            result
                .try_branch_current_waveform_named(name)
                .expect("branch current waveform exists")
        };
        let (resistor, capacitor) = (current("r1"), current("c1"));
        for point in 1..result.time.len() {
            let step = result.time[point] - result.time[point - 1];
            // The circuit is linear and solved directly. What is left is the
            // rounding of the companion's products, the largest of them
            // C/(h(1 - xmu)) times a voltage of one volt, over the history
            // the damped rule carries on: xmu/(1 - xmu) of each error, so
            // 1/(1 - 2 xmu) of them, and every one at xmu = 0.5.
            let carried = (1.0 / (1.0 - 2.0 * xmu)).min(point as f64);
            let rounding =
                8.0 * f64::EPSILON * (capacitance / (step * (1.0 - xmu)) + 1.0 / resistance);
            let sum = resistor[point] - capacitor[point];
            assert!(
                sum.abs() <= carried * rounding,
                "xmu={xmu}, t={:e}: the node's currents sum to {sum:e} A",
                result.time[point]
            );
        }
    }
}

#[test]
fn transient_records_linear_resistor_branch_current_waveforms() {
    let deck = "\
* linear resistor transient branch currents
v1 in 0 dc 5
r1 in mid 1k
r2 mid 0 1k
.tran 1u 3u
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 3.0e-6, 1.0e-6)
        .expect("transient solves");

    let r1 = result
        .try_branch_current_waveform_named("r1")
        .expect("R1 branch current waveform exists");
    let r2 = result
        .try_branch_current_waveform_named("r2")
        .expect("R2 branch current waveform exists");

    assert_eq!(r1.len(), result.time.len());
    assert_eq!(r2.len(), result.time.len());

    for (&i_r1, &i_r2) in r1.iter().zip(r2.iter()) {
        assert!(
            (i_r1 - 2.5e-3).abs() < 1.0e-12,
            "R1 current should be positive from IN to MID, got {i_r1}"
        );
        assert!(
            (i_r2 - 2.5e-3).abs() < 1.0e-12,
            "R2 current should be positive from MID to ground, got {i_r2}"
        );
    }
}

#[test]
fn floating_capacitor_event_uses_the_same_reference_as_integration() {
    for (load, expected) in [
        ("C1 x y 1e-23", -1e-9),
        ("C1 x 0 1e-23\nC2 y 0 1e-23", -0.5e-9),
    ] {
        let deck = Netlist::parse(&format!(
            "floating slope\nVref ref 0 1\nVf x y PWL(0 100Meg 1u 200Meg)\n{load}\n.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, 0.5e-6, 20e-9).unwrap();
        let current = result.try_branch_current_waveform_named("Vf").unwrap();
        let last = *current.last().unwrap();
        assert!((last - expected).abs() < 1e-13, "{load} {last}");
    }
}

#[test]
fn a_floating_supply_needs_only_one_transient_reference() {
    // A second 1 fS hold would pass 50 nA through the source, changing
    // even the DC reading on the first accepted transient step.
    for (load, expected) in [
        ("", 0.),
        ("R1 x y 1e17", -1e-9),
        ("I1 x y 1n", -1e-9),
        ("R1 x a 4e16\nR2 a y 6e16", -1e-9),
    ] {
        let deck = Netlist::parse(&format!(
            "floating source\nVref ref 0 1\nVf x y 100Meg\n{load}\n.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, 1e-7, 1e-8).unwrap();
        let current = result.try_branch_current_waveform_named("Vf").unwrap();
        let x = result.try_voltage_waveform_named("x").unwrap();
        let y = result.try_voltage_waveform_named("y").unwrap();
        for ((&i, &x), &y) in current.iter().zip(x).zip(y) {
            assert!((x - y - 1e8).abs() < 1e-6, "{load} {x} {y}");
            assert!((i - expected).abs() < 1e-13, "{load} {i}");
        }
    }
}

#[test]
fn a_balanced_bridge_retains_its_differential_current_on_every_step() {
    // The two dividers each have 0.5 ohm Thevenin resistance. A 1 nA
    // source between the taps splits equally between R5 and the dividers,
    // even when both 50 MV taps round to exactly the same voltage.
    for source in ["I1 y x 1n", "G1 y x in 0 1n", "B1 y x I=1n*V(in)"] {
        for drive in ["Vhigh rail 0 100Meg", "Ehigh rail 0 in 0 100Meg"] {
            let deck = Netlist::parse(&format!(
                "bridge\nV1 in 0 1\n{drive}\nR1 rail x 1\nR2 x 0 1\n\
                 R3 rail y 1\nR4 y 0 1\nR5 x y 1\n{source}\n.end"
            ))
            .unwrap();
            let trace = Engine::default().run_tran(&deck, 1e-7, 1e-8).unwrap();
            let currents = trace.try_branch_current_waveform_named("R5").unwrap();
            for (&time, &value) in trace.time.iter().zip(currents) {
                assert!(
                    (value - 0.5e-9).abs() < 1e-13,
                    "{drive} {source} {time} {value}"
                );
            }
        }
    }
}

#[test]
fn small_lead_currents_survive_a_large_differential_capacitance() {
    let deck = Netlist::parse(
        "floating plates\nV1 in 0 PWL(0 0 5n 1 10n -0.2)\nC1 in x 1f\n\
         VA x a 0\nC2 b a 10\nVB b y 0\nC3 y 0 2f\n.end",
    )
    .unwrap();
    let result = Engine::default().run_tran(&deck, 10e-9, 1e-10).unwrap();
    let current = |name| result.try_branch_current_waveform_named(name).unwrap();
    let (meter, plate) = (current("VA"), current("C2"));
    assert!(meter.iter().any(|i| i.abs() > 1e-7));
    for (i, &t) in result.time.iter().enumerate() {
        assert!((meter[i] + plate[i]).abs() < 1e-12, "t={t}: {}", plate[i]);
    }
}

#[test]
fn a_biased_capacitor_keeps_the_current_too_small_to_move_its_voltage() {
    use rspice_core::NoAbort;
    use rspice_core::engine::TransientStartupMode;

    for parallel in [false, true] {
        let extra = if parallel { "C2 0 x 3" } else { "" };
        let deck = Netlist::parse(&format!(
            "biased RC\nV1 in 0 PWL(0 1 2n 2 4n -1 7n 0 9n 1 10n 0)\n\
             R1 in x 1G\nC1 x 0 1\n{extra}\n.end",
        ))
        .unwrap();
        let engine = Engine::default();
        let (result, points) = engine
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &deck,
                10e-9,
                1e-10,
                TransientStartupMode::OperatingPoint,
                &[6.4e-9],
                &NoAbort,
            )
            .unwrap();
        let input = result.try_voltage_waveform_named("in").unwrap();
        let current = |name| result.try_branch_current_waveform_named(name).unwrap();
        let single = current("C1");
        for (i, &v) in input.iter().enumerate() {
            let expected = (v - 1.) * 1e-9;
            let share = if parallel { 0.25 } else { 1. };
            assert!((single[i] - share * expected).abs() < 1e-18);
            if parallel {
                assert!((current("C2")[i] + 0.75 * expected).abs() < 1e-18);
            }
        }
        let checkpoint = &points[0].checkpoint;
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&deck, checkpoint, 10e-9, 1e-10, &NoAbort)
            .unwrap();
        let start = result
            .time
            .iter()
            .position(|&t| t == checkpoint.time)
            .unwrap();
        assert_eq!(
            resumed.try_branch_current_waveform_named("C1").unwrap(),
            &single[start..]
        );
    }
}

#[test]
fn transient_records_linear_capacitor_branch_current_waveforms() {
    let deck = "\
* linear capacitor transient branch currents
v1 supply 0 dc 0
r1 n supply 1k
c1 n 0 1u ic=1
.options timeint method=trap
.tran 1u 5u
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 5.0e-6, 1.0e-6)
        .expect("transient solves");

    let v_n = result
        .try_voltage_waveform_named("n")
        .expect("node N waveform exists");
    let c1 = result
        .try_branch_current_waveform_named("c1")
        .expect("C1 branch current waveform exists");

    assert_eq!(c1.len(), result.time.len());
    for (&time, (&voltage, &current)) in result.time.iter().zip(v_n.iter().zip(c1.iter())) {
        let expected_kcl_current = -voltage / 1000.0;
        assert!(
            (current - expected_kcl_current).abs() < 1.0e-10,
            "C1 current should satisfy KCL from N to ground, got {current} expected {expected_kcl_current} at {time}"
        );
    }
}

/// Row 0 holds the t=0 state, never the first accepted step's current. A
/// ramp from 0 V into an uncharged RC carries no current at t=0: I(R1) is
/// (0 - 0) / 1k, and C1 is reached only through R1. LTspice and Xyce print
/// I(C1) = 0 there. Copying the first accepted current back made row 0 depend
/// on the step ceiling (2 uA under 100 ns, 1 uA under 1 ns), with `IC=0` or
/// without `UIC` alike.
#[test]
fn time_zero_capacitor_current_is_the_initial_state_not_the_first_step() {
    for dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ] {
        for capacitor in ["c1 out 0 1u ic=0", "c1 out 0 1u"] {
            for startup in [" uic", ""] {
                for max_step in [100.0e-9, 1.0e-9] {
                    let deck = format!(
                        "* ramp into an uncharged RC\n\
                         v1 in 0 pwl(0 0 1u 1 20u 1)\n\
                         r1 in out 1k\n\
                         {capacitor}\n\
                         .tran 1u 20u 0 {max_step}{startup}\n\
                         .end\n"
                    );
                    let netlist = Netlist::parse(&deck).expect("deck parses");
                    let result = Engine::new(SimulationConfig {
                        spice_dialect: dialect,
                        ..SimulationConfig::default()
                    })
                    .run_tran(&netlist, 20.0e-6, max_step)
                    .expect("transient solves");
                    let case = format!("{dialect:?}, {capacitor},{startup} TMAX={max_step:e}");
                    let r1 = result.try_branch_current_waveform_named("r1").unwrap();
                    let c1 = result.try_branch_current_waveform_named("c1").unwrap();
                    assert_eq!(result.time[0], 0.0, "{case}");
                    assert_eq!(r1[0], 0.0, "{case}: I(R1) at t=0");
                    assert_eq!(c1[0], 0.0, "{case}: I(C1) at t=0");
                    let scale = r1[1].abs().max(1.0e-12);
                    assert!(
                        (c1[1] - r1[1]).abs() <= 1.0e-9 * scale,
                        "{case}: first accepted point t={} carries I(R1)={} into I(C1)={}",
                        result.time[1],
                        r1[1],
                        c1[1]
                    );
                }
            }
        }
    }
}

#[test]
fn transient_records_linear_capacitor_ic_startup_branch_current() {
    let deck = "\
* linear capacitor IC startup branch current
v1 supply 0 dc 0
r1 n supply 1k
c1 n 0 40u ic=1
.options timeint method=trap
.tran 0.5u 1u
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = Engine::new(SimulationConfig {
        spice_dialect: SpiceDialect::Xyce,
        integration_method: IntegrationMethod::Trapezoidal,
        ..SimulationConfig::default()
    })
    .run_tran(&netlist, 1.0e-6, 0.5e-6)
    .expect("transient solves");

    let c1 = result
        .try_branch_current_waveform_named("c1")
        .expect("C1 branch current waveform exists");
    assert!(
        (c1[0] + 1.0e-3).abs() < 1.0e-8,
        "C1 initial branch current should balance the IC discharge path, got {}",
        c1[0]
    );
}

#[test]
fn opposing_currents_preserve_the_load_residual_through_a_transient() {
    // The matched line selects the general transient load. The 10 pA
    // source is constant and the resistor must balance it at every step.
    for pair in [
        "I1 0 out 100\nB1 out 0 I=100\nB2 0 out I={1e9*(V(in)-1)+10p}",
        "B2 0 out I={1e9*(V(in)-1)+10p}\nB1 out 0 I=100\nI1 0 out 100",
    ] {
        let deck = Netlist::parse(&format!(
            "mixed residual\nV1 in 0 1\n{pair}\nR1 out 0 1e11\n\
             T1 in 0 far 0 Z0=50 TD=1n\nRL far 0 50\n.end"
        ))
        .unwrap();
        let tran = Engine::default().run_tran(&deck, 1e-8, 1e-9).unwrap();
        let values = tran.try_voltage_waveform_named("out").unwrap();
        assert!(values.iter().all(|v| (v - 1.).abs() < 1e-9), "{pair}");
    }
}

#[test]
fn high_gain_behavioral_sources_predict_from_the_stamped_controls() {
    // At one volt the intercept rounds to -1e17, but the source is one
    // volt. Exercise both transient loads and a current-controlled slope.
    for line in ["", "T1 in 0 far 0 Z0=50 TD=1n\nRL far 0 50"] {
        let deck = Netlist::parse(&format!(
            "held source\nV1 in 0 1\nI1 0 ctl 1\nVS ctl 0 0\n\
             B1 out 0 V={{1e17*(V(in)-1)+1}}\nR1 out 0 1G\n\
             B2 0 copy I={{1e17*(I(VS)-1)+1}}\nR2 copy 0 1\n{line}\n.end"
        ))
        .unwrap();
        let tran = Engine::default().run_tran(&deck, 1e-8, 1e-9).unwrap();
        for node in ["out", "copy"] {
            let values = tran.try_voltage_waveform_named(node).unwrap();
            assert!(
                values.iter().all(|v| (v - 1.).abs() < 1e-10),
                "{line} {node}"
            );
        }
    }
}

#[test]
fn a_behavioral_ramp_keeps_its_offset_with_a_delay_line() {
    // Attaching the matched line changes the transient assembly. Its drive
    // is still exactly one volt and the load still sees the nA ramp.
    for line in ["", "T1 in 0 far 0 Z0=50 TD=1n\nRL far 0 50"] {
        let deck = Netlist::parse(&format!(
            "small current\nV1 in 0 1\nB1 out 0 I={{1e9*(V(in)-1)+1n*(1+time*1e8)}}\n\
             R1 out 0 1G\n{line}\n.end",
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, 1e-8, 1e-9).unwrap();
        let out = result.try_voltage_waveform_named("out").unwrap();
        for (&time, &value) in result.time.iter().zip(out) {
            assert!(
                (value + 1. + time * 1e8).abs() < 1e-6,
                "{line} {time} {value}"
            );
        }
    }
}

#[test]
fn transient_records_behavioral_current_source_waveforms() {
    let deck = "\
* behavioral current source branch current
b1 n 0 i={time}
r1 n 0 1
.tran 1u 3u
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 3.0e-6, 1.0e-6)
        .expect("transient solves");

    let b1 = result
        .try_branch_current_waveform_named("b1")
        .expect("B1 branch current waveform exists");

    assert_eq!(b1.len(), result.time.len());
    for (&time, &current) in result.time.iter().zip(b1.iter()) {
        assert!(
            (current - time).abs() < 1.0e-15,
            "B1 current should equal TIME, got {current} at {time}"
        );
    }
}

#[test]
fn transient_records_time_dependent_resistor_branch_current_waveforms() {
    let deck = "\
* time-dependent resistor branch current
v1 in 0 dc 1
v2 out 0 dc 0
r1 in out {10 + 1000*time}
.tran 1u 3u
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 3.0e-6, 1.0e-6)
        .expect("transient solves");

    let r1 = result
        .try_branch_current_waveform_named("r1")
        .expect("R1 branch current waveform exists");

    assert_eq!(r1.len(), result.time.len());
    for (&time, &current) in result.time.iter().zip(r1.iter()) {
        let expected = 1.0 / (10.0 + 1000.0 * time);
        assert!(
            (current - expected).abs() < 1.0e-12,
            "R1 current should be 1/R(TIME), got {current} expected {expected} at {time}"
        );
    }
}

#[test]
fn transient_resolves_time_dependent_global_parameter_dag_for_resistor() {
    let deck = "\
* time-dependent global-parameter resistor
.global_param x2={2+2*time}
.global_param p={1+x2}
v1 in 0 dc 1
r1 in 0 {p}
.tran 0.1 1
.end
";
    let netlist = Netlist::parse(deck).expect("global-parameter deck parses");
    let result = Engine::new(SimulationConfig {
        spice_dialect: SpiceDialect::Xyce,
        ..SimulationConfig::default()
    })
    .run_tran(&netlist, 1.0, 0.1)
    .expect("transient solves");
    let current = result
        .try_branch_current_waveform_named("r1")
        .expect("R1 branch current waveform exists");

    assert_eq!(current.len(), result.time.len());
    for (&time, &actual) in result.time.iter().zip(current) {
        let expected = 1.0 / (3.0 + 2.0 * time);
        assert!(
            (actual - expected).abs() < 1.0e-12,
            "R1 current should follow the live global expression at {time}, got {actual}, expected {expected}"
        );
    }
    assert!((current[0] - 1.0 / 3.0).abs() < 1.0e-12);
    assert!((current[current.len() - 1] - 0.2).abs() < 1.0e-12);
}

#[test]
fn transient_records_switch_branch_current_waveforms() {
    let deck = "\
* switch transient branch currents
v1 vin 0 dc 5
s1 vin vout vc 0 swv on
vctrl vc 0 dc 2
r_vs vout 0 100
.model swv vswitch (vt=1 vh=0 ron=1 roff=100)

v2 gin 0 dc 5
sg1 gin gout swg off control={0}
r_g gout 0 100
.model swg switch (on=1 off=0 ron=1 roff=100)

v3 win 0 dc 5
ictrl ctrl 0 dc 1m
vctrl_i ctrl 0 dc 0
w1 win wout vctrl_i swi on
r_is wout 0 100
.model swi iswitch (it=1m ih=0 ron=1 roff=100)

.tran 1u 3u
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = Engine::default()
        .run_tran(&netlist, 3.0e-6, 1.0e-6)
        .expect("transient solves");

    for (branch_name, node_name, load_resistance) in [
        ("s1", "vout", 100.0),
        ("sg1", "gout", 100.0),
        ("w1", "wout", 100.0),
    ] {
        let branch_current = result
            .try_branch_current_waveform_named(branch_name)
            .unwrap_or_else(|| panic!("{branch_name} branch current waveform exists"));
        let load_voltage = result
            .try_voltage_waveform_named(node_name)
            .unwrap_or_else(|| panic!("{node_name} voltage waveform exists"));

        assert_eq!(branch_current.len(), result.time.len());
        for (&time, (&current, &voltage)) in result
            .time
            .iter()
            .zip(branch_current.iter().zip(load_voltage))
        {
            let expected_load_current = voltage / load_resistance;
            assert!(
                (current - expected_load_current).abs() < 1.0e-9,
                "{branch_name} current should match load KCL at {time}, got {current} expected {expected_load_current}"
            );
        }
    }
}

#[test]
fn xyce_four_node_iswitch_current_matches_kcl_and_family_threshold() {
    let deck = "\
* Xyce four-node S with ISWITCH family thresholds
v1 xin 0 dc 5
vctrl xctrl 0 dc 10m
sx xin xout xctrl 0 swx
rload xout 0 100
.model swx iswitch (ion=10m ioff=0 ron=1 roff=100)
.tran 1u 3u
.end
";
    let netlist = Netlist::parse(deck).expect("Xyce four-node ISWITCH deck parses");
    let result = Engine::new(SimulationConfig {
        spice_dialect: SpiceDialect::Xyce,
        ..SimulationConfig::default()
    })
    .run_tran(&netlist, 3.0e-6, 1.0e-6)
    .expect("Xyce four-node ISWITCH transient solves");

    let xyce_iswitch_current = result
        .try_branch_current_waveform_named("sx")
        .expect("SX branch current waveform exists");
    let xyce_iswitch_voltage = result
        .try_voltage_waveform_named("xout")
        .expect("XOUT voltage waveform exists");
    let expected_current = 5.0 / 101.0;
    let expected_voltage = 100.0 * expected_current;
    assert_eq!(xyce_iswitch_current.len(), result.time.len());
    for (&time, (&current, &voltage)) in result
        .time
        .iter()
        .zip(xyce_iswitch_current.iter().zip(xyce_iswitch_voltage))
    {
        assert!(
            (current - voltage / 100.0).abs() < 1.0e-10,
            "SX current should match load KCL at {time}, got {current} for load voltage {voltage}"
        );
    }
    assert!(
        (xyce_iswitch_current[xyce_iswitch_current.len() - 1] - expected_current).abs() < 1.0e-10,
        "four-node ISWITCH must use ION=10m rather than the generic ON=1 default"
    );
    assert!(
        (xyce_iswitch_voltage[xyce_iswitch_voltage.len() - 1] - expected_voltage).abs() < 1.0e-10,
        "four-node ISWITCH final load voltage must reflect exact RON=1 conduction"
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn expression_capacitor_control_copy_preserves_ac_admittance() {
    // ngspice 46 gives -j12.5663706144 mA at 1 kHz for both controls.
    // A prescribed Q, unlike C, also differentiates the controlling voltage.
    let omega = 2.0 * std::f64::consts::PI * 1e3;
    for dialect in [SpiceDialect::BestAvailable, SpiceDialect::Ngspice] {
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        for (law, drive, expected) in [
            ("C={1u*(1+V(out))}", 1, 2e-6),
            ("C={1u*(1+V(copy))}", 1, 2e-6),
            ("C={1u*(1+V(ctrl))}", 0, 0.0),
            ("Q={1u*x*(1+V(ctrl))}", 0, 1e-6),
        ] {
            let net = Netlist::parse(&format!(
                "Capacitance at rest\nVD out 0 1 AC {drive}\nEcopy copy 0 out 0 1\n\
                 Vctrl ctrl 0 1 AC 1\nC1 out 0 {law}\n.end\n"
            ))
            .unwrap();
            let ac = &engine.run_ac(&net, &[1e3]).unwrap()[0];
            let i = ac
                .branch_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("VD"))
                .unwrap();
            let actual = -ac.currents[i].im / omega;
            assert!(
                (actual - expected).abs() < 1e-16,
                "{dialect:?} {law}: {actual}"
            );
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn expression_capacitor_control_copy_preserves_the_manufactured_waveform() {
    use rspice_core::engine::{
        TransientCheckpoint, TransientCheckpointEncoding, TransientStartupMode,
    };
    // V(out,reference)=1+.02*sin(wt) and I=C(V)*dV/dt are authored
    // independently. A unity VCVS presents exactly that same control value.
    // Xyce NONLIN-TRAN tolerances are independent of ordinary .options.
    // The step resolves backward Euler over a complete carrier period.
    for control in ["V(out,reference)", "V(ctrl)"] {
        for (terminals, sign) in [("out reference", 1.0), ("reference out", -1.0)] {
            for with_ic in [false, true] {
                let ic = if with_ic {
                    format!(" IC={sign}")
                } else {
                    String::new()
                };
                let deck = Netlist::parse(&format!(
                    "Expression capacitor control alias\nVref reference 0 .125\nEcopy ctrl 0 out reference 1\nR1 out reference 1Meg\nC1 {terminals} C={{10p*exp(20*({control}-1))}}{ic}\nBdrive reference out I={{(1+.02*sin(2*pi*1Meg*time))/1Meg+10p*exp(.4*sin(2*pi*1Meg*time))*.02*2*pi*1Meg*cos(2*pi*1Meg*time)}}\n.ic V(out)=1.125 V(reference)=.125 V(ctrl)=1\n.options GMIN=0 RELTOL=1e-7 ABSTOL=1e-16 VNTOL=1e-10 CHGTOL=1e-26\n.options NONLIN-TRAN RELTOL=1e-9 ABSTOL=1e-16 RHSTOL=1e-13 MAXSTEP=200\n.save all\n.end\n"
                )).unwrap();
                for method in [
                    IntegrationMethod::BackwardEuler,
                    IntegrationMethod::Trapezoidal,
                    IntegrationMethod::Gear2,
                    IntegrationMethod::TrapGear,
                ] {
                    let label = format!("{control}/{terminals}/{with_ic}/{method:?}");
                    let mut config =
                        SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce);
                    config.integration_method = method;
                    config.max_timestep = 0.125e-9;
                    config.min_timestep = 0.125e-12;
                    config.convergence_config.gmin_target = 0.0;
                    let engine = Engine::new(config);
                    let (result, checkpoints) = engine
                        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                            &deck,
                            1e-6,
                            0.125e-9,
                            TransientStartupMode::Uic,
                            &[0.375e-6],
                            &rspice_core::NoAbort,
                        )
                        .unwrap_or_else(|error| panic!("{label}: {error}"));
                    let voltage = result.try_voltage_waveform_named("out").unwrap();
                    let current = result.try_branch_current_waveform_named("c1").unwrap();
                    let drive = result.try_branch_current_waveform_named("bdrive").unwrap();
                    let mut max_voltage_error: f64 = 0.0;
                    let mut max_current_error: f64 = 0.0;
                    for (i, &time) in result.time.iter().enumerate().skip(1) {
                        let phase = std::f64::consts::TAU * 1e6 * time;
                        let expected = 1.0 + 0.02 * phase.sin();
                        let expected_current = 10e-12
                            * (0.4 * phase.sin()).exp()
                            * 0.02
                            * std::f64::consts::TAU
                            * 1e6
                            * phase.cos();
                        max_voltage_error =
                            max_voltage_error.max((voltage[i] - 0.125 - expected).abs());
                        max_current_error =
                            max_current_error.max((sign * current[i] - expected_current).abs());
                        assert!(
                            (sign * current[i] + (voltage[i] - 0.125) / 1e6 - drive[i]).abs()
                                < 1e-12,
                            "{label} KCL at {time:e}: cap={} load={} drive={} residual={}",
                            sign * current[i],
                            (voltage[i] - 0.125) / 1e6,
                            drive[i],
                            sign * current[i] + (voltage[i] - 0.125) / 1e6 - drive[i]
                        );
                    }
                    eprintln!(
                        "{label}: {} points, voltage error {max_voltage_error:e}, current error {max_current_error:e}",
                        result.time.len()
                    );
                    assert!(
                        max_voltage_error < 3e-5,
                        "{label}: voltage error {max_voltage_error:e}"
                    );
                    assert!(
                        max_current_error < 3e-9,
                        "{label}: current error {max_current_error:e}"
                    );
                    assert_eq!(engine.convergence_quality().force_accepted_points, 0);
                    if control == "V(ctrl)" {
                        let checkpoint = TransientCheckpoint::from_bytes(
                            &checkpoints[0]
                                .checkpoint
                                .to_bytes(TransientCheckpointEncoding::Packed)
                                .unwrap(),
                        )
                        .unwrap();
                        let (resumed, _) = engine
                            .run_tran_resume_with_abort(
                                &deck,
                                &checkpoint,
                                1e-6,
                                0.125e-9,
                                &rspice_core::NoAbort,
                            )
                            .unwrap();
                        let offset = result
                            .time
                            .iter()
                            .position(|&time| time == checkpoint.time)
                            .unwrap();
                        assert_eq!(resumed.time, result.time[offset..], "{label}");
                        assert_eq!(resumed.voltages.len(), result.voltages.len());
                        assert_eq!(resumed.branch_currents.len(), result.branch_currents.len());
                        for (actual, full) in resumed
                            .voltages
                            .iter()
                            .zip(&result.voltages)
                            .chain(resumed.branch_currents.iter().zip(&result.branch_currents))
                        {
                            assert_eq!(actual, &full[offset..], "{label}");
                        }
                    }
                }
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn expression_capacitor_current_retains_small_increments_after_capacitance_changes() {
    use rspice_core::engine::{
        TransientCheckpoint, TransientCheckpointEncoding, TransientStartupMode,
    };
    // A control voltage lowers C continuously from 1 uF+1 pF to 1 pF in 1 ns. On a 1 V/us
    // ramp, its late current is exactly 1 uA regardless of earlier charge.
    // The delayed ramp seeds a consistent current for the order-two methods;
    // the immediate ramp retains the independently reproduced BE failure.
    for delayed in [false, true] {
        for (terminals, sign) in [("out 0", 1.0), ("0 out", -1.0)] {
            for with_ic in [false, true] {
                let source = if delayed {
                    "Vdrive out 0 PWL(0 1 1.2n 1 2.2n 1.001)"
                } else {
                    "Bdrive out 0 V={1+1Meg*time}"
                };
                let ic = if with_ic {
                    format!(" IC={sign}")
                } else {
                    String::new()
                };
                let deck = Netlist::parse(&format!(
                    "Capacitor current precision\n{source}\nVctrl ctrl 0 PWL(0 1 1n 0)\nC1 {terminals} C={{1p+1u*V(ctrl)}}{ic}\n.ic V(out)=1 V(ctrl)=1\n.options GMIN=0 RELTOL=1e-7 ABSTOL=1e-16 VNTOL=1e-10 CHGTOL=1e-26\n.save all\n.end\n"
                )).unwrap();
                for method in [
                    IntegrationMethod::BackwardEuler,
                    IntegrationMethod::Trapezoidal,
                    IntegrationMethod::Gear2,
                    IntegrationMethod::TrapGear,
                ] {
                    if !delayed && method != IntegrationMethod::BackwardEuler {
                        continue;
                    }
                    let label = format!("{delayed}/{terminals}/{with_ic}/{method:?}");
                    let engine = Engine::new(SimulationConfig {
                        integration_method: method,
                        max_timestep: 1e-12,
                        min_timestep: 1e-15,
                        ..SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce)
                    });
                    let (result, checkpoints) = engine
                        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                            &deck,
                            2e-9,
                            1e-12,
                            TransientStartupMode::Uic,
                            &[1.6e-9],
                            &rspice_core::NoAbort,
                        )
                        .unwrap_or_else(|error| panic!("{label}: {error}"));
                    let voltage = result.try_voltage_waveform_named("out").unwrap();
                    let current = result.try_branch_current_waveform_named("c1").unwrap();
                    let source = result
                        .try_branch_current_waveform_named(if delayed {
                            "vdrive"
                        } else {
                            "bdrive"
                        })
                        .unwrap();
                    let mut max_current_error: f64 = 0.0;
                    let mut max_source_error: f64 = 0.0;
                    for (i, &time) in result.time.iter().enumerate() {
                        let ramp_time = if delayed {
                            (time - 1.2e-9).max(0.0)
                        } else {
                            time
                        };
                        assert!(
                            (voltage[i] - (1.0 + 1e6 * ramp_time)).abs() < 1e-12,
                            "{label}: voltage at {time:e}"
                        );
                        if time > if delayed { 1.5e-9 } else { 1.2e-9 } {
                            max_current_error =
                                max_current_error.max((sign * current[i] - 1e-6).abs());
                            max_source_error = max_source_error.max((source[i] + 1e-6).abs());
                            assert!(
                                (sign * current[i] + source[i]).abs() < 1e-13,
                                "{label}: KCL at {time:e}"
                            );
                        }
                    }
                    eprintln!(
                        "{label}: {} points, capacitor error={max_current_error:e}, source error={max_source_error:e}",
                        result.time.len()
                    );
                    assert!(
                        max_current_error < 1e-11,
                        "{label}: capacitor error {max_current_error:e}"
                    );
                    assert!(
                        max_source_error < 1e-11,
                        "{label}: source error {max_source_error:e}"
                    );
                    assert_eq!(engine.convergence_quality().force_accepted_points, 0);
                    assert_eq!(checkpoints.len(), 1);
                    let checkpoint = TransientCheckpoint::from_bytes(
                        &checkpoints[0]
                            .checkpoint
                            .to_bytes(TransientCheckpointEncoding::Packed)
                            .unwrap(),
                    )
                    .unwrap();
                    let (resumed, _) = engine
                        .run_tran_resume_with_abort(
                            &deck,
                            &checkpoint,
                            2e-9,
                            1e-12,
                            &rspice_core::NoAbort,
                        )
                        .unwrap();
                    let offset = result
                        .time
                        .iter()
                        .position(|&time| time == checkpoint.time)
                        .unwrap();
                    assert_eq!(resumed.time, result.time[offset..], "{label}");
                    assert_eq!(resumed.voltages.len(), result.voltages.len());
                    assert_eq!(resumed.branch_currents.len(), result.branch_currents.len());
                    for (actual, full) in resumed
                        .voltages
                        .iter()
                        .zip(&result.voltages)
                        .chain(resumed.branch_currents.iter().zip(&result.branch_currents))
                    {
                        assert_eq!(actual, &full[offset..], "{label}");
                    }
                }
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn prescribed_capacitance_differentiates_product_charge_and_resumes() {
    use rspice_core::engine::{
        TransientCheckpoint, TransientCheckpointEncoding, TransientStartupMode,
    };
    for power in [1, 2] {
        for ramp in [false, true] {
            for differential in [false, true] {
                for (terminals, sign) in [("out 0", 1.0), ("0 out", -1.0)] {
                    for with_ic in [false, true] {
                        for method in [
                            IntegrationMethod::BackwardEuler,
                            IntegrationMethod::Trapezoidal,
                            IntegrationMethod::Gear2,
                            IntegrationMethod::TrapGear,
                        ] {
                            // Keep the original constant-voltage/linear-C reproducer, and
                            // seed zero C' for all-method quadratic startup qualification.
                            if power == 1
                                && (ramp
                                    || differential
                                    || sign < 0.0
                                    || with_ic
                                    || method != IntegrationMethod::BackwardEuler)
                            {
                                continue;
                            }
                            let slope = if ramp { 0.2 } else { 0.0 };
                            let multiplier = if with_ic { 2.0 } else { 1.0 };
                            let dependency = if differential { "+0*V(out)" } else { "" };
                            let ic = if with_ic {
                                format!(" IC={sign} M=2")
                            } else {
                                String::new()
                            };
                            let label = format!(
                                "power={power},ramp={ramp},diff={differential},{terminals},ic={with_ic},{method:?}"
                            );
                            let deck = Netlist::parse(&format!(
                                "Prescribed capacitor charge\nBdrive out 0 V={{1+{slope}*time/1u}}\nC1 {terminals} C={{1p*(1+(time/1u)^{power}){dependency}}}{ic}\n.ic V(out)=1\n.options GMIN=0 RELTOL=1e-8 ABSTOL=1e-16 VNTOL=1e-10 CHGTOL=1e-24\n.options NONLIN-TRAN RELTOL=1e-9 ABSTOL=1e-16 RHSTOL=1e-13 MAXSTEP=200\n.save all\n.end\n"
                            )).unwrap();
                            let engine = Engine::new(SimulationConfig {
                                integration_method: method,
                                max_timestep: 1e-9,
                                min_timestep: 1e-12,
                                ..SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce)
                            });
                            let (result, checkpoints) = engine
                                .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                                    &deck,
                                    1e-6,
                                    1e-9,
                                    TransientStartupMode::Uic,
                                    &[0.7e-6],
                                    &rspice_core::NoAbort,
                                )
                                .unwrap_or_else(|e| panic!("{label}: {e}"));
                            let voltage = result.try_voltage_waveform_named("out").unwrap();
                            let capacitor = result.try_branch_current_waveform_named("C1").unwrap();
                            let source =
                                result.try_branch_current_waveform_named("Bdrive").unwrap();
                            let mut samples = 0;
                            let mut max_error: f64 = 0.0;
                            for (i, &time) in result.time.iter().enumerate() {
                                let x = time / 1e-6;
                                let v = 1.0 + slope * x;
                                assert!((voltage[i] - v).abs() < 1e-10, "{label}: voltage");
                                if time <= 0.1e-6 {
                                    continue;
                                }
                                samples += 1;
                                let c = multiplier * 1e-12 * (1.0 + x.powi(power));
                                let c_rate =
                                    multiplier * 1e-6 * f64::from(power) * x.powi(power - 1);
                                let truth =
                                    c * slope / 1e-6 + if differential { 0.0 } else { v * c_rate };
                                max_error = max_error.max((sign * capacitor[i] - truth).abs());
                                assert!(
                                    (source[i] + truth).abs() < multiplier * 4e-9,
                                    "{label}: source at {time:e}"
                                );
                                assert!(
                                    (source[i] + sign * capacitor[i]).abs() < 1e-12,
                                    "{label}: KCL"
                                );
                            }
                            if power == 1 {
                                eprintln!(
                                    "original constant-voltage case: final I(C)={:e} A, max error={max_error:e} A",
                                    capacitor.last().unwrap()
                                );
                            }
                            assert!(samples > 100);
                            assert!(
                                max_error < multiplier * 4e-9,
                                "{label}: current error {max_error:e}"
                            );
                            assert_eq!(engine.convergence_quality().force_accepted_points, 0);
                            assert_eq!(checkpoints.len(), 1);
                            let checkpoint = TransientCheckpoint::from_bytes(
                                &checkpoints[0]
                                    .checkpoint
                                    .to_bytes(TransientCheckpointEncoding::Packed)
                                    .unwrap(),
                            )
                            .unwrap();
                            let (resumed, _) = engine
                                .run_tran_resume_with_abort(
                                    &deck,
                                    &checkpoint,
                                    1e-6,
                                    1e-9,
                                    &rspice_core::NoAbort,
                                )
                                .unwrap();
                            let offset = result
                                .time
                                .iter()
                                .position(|&t| t == checkpoint.time)
                                .unwrap();
                            assert_eq!(resumed.time, result.time[offset..], "{label}");
                            assert_eq!(resumed.voltages.len(), result.voltages.len());
                            assert_eq!(resumed.branch_currents.len(), result.branch_currents.len());
                            for (actual, full) in
                                resumed.voltages.iter().zip(&result.voltages).chain(
                                    resumed.branch_currents.iter().zip(&result.branch_currents),
                                )
                            {
                                assert_eq!(actual, &full[offset..], "{label}");
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Node y links to dp and dn through 1 mOhm; 1 TOhm legs tie dp to the source
/// and dn to ground, so the legs alone set the cluster's voltage, through a
/// 1 pF capacitor with a 0.5 s time constant. Summing a leg's 1e-12 S into
/// its node's 1000 S diagonal rounds it away: each Newton correction's
/// residual reads the stamps' remainders, and so does the cached assembly a
/// diode deck restores. The ODE's own solution at 3 s is 11.457111 mV
/// (QSPICE 11.456873 mV). Both decks give 11.457117 mV; before, 11.2023.
#[test]
fn a_milliohm_cluster_keeps_its_legs_through_the_transient() {
    let cluster = "\
vdd dd 0 pwl(0 0.0115 0.5 0.0115 0.6 0.023)
r1 y dp 1m
r2 y dn 1m
r3 dp dd 1e12
r4 dn 0 1e12
c1 y 0 1p
.tran 10m 3
";
    // The diode sits across the source, where it draws only source current.
    for extra in ["", "d1 dd 0 dclamp\n.model dclamp d\n"] {
        let deck = format!("* milliohm cluster behind 1 TOhm legs\n{cluster}{extra}.end\n");
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let result = Engine::default()
            .run_tran(&netlist, 3.0, 10.0e-3)
            .expect("transient solves");
        let time = *result.time.last().expect("transient has a final point");
        let y = *result
            .try_voltage_waveform_named("y")
            .expect("node Y waveform exists")
            .last()
            .expect("transient has a final point");
        let expected = 11.457_111e-3;
        assert!((time - 3.0).abs() <= 1e-12, "final time {time}");
        assert!(
            (y - expected).abs() <= 1e-5 * expected,
            "{extra:?}: V(y) at 3 s is {y:.9e} V, expected {expected:.9e} V"
        );
    }
}

#[test]
fn the_charge_walk_uses_the_same_plate_state_as_acceptance() {
    // Across C2 the entire ramp is smaller than the spacing of terminal
    // voltages. Walking raw differences against resolved history cut
    // backward Euler down to 1e-21 s and could repeat an output time.
    for c in [10, 100] {
        let deck = Netlist::parse(&format!(
            "linear divider\nV1 in 0 PWL(0 0 5n 1 10n -0.2)\n\
             C3 y 0 2f\nC2 y x {c}\nC1 in x 1f\n.end",
        ))
        .unwrap();
        let engine = Engine::new(SimulationConfig {
            integration_method: IntegrationMethod::BackwardEuler,
            ..Default::default()
        });
        let result = engine.run_tran(&deck, 10e-9, 1e-10).unwrap();
        assert!(result.time.windows(2).all(|t| t[1] > t[0]));
        assert!(
            result.time.len() < 200,
            "{c} F: {} steps",
            result.time.len()
        );
        let source = result.try_branch_current_waveform_named("V1").unwrap();
        let plate = result.try_branch_current_waveform_named("C2").unwrap();
        for (i, &t) in result.time.iter().enumerate().skip(1) {
            let expected = if t <= 5e-9 { -4e-7 / 3.0 } else { 1.6e-7 };
            assert!((source[i] - expected).abs() < 1e-12, "t={t}: {}", source[i]);
            assert!((plate[i] - expected).abs() < 1e-12, "t={t}: {}", plate[i]);
        }
    }
}

#[test]
fn mixed_impulse_reports_the_incoming_capacitor_current() {
    let deck = Netlist::parse(
        "event on source plate\nV1 in 0 PWL(0 1 5n 2 5n 0 10n 1)\n\
         R1 in x 1G\nC1 x 0 1\nC0 in 0 1p\nD1 in 0 DM\n.model DM D(is=1e-30 n=2)\n.end",
    )
    .unwrap();
    let result = Engine::default().run_tran(&deck, 10e-9, 1e-10).unwrap();
    let lead = result.try_branch_current_waveform_named("R1").unwrap();
    let plate = result.try_branch_current_waveform_named("C1").unwrap();
    let edge = result.time.iter().position(|&t| t == 5e-9).unwrap();
    assert!(lead[edge] > 9e-10 && lead[edge + 1] < -9e-10);
    for (i, &t) in result.time.iter().enumerate() {
        assert!((lead[i] - plate[i]).abs() < 1e-18, "t={t}: {}", plate[i]);
    }
}

#[test]
fn capacitor_recovery_uses_only_rows_with_known_currents() {
    // The first capacitor has only a resistor at x. The second holds a
    // constant bias where the diode already carries the resistor current.
    let deck = Netlist::parse(
        "mixed leads\nV1 in 0 PWL(0 1 5n 2 10n 1)\nR1 in x 1G\nC1 x 0 1\n\
         V2 bias 0 1\nR2 bias b 1k\nD1 b 0 DM\nC2 b 0 1\n.model DM D(is=1e-15 n=1.1)\n.end",
    )
    .unwrap();
    let result = Engine::default().run_tran(&deck, 10e-9, 1e-10).unwrap();
    let current = |name| result.try_branch_current_waveform_named(name).unwrap();
    let (known, plate, blocked) = (current("R1"), current("C1"), current("C2"));
    assert!(known.iter().any(|&i| i > 9e-10));
    assert!(current("R2").iter().all(|&i| i > 1e-4));
    for (i, &t) in result.time.iter().enumerate() {
        assert!((plate[i] - known[i]).abs() < 1e-18, "t={t}: {}", plate[i]);
        assert!(blocked[i].abs() < 1e-15, "t={t}: {}", blocked[i]);
    }
}

#[test]
fn capacitor_current_survives_a_large_bias_at_ordinary_step_gain() {
    for (source, expected) in [
        ("V1 in 0 PWL(0 1meg 5n 1000001 10n 1meg)\nR1 in x 1G", "V1"),
        ("I1 0 x PWL(0 1m 5n 1.000001m 10n 1m)\nR1 x 0 1G", "I1"),
    ] {
        let deck = Netlist::parse(&format!("high bias\n{source}\nC1 x 0 1n\n.end")).unwrap();
        let result = Engine::default().run_tran(&deck, 10e-9, 1e-10).unwrap();
        let current = |name| result.try_branch_current_waveform_named(name).unwrap();
        let (lead, resistor, plate) = (current(expected), current("R1"), current("C1"));
        assert!(plate.iter().any(|&i| i > 9e-10));
        for (i, &t) in result.time.iter().enumerate() {
            let amps = if expected == "V1" {
                resistor[i]
            } else {
                lead[i] - resistor[i]
            };
            assert!(
                (amps - plate[i]).abs() < 1e-17,
                "t={t}: {} vs {amps}",
                plate[i]
            );
        }
    }
}

#[test]
fn independently_agreeing_meters_resolve_a_weak_series_current() {
    let deck = Netlist::parse(
        "reversed meters\nV1 in 0 PWL(0 0 5n 1 10n -0.2)\nC3 y 0 2f\n\
         VB b y 0\nC2 b a 1m\nVA x a 0\nC1 in x 1f\n.end",
    )
    .unwrap();
    let result = Engine::default().run_tran(&deck, 10e-9, 1e-10).unwrap();
    let current = |name| result.try_branch_current_waveform_named(name).unwrap();
    let (left, right, plate) = (current("VA"), current("VB"), current("C2"));
    assert!(left.iter().any(|&i| i > 1e-7));
    for (i, &t) in result.time.iter().enumerate() {
        assert!((left[i] - right[i]).abs() < 1e-12, "t={t}: {}", right[i]);
        assert!((left[i] + plate[i]).abs() < 1e-12, "t={t}: {}", plate[i]);
    }
}

/// With a nonzero bias the first voltage correction is small relative to
/// the nodes, though the series current was still off by one eighth. The
/// outer plates give a series capacitance of 2/3 aF to displayed precision.
#[test]
fn precharged_link_does_not_accept_an_unsettled_meter_current() {
    let deck = Netlist::parse(
        "precharged ramp\nV1 in 0 PWL(0 1 5n 0 10n 1)\nC1 in x 1e-18\n\
         VA x a 0\nC2 b a 1\nVB b y 0\nC3 y 0 2e-18\n.end",
    )
    .unwrap();
    let result = Engine::default().run_tran(&deck, 10e-9, 1e-10).unwrap();
    let current = |name| result.try_branch_current_waveform_named(name).unwrap();
    let (left, right) = (current("VA"), current("VB"));
    for (i, &time) in result.time.iter().enumerate().skip(1) {
        let expected = if time <= 5e-9 { -4e-10 } else { 4e-10 } / 3.0;
        assert!((left[i] - expected).abs() < 1e-15, "t={time}: {}", left[i]);
        assert!((left[i] - right[i]).abs() < 1e-15, "t={time}: {}", right[i]);
    }
}

/// A capacitor of 10 mF holds its nodes together with 1e11 S at the first steps
/// of the pulse, and the sums of that take most digits of the resistors beside
/// it. The solves before had no such pivot, so the matrix kept no remainders,
/// and the one solve a linear step takes put V(b) at 74.47 mV for 75 mV. In
/// 1 us the capacitor charges by 25 nV, so V(b) is the divider's.
#[test]
fn a_linear_step_is_not_accepted_from_rounded_sums() {
    let deck = "* floating capacitor\nv1 in 0 pulse(0 1 1u 1p 1p 1 2)\nr1 in a 1k\n\
                c1 a b 10m\nr2 b 0 3k\n.end\n";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let config = SimulationConfig::default();
    let tolerances = config.convergence_config.clone();
    let result = Engine::new(config)
        .run_tran(&netlist, 2.0e-6, 1.0e-9)
        .expect("transient solves");
    let wave = |node| result.try_voltage_waveform_named(node).expect("waveform");
    for ((time, drive), b) in result.time.iter().zip(wave("in")).zip(wave("b")) {
        let expected = 0.75 * drive;
        let allowed = tolerances.voltage_reltol * expected + tolerances.voltage_abstol;
        assert!(
            (b - expected).abs() <= allowed,
            "V(b) = {b:.6e} at {time:.6e} s, expected {expected:.6e}"
        );
    }
}

/// A capacitor of zero farads is no capacitor: the run takes the same points
/// with it as without, and every point has the same voltage to rounding.
#[test]
fn a_capacitor_of_zero_farads_leaves_the_others_as_they_are() {
    for circuit in [
        "v1 in 0 pulse(0 1 1u 10n 10n 5u 20u)\nr1 in out 1k\nc1 out 0 1n",
        "v1 in 0 pulse(0 1 1u 10n 10n 5u 20u)\nr1 in a 10\nl1 a out 10u\nc1 out 0 1n\nr2 out 0 1k",
        "v1 in 0 sin(0 10 100k)\nd1 in out d1\n.model d1 d(is=1n cjo=10p)\nc1 out 0 10n\nr2 out 0 1k",
        "v1 in 0 sin(0 1 100k)\nb1 0 out i=1m*tanh(10*v(in))\nc1 out 0 1n\nr2 out 0 1k",
        "v1 in 0 sin(0.65 0.02 100k)\nv2 cc 0 10\nr1 cc out 1k\nq1 out in 0 qn\n\
         .model qn npn(is=1e-15 bf=100 cje=1p cjc=1p tf=0.1n)\nc1 out 0 1n",
        "v1 in 0 pulse(0 5 1u 10n 10n 5u 20u)\nv2 cc 0 5\nr1 cc out 1k\nm1 out in 0 0 mn w=10u l=1u\n\
         .model mn nmos(vto=1 kp=100u)\nc1 out 0 1n",
    ] {
        let [with, without] = ["c2 out 0 0\n", ""].map(|zero| {
            let netlist = Netlist::parse(&format!("* zero farads\n{circuit}\n{zero}.end\n"))
                .expect("deck parses");
            let result = Engine::default()
                .run_tran(&netlist, 10.0e-6, 10.0e-9)
                .unwrap_or_else(|error| panic!("{circuit}\n{zero}: {error}"));
            let out = result
                .node_names
                .iter()
                .position(|node| node.eq_ignore_ascii_case("out"))
                .expect("out is a node");
            (result.time, result.voltages[out].clone())
        });
        assert_eq!(with.0, without.0, "{circuit}");
        for (time, (with, without)) in with.0.iter().zip(with.1.iter().zip(&without.1)) {
            assert!(
                (with - without).abs() <= 1e-9,
                "{circuit}\nat {time:e} s: {with:e} against {without:e}"
            );
        }
    }
}

#[test]
fn a_large_uic_guess_does_not_erase_the_first_linear_solution() {
    use rspice_core::NoAbort;
    use rspice_core::engine::TransientStartupMode;

    // The series case can leave a large intermediate error after a first
    // restamp. The control with zero on both nodes must finish in one solve.
    for (links, x0, z0, held) in [
        ("R1 x z 1k", 1e16, 0.0, 0.75),
        ("R1 x y 17\nR2 y z 31", 1e40, 1e40, 0.75),
        ("R1 x z 1k", 0.0, 0.0, 0.0),
    ] {
        let deck = Netlist::parse(&format!(
            "open load\n{links}\nRz z 0 1k\nVh z 0 {held}\n.ic V(x)={x0:e} V(z)={z0:e}\n.end",
        ))
        .unwrap();
        let engine = Engine::default();
        let result = engine
            .run_tran_with_startup_mode_and_abort(
                &deck,
                1e-9,
                1e-10,
                TransientStartupMode::Uic,
                &NoAbort,
            )
            .unwrap();
        let x = result.try_voltage_waveform_named("x").unwrap();
        assert_eq!(x[0], x0);
        // With no storage or load on x, it must immediately follow z.
        assert!(x[1..].iter().all(|v| (v - held).abs() < 1e-10), "{x:?}");
        if x0 == 0.0 {
            assert_eq!(
                engine.convergence_quality().total_iterations,
                result.time.len() - 1
            );
        }
    }
}

#[test]
fn a_large_falling_edge_preserves_the_small_norton_bias() {
    let deck = Netlist::parse(
        "falling step\nR1 x z 1k\nRz z 0 1k\nI1 0 x .75m\n\
         Vh z 0 PWL(0 1e16 1u 1e16 1u 0 2u 0)\n.end",
    )
    .unwrap();
    let result = Engine::default().run_tran(&deck, 1.1e-6, 1e-8).unwrap();
    let x = result.try_voltage_waveform_named("x").unwrap();
    for (&t, &v) in result.time.iter().zip(x) {
        if t > 1e-6 {
            assert!((v - 0.75).abs() < 1e-10, "V(x)={v} at {t}");
        }
    }
}
