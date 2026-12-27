use rspice_core::NoAbort;
use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect, TransientCheckpoint};
use rspice_core::netlist::Netlist;

#[test]
fn matched_line_events_preserve_small_currents_in_both_source_orders() {
    // A line arrival projects the entire circuit at the event. The
    // independent and behavioral 100 A cancel, leaving only the ramp.
    for pair in [
        "B1 out 0 I=100\nB2 0 out I={1f*(1+time*1e8)}",
        "B2 0 out I={1f*(1+time*1e8)}\nB1 out 0 I=100",
    ] {
        let deck = Netlist::parse(&format!(
            "line events\nV1 in 0 1\nT1 in 0 far 0 Z0=50 TD=1n\nRL far 0 50\n\
             I1 0 out 100\n{pair}\nR1 out 0 1e15\n.options gmin=0 abstol=1e-18\n.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, 1e-8, 1e-9).unwrap();
        let voltage = result.try_voltage_waveform_named("out").unwrap();
        for (&t, &v) in result.time.iter().zip(voltage) {
            assert!((v - (1. + t * 1e8)).abs() < 1e-9, "{pair} {t} {v}");
        }
    }
}

#[test]
fn finite_behavioral_current_controls_drive_the_analytic_delayed_rl_wave() {
    use rspice_core::engine::{TransientCheckpointEncoding, TransientStartupMode};
    let omega = std::f64::consts::TAU * 1e9;
    let reactance = omega * 1e-6;
    let current = |time: f64| {
        let time = time.max(0.0);
        1e-3 * (1000.0 * (omega * time).sin() - reactance * (omega * time).cos()
            + reactance * (-time / 1e-9).exp())
            / (1e6 + reactance * reactance)
    };
    for dialect in [
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
        SpiceDialect::BestAvailable,
    ] {
        // Independent refinement bounds each dialect's event-restart error
        // below the same 10 pA analytic-current gate.
        let max_step = if dialect == SpiceDialect::BestAvailable {
            0.125e-12
        } else {
            0.5e-12
        };
        let mut config = SimulationConfig::default().with_spice_dialect(dialect);
        config.convergence_config.gmin_target = 0.0;
        let engine = Engine::new(config);
        for control in ["L1", "R1"] {
            let source = Netlist::parse(&format!("finite-current line drive\nVD drive 0 DC 0 SIN(0 1m 1G)\nR1 drive coil 1k\nL1 coil 0 1u\nB1 0 near I={{I({control})^1}}\nT1 near 0 far 0 Z0=50 TD=1n\nRL far 0 50\n.options device zeroresistancetol=1k\n.options GMIN=0 RELTOL=1e-7 VNTOL=1e-10 ABSTOL=1e-16\n.save v(far) i(b1)\n.end\n")).unwrap();
            let (full, checkpoints) = engine
                .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                    &source,
                    2.5e-9,
                    max_step,
                    TransientStartupMode::OperatingPoint,
                    &[1.2e-9],
                    &rspice_core::NoAbort,
                )
                .unwrap();
            let voltage = full.try_voltage_waveform_named("far").unwrap();
            let forcing = full.try_branch_current_waveform_named("b1").unwrap();
            for ((&time, &voltage), &forcing) in full.time.iter().zip(voltage).zip(forcing) {
                assert!(
                    (voltage - 50.0 * current(time - 1e-9)).abs() < 2e-9,
                    "{dialect:?}/{control}: delayed RL voltage at {time:e}"
                );
                assert!(
                    (forcing - current(time)).abs() < 1e-11,
                    "{dialect:?}/{control}: RL current at {time:e}: {forcing:e} vs {:e}",
                    current(time),
                );
            }
            let checkpoint = TransientCheckpoint::from_bytes(
                &checkpoints[0]
                    .checkpoint
                    .to_bytes(TransientCheckpointEncoding::Packed)
                    .unwrap(),
            )
            .unwrap();
            let (resumed, _) = engine
                .run_tran_resume_with_abort(
                    &source,
                    &checkpoint,
                    2.5e-9,
                    max_step,
                    &rspice_core::NoAbort,
                )
                .unwrap();
            let seam = full
                .time
                .iter()
                .position(|time| *time == resumed.time[0])
                .unwrap();
            assert_eq!(resumed.time, full.time[seam..]);
            for (actual, expected) in [
                (
                    resumed.try_voltage_waveform_named("far").unwrap(),
                    &voltage[seam..],
                ),
                (
                    resumed.try_branch_current_waveform_named("b1").unwrap(),
                    &forcing[seam..],
                ),
            ] {
                assert_eq!(actual.len(), expected.len());
                for (&actual, &expected) in actual.iter().zip(expected) {
                    assert_eq!(actual.to_bits(), expected.to_bits());
                }
            }
            assert_eq!(engine.convergence_quality().force_accepted_points, 0);
        }
    }
}

#[test]
fn controlled_current_drive_preserves_line_waves_and_current_observations_on_resume() {
    for (control, name) in [
        ("E1 ctrl 0 input 0 2", "e1"),
        (
            "RC input 0 1\nH1 ctrl 0 RC 2\n.options device zeroresistancetol=1",
            "h1",
        ),
        ("VS input sense 0\nRC sense 0 1k\nH1 ctrl 0 VS 2k", "h1"),
        ("VS sense input 0\nRC sense 0 1k\nH1 ctrl 0 VS -2k", "h1"),
    ] {
        let source=Netlist::parse(&format!("controlled matched line\nV1 input 0 SIN(0 .5 1G)\n{control}\nG1 0 near ctrl 0 1m\nT1 near 0 far 0 Z0=50 TD=1n\nRL far 0 50\n.options GMIN=0 RELTOL=1e-7 VNTOL=1e-10 ABSTOL=1e-16\n.save v(far) i(g1) i({name})\n.end\n")).unwrap();
        for dialect in [
            SpiceDialect::Ngspice,
            SpiceDialect::Xyce,
            SpiceDialect::BestAvailable,
        ] {
            let mut config = SimulationConfig::default().with_spice_dialect(dialect);
            config.convergence_config.gmin_target = 0.0;
            let engine = Engine::new(config);
            let full = engine.run_tran(&source, 2.5e-9, 2e-12).unwrap();
            let (_, checkpoint) = engine
                .run_tran_checkpointed_with_abort(&source, 1.2e-9, 2e-12, &rspice_core::NoAbort)
                .unwrap();
            let checkpoint = checkpoint.into_checkpoint().unwrap();
            let (resumed, _) = engine
                .run_tran_resume_with_abort(
                    &source,
                    &checkpoint,
                    2.5e-9,
                    2e-12,
                    &rspice_core::NoAbort,
                )
                .unwrap();
            for result in [&full, &resumed] {
                let voltage = result.try_voltage_waveform_named("far").unwrap();
                let current = result.try_branch_current_waveform_named("g1").unwrap();
                for (index, &time) in result.time.iter().enumerate() {
                    let phase = std::f64::consts::TAU * 1e9;
                    let wave = 0.05 * (phase * (time - 1e-9).max(0.0)).sin();
                    assert!(
                        (voltage[index] - wave).abs() < 5e-6,
                        "{dialect:?}: far at {time:e}"
                    );
                    assert!((current[index] - 0.001 * (phase * time).sin()).abs() < 1e-12);
                }
                assert!(
                    result
                        .try_branch_current_waveform_named(name)
                        .unwrap()
                        .iter()
                        .all(|&current| current.abs() < 1e-16)
                );
                assert!(
                    result
                        .current_impulses
                        .as_ref()
                        .unwrap()
                        .iter()
                        .all(|trace| trace.complete)
                );
                assert_eq!(result.time.last(), Some(&2.5e-9));
            }
            assert!(
                full.time
                    .iter()
                    .any(|&time| (time - 1e-9).abs() <= 8.0 * f64::EPSILON * 1e-9)
            );
            assert_eq!(engine.convergence_quality().force_accepted_points, 0);
        }
    }
}

#[test]
fn smooth_behavioral_drive_preserves_matched_line_delay_and_continuation() {
    let deck = Netlist::parse(
        "behavioral matched line\nBD drive 0 V={sin(2*pi*1e9*time)}\nRS drive near 50\nT1 near 0 far 0 Z0=50 TD=1n\nRL far 0 50\n.options GMIN=0 RELTOL=1e-7 VNTOL=1e-10 ABSTOL=1e-16\n.save v(far)\n.end\n",
    ).unwrap();
    for dialect in [
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
        SpiceDialect::BestAvailable,
    ] {
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        let result = engine.run_tran(&deck, 2.5e-9, 2e-12).unwrap();
        let (_, checkpoint) = engine
            .run_tran_checkpointed_with_abort(&deck, 1.2e-9, 2e-12, &rspice_core::NoAbort)
            .unwrap();
        let checkpoint = checkpoint.into_checkpoint().unwrap();
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&deck, &checkpoint, 2.5e-9, 2e-12, &rspice_core::NoAbort)
            .unwrap();
        for result in [&result, &resumed] {
            for (&time, &voltage) in result
                .time
                .iter()
                .zip(result.try_voltage_waveform_named("far").unwrap())
            {
                let expected = 0.5 * (std::f64::consts::TAU * 1e9 * (time - 1e-9).max(0.0)).sin();
                // Linear wave-history interpolation at 2 ps contributes at
                // most 1e-5 V for this tone; include a bounded solve margin.
                assert!(
                    (voltage - expected).abs() < 5e-5,
                    "{dialect:?} at {time:e}: {voltage:e} vs {expected:e}"
                );
            }
            assert_eq!(result.time.last(), Some(&2.5e-9));
            assert!(
                result
                    .current_impulses
                    .as_ref()
                    .unwrap()
                    .iter()
                    .all(|trace| trace.complete)
            );
            if result.time[0] < 1e-9 {
                assert!(
                    result
                        .time
                        .iter()
                        .any(|&time| (time - 1e-9).abs() <= 8.0 * f64::EPSILON * 1e-9),
                    "{dialect:?}: missing first wavefront in {:?}; nearest {:?}",
                    result.time.first(),
                    result
                        .time
                        .iter()
                        .min_by(|a, b| (**a - 1e-9).abs().total_cmp(&(**b - 1e-9).abs()))
                );
            }
        }
        assert_eq!(engine.convergence_quality().force_accepted_points, 0);
    }
}

/// The rounding of a solve of a handful of unknowns of a volt: a few dozen
/// roundings.
const DC_ROUNDING: f64 = 64.0 * f64::EPSILON;

#[test]
fn loaded_lossless_line_preserves_dc_bias_through_startup_and_resume() {
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        for (near_reference, far_reference, polarity) in
            [(0.0, 0.0, 1.0), (3.0, -2.0, 1.0), (3.0, -2.0, -1.0)]
        {
            let (near_port, far_port) = if polarity > 0.0 {
                ("near nr", "far fr")
            } else {
                ("nr near", "fr far")
            };
            let deck = Netlist::parse(&format!(
                "biased delay line\nVNR nr 0 {near_reference}\nVFR fr 0 {far_reference}\n\
                 VDRIVE drive nr {}\nRS drive near 25\nT1 {near_port} {far_port} Z0=50 TD=1u\n\
                 RL far fr 75\n.save all\n.end\n",
                polarity * 2.0,
            ))
            .unwrap();
            let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
            let dc = engine.run_dc_op(&deck).unwrap();
            // 20 mA through the line's DC resistance, 1e-12 of its 50 ohm,
            // and a solve's rounding of the 3 V rails at the operating point
            // and once per transit of the 1 us line after it.
            let bound = 1e-12 * 50.0 * 20e-3 + 5.0 * DC_ROUNDING * 3.0;
            for (node, reference) in [("near", near_reference), ("far", far_reference)] {
                let voltage = polarity * (dc.try_voltage_named(node).unwrap() - reference);
                assert!(
                    (voltage - 1.5).abs() <= bound,
                    "{dialect:?}: {node} DC={voltage}"
                );
            }
            let (first, checkpoint) = engine
                .run_tran_checkpointed_with_abort(&deck, 0.75e-6, 0.125e-6, &rspice_core::NoAbort)
                .unwrap();
            let checkpoint = checkpoint.into_checkpoint().unwrap();
            let checkpoint = TransientCheckpoint::from_text(&checkpoint.to_text()).unwrap();
            let (resumed, _) = engine
                .run_tran_resume_with_abort(
                    &deck,
                    &checkpoint,
                    3.25e-6,
                    0.125e-6,
                    &rspice_core::NoAbort,
                )
                .unwrap();
            for result in [&first, &resumed] {
                for (node, reference) in [("near", near_reference), ("far", far_reference)] {
                    for (&time, &voltage) in result
                        .time
                        .iter()
                        .zip(result.try_voltage_waveform_named(node).unwrap())
                    {
                        let voltage = polarity * (voltage - reference);
                        assert!(
                            (voltage - 1.5).abs() <= bound,
                            "{dialect:?}, refs={near_reference}/{far_reference}, polarity={polarity}: {node} at {time:e} = {voltage}"
                        );
                    }
                }
            }
            assert_eq!(engine.convergence_quality().force_accepted_points, 0);
        }
    }
}

/// At DC a lossless line is a connection: its ends at one voltage, and the
/// current entering one port leaving the other. From 1 V through 50 Ω into
/// 50 Ω both ends sit at 0.5 V at the operating point, at every point of a DC
/// sweep (`VIN/2`), and through a transient that starts from that bias, to
/// the rounding of the solve and the drop of at most 20 mA on the line's DC
/// resistance, 1e-12 of its 50 Ω.
#[test]
fn a_lossless_line_connects_its_ends_at_dc() {
    const TOLERANCE: f64 = DC_ROUNDING + 1e-12 * 50.0 * 20e-3;
    let deck = Netlist::parse(
        "lossless line at dc\nVIN in 0 1\nRS in p1 50\nT1 p1 0 p2 0 Z0=50 TD=1n\n\
         RL p2 0 50\n.end\n",
    )
    .unwrap();
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        let dc = engine.run_dc_op(&deck).unwrap();
        for node in ["p1", "p2"] {
            let voltage = dc.try_voltage_named(node).unwrap();
            assert!(
                (voltage - 0.5).abs() <= TOLERANCE,
                "{dialect:?}: OP V({node}) = {voltage}"
            );
        }
        for (drive, point) in engine.run_dc_sweep(&deck, "VIN", -1.0, 2.0, 0.5).unwrap() {
            for node in ["p1", "p2"] {
                let voltage = point.try_voltage_named(node).unwrap();
                assert!(
                    (voltage - drive / 2.0).abs() <= TOLERANCE,
                    "{dialect:?}: DC sweep V({node}) = {voltage} at VIN = {drive}"
                );
            }
        }
        let result = engine.run_tran(&deck, 3.0e-9, 0.1e-9).unwrap();
        for node in ["p1", "p2"] {
            for (&time, &voltage) in result
                .time
                .iter()
                .zip(result.try_voltage_waveform_named(node).unwrap())
            {
                assert!(
                    (voltage - 0.5).abs() <= TOLERANCE,
                    "{dialect:?}: V({node}) = {voltage} at {time:e}"
                );
            }
        }
    }
}

/// The coupler's lines, in the order p1-p2, p2-p3, p3-p4, p4-p1.
const COUPLER_LINES: [f64; 4] = [35.355, 50.0, 35.355, 50.0];
const COUPLER_DELAY: f64 = 0.25e-9;

/// A branch-line coupler: four lossless lines in a loop, port one driven
/// by `source` through 50 Ω and every other port at 50 Ω.
fn coupler_deck(source: &str) -> Netlist {
    let [t1, t2, t3, t4] = COUPLER_LINES;
    Netlist::parse(&format!(
        "branch-line coupler\nV1 s 0 {source}\nRS s p1 50\n\
         T1 p1 0 p2 0 Z0={t1} TD=0.25n\nT2 p2 0 p3 0 Z0={t2} TD=0.25n\n\
         T3 p3 0 p4 0 Z0={t3} TD=0.25n\nT4 p4 0 p1 0 Z0={t4} TD=0.25n\n\
         R2 p2 0 50\nR3 p3 0 50\nR4 p4 0 50\n.end\n"
    ))
    .unwrap()
}

/// Lossless lines may close a loop at DC, with each other, an inductor or
/// voltage sources: every node keeps the voltage the loop's one connection
/// gives it, to the solve's rounding and the drop on the lines' DC
/// resistance, 1e-12 of their impedance, of all the current the source
/// gives. GMIN has no part in it.
#[test]
fn loops_of_lossless_lines_solve_their_operating_point() {
    let deck = |body: &str| Netlist::parse(&format!("line loop\n{body}\n.end\n")).unwrap();
    let parallel = "V1 s 0 1\nRS s p1 50\nT1 p1 0 p2 0 Z0=50 TD=1n\n\
                    T2 p1 0 p2 0 Z0=75 TD=2n\nRL p2 0 50";
    let cases = [
        (
            "coupler",
            coupler_deck("DC 1"),
            &[("p1", 0.25), ("p2", 0.25), ("p3", 0.25), ("p4", 0.25)][..],
            170.71 * 15e-3,
        ),
        (
            "parallel lines",
            deck(parallel),
            &[("p1", 0.5), ("p2", 0.5)],
            125.0 * 10e-3,
        ),
        (
            "parallel lines without GMIN",
            deck(&format!("{parallel}\n.options gmin=0")),
            &[("p1", 0.5), ("p2", 0.5)],
            125.0 * 10e-3,
        ),
        (
            "line across an inductor",
            deck("V1 a 0 1\nL1 a b 1u\nT1 a 0 b 0 Z0=50 TD=1n\nRL b 0 50"),
            &[("a", 1.0), ("b", 1.0)],
            50.0 * 20e-3,
        ),
        (
            "line between voltage sources",
            deck("V1 a 0 0\nT1 a 0 b 0 Z0=50 TD=1n\nVSH b 0 0"),
            &[("a", 0.0), ("b", 0.0)],
            0.0,
        ),
    ];
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        for (name, netlist, nodes, drop) in &cases {
            let op = engine
                .run_dc_op(netlist)
                .unwrap_or_else(|error| panic!("{dialect:?}: {name}: {error}"));
            for &(node, want) in *nodes {
                let got = op.try_voltage_named(node).unwrap();
                assert!(
                    (got - want).abs() <= DC_ROUNDING + 1e-12 * drop,
                    "{dialect:?}: {name}: V({node}) = {got} against {want}"
                );
            }
        }
    }
}

/// The coupler's port voltages per volt of its source, by its symmetry
/// about the plane that halves lines two and four: an even drive leaves
/// their halves open stubs, an odd one shorted, and each half circuit is
/// line one between two stubs.
fn coupler_response(omega: f64) -> [num_complex::Complex64; 4] {
    use num_complex::Complex64;
    let theta = omega * COUPLER_DELAY;
    let [through, branch, ..] = COUPLER_LINES;
    let half = |stub: f64| {
        let stub = Complex64::new(0.0, stub / branch);
        let load = 1.0 / 50.0 + stub;
        let near = theta.cos() + Complex64::new(0.0, through * theta.sin()) * load;
        let current = Complex64::new(0.0, theta.sin() / through) + theta.cos() * load;
        let far = 0.5 / (near + 50.0 * (current + stub * near));
        (far * near, far)
    };
    let (even_near, even_far) = half((theta / 2.0).tan());
    let (odd_near, odd_far) = half(-1.0 / (theta / 2.0).tan());
    [
        even_near + odd_near,
        even_far + odd_far,
        even_far - odd_far,
        even_near - odd_near,
    ]
}

/// The coupler's AC is its closed form to the rounding of the solve and of
/// the phase its four lines add up to.
#[test]
fn a_loop_of_lossless_lines_answers_ac_with_its_closed_form() {
    let deck = coupler_deck("DC 1 AC 1");
    for frequency in [0.3e9, 0.9e9, 1.0e9, 1.1e9] {
        let omega = std::f64::consts::TAU * frequency;
        let point = Engine::default()
            .run_ac(&deck, &[frequency])
            .unwrap()
            .remove(0);
        for (node, want) in ["p1", "p2", "p3", "p4"]
            .into_iter()
            .zip(coupler_response(omega))
        {
            let index = point
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case(node));
            let got = point.voltages[index.unwrap()];
            assert!(
                (got - want).norm() <= DC_ROUNDING * (1.0 + 4.0 * omega * COUPLER_DELAY),
                "V({node}) {got} at {frequency:e} Hz against {want}"
            );
        }
    }
}

/// The coupler's port voltages at `time` under `source`, constant before
/// zero, by its waves: what reaches a port left the far end of its line one
/// delay earlier, `v + Z0·i`, and each port's currents add up to zero. All
/// delays are equal, so the instants `time - k·TD` form a recursion of their
/// own, from the operating point.
fn coupler_waves(time: f64, source: impl Fn(f64) -> f64) -> [f64; 4] {
    let dc = source(-1.0) / 4.0;
    let mut volts = [dc; 4];
    // Current into line k at its first end and at its second.
    let share = dc / 50.0;
    let mut currents = [
        [2.0 * share, -2.0 * share],
        [share, -share],
        [0.0, 0.0],
        [-share, share],
    ];
    let transits = (time / COUPLER_DELAY).floor() as i32;
    for step in (0..=transits.max(0)).rev() {
        let now = time - f64::from(step) * COUPLER_DELAY;
        let arriving: [[f64; 2]; 4] = std::array::from_fn(|k| {
            let z = COUPLER_LINES[k];
            [
                volts[(k + 1) % 4] + z * currents[k][1],
                volts[k] + z * currents[k][0],
            ]
        });
        volts = std::array::from_fn(|port| {
            let before = (port + 3) % 4;
            let (out, back) = (1.0 / COUPLER_LINES[port], 1.0 / COUPLER_LINES[before]);
            let drive = if port == 0 { source(now) / 50.0 } else { 0.0 };
            (arriving[port][0] * out + arriving[before][1] * back + drive)
                / (out + back + 1.0 / 50.0)
        });
        currents = std::array::from_fn(|k| {
            let z = COUPLER_LINES[k];
            [
                (volts[k] - arriving[k][0]) / z,
                (volts[(k + 1) % 4] - arriving[k][1]) / z,
            ]
        });
    }
    volts
}

/// The operating point leaves the current around a loop of lossless lines to
/// rounding. Any such current is a steady state of the loop, so a transient
/// from that bias holds the coupler's ports still, to a solve's rounding at
/// the operating point and at each transit after it.
#[test]
fn a_loop_of_lossless_lines_holds_its_bias_through_a_transient() {
    let stop = 3e-9;
    let bound = DC_ROUNDING * (1.0 + stop / COUPLER_DELAY) + 1e-12 * 170.71 * 15e-3;
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        let result = engine
            .run_tran(&coupler_deck("DC 1"), stop, 20e-12)
            .unwrap();
        for node in ["p1", "p2", "p3", "p4"] {
            let wave = result.try_voltage_waveform_named(node).unwrap();
            for (&time, &voltage) in result.time.iter().zip(wave) {
                assert!(
                    (voltage - 0.25).abs() <= bound,
                    "{dialect:?}: V({node}) = {voltage} at {time:e}"
                );
            }
        }
    }
}

/// A pulse on the biased coupler goes round its loop as its waves do: to a
/// solve's rounding of its 2 V, and of a corner's time on its 10 V/ns edges,
/// at every transit, from the operating point the line's DC resistance
/// leaves.
#[test]
fn a_pulse_goes_round_a_loop_of_lossless_lines() {
    let stop = 3e-9;
    let source = |time: f64| match time {
        t if t <= 0.1e-9 => 1.0,
        t if t < 0.2e-9 => 1.0 + (t - 0.1e-9) / 0.1e-9,
        t if t <= 0.6e-9 => 2.0,
        t if t < 0.7e-9 => 2.0 - (t - 0.6e-9) / 0.1e-9,
        _ => 1.0,
    };
    let bound = (2.0 * DC_ROUNDING + 1e10 * f64::EPSILON * stop) * (1.0 + stop / COUPLER_DELAY)
        + 1e-12 * 170.71 * 15e-3;
    for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        let result = engine
            .run_tran(&coupler_deck("PULSE(1 2 .1n .1n .1n .4n 1u)"), stop, 20e-12)
            .unwrap();
        let mut worst = (0.0_f64, 0.0, 0);
        for (port, node) in ["p1", "p2", "p3", "p4"].into_iter().enumerate() {
            let wave = result.try_voltage_waveform_named(node).unwrap();
            for (&time, &voltage) in result.time.iter().zip(wave) {
                let error = (voltage - coupler_waves(time, source)[port]).abs();
                if error > worst.0 {
                    worst = (error, time, port + 1);
                }
            }
        }
        assert!(
            worst.0 <= bound,
            "{dialect:?}: off by {:e} at {:e} on port {}",
            worst.0,
            worst.1,
            worst.2
        );
    }
}
#[test]
fn native_diode_storage_has_finite_current_at_line_arrival_and_packed_restart() {
    let deck = Netlist::parse("diode line arrival\nV1 s 0 PWL(0 0 .5n 0 .5n 1 2n 1)\nRS s near 50\nT1 near 0 far 0 Z0=50 TD=1n\nRL far 0 50\nD1 far 0 dm\n.model dm D(IS=1e-30 CJO=1p VJ=1 M=0)\n.options GMIN=0 RELTOL=1e-7 ABSTOL=1e-16 VNTOL=1e-10 CHGTOL=1e-26\n.save v(far) i(d1)\n.end\n").unwrap();
    let arrival = 0.5e-9 + 1e-9;
    for dialect in [
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
        SpiceDialect::BestAvailable,
    ] {
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        let (result, checkpoints) = engine
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &deck,
                1.51e-9,
                1e-12,
                rspice_core::engine::TransientStartupMode::OperatingPoint,
                &[arrival],
                &rspice_core::NoAbort,
            )
            .unwrap();
        let index = result
            .time
            .iter()
            .position(|time| *time == arrival)
            .unwrap();
        let v = result.try_voltage_waveform_named("far").unwrap();
        let i = result.try_branch_current_waveform_named("d1").unwrap();
        assert!(
            v[index].abs() < 1e-10,
            "{dialect:?}: junction charge remains continuous"
        );
        // The arrival row is its left limit, before the wave has reached the
        // junction, as ngspice publishes it; the finite current follows it.
        assert!(
            i[index].abs() < 1e-10,
            "{dialect:?}: the arrival row is its left limit"
        );
        for (&time, (&voltage, &current)) in result.time[index + 1..]
            .iter()
            .zip(v[index + 1..].iter().zip(&i[index + 1..]))
        {
            let decay = (-(time - arrival) / 25e-12).exp();
            assert!((voltage - 0.5 * (1.0 - decay)).abs() < 3e-3);
            assert!((current - 0.02 * decay).abs() < 1.2e-4);
        }
        let packed = checkpoints[0]
            .checkpoint
            .to_bytes(rspice_core::engine::TransientCheckpointEncoding::Packed)
            .unwrap();
        let checkpoint = TransientCheckpoint::from_bytes(&packed).unwrap();
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&deck, &checkpoint, 1.51e-9, 1e-12, &rspice_core::NoAbort)
            .unwrap();
        assert_eq!(
            resumed.try_branch_current_waveform_named("d1").unwrap()[0].to_bits(),
            i[index].to_bits()
        );
        assert!(
            result
                .current_impulses
                .as_ref()
                .unwrap()
                .iter()
                .all(|trace| trace.complete
                    && trace
                        .points
                        .iter()
                        .all(|point| point.charge_coulombs.abs() < 1e-24))
        );
    }
}

#[test]
fn capacitor_ic_current_tracks_a_matched_line_arrival() {
    use rspice_core::numerics::integration::IntegrationMethod;
    let deck = Netlist::parse("Capacitor IC at a line load\nV1 source 0 PWL(0 0 1n 0 1n 1 4n 1)\nRS source near 50\nT1 near 0 far 0 Z0=50 TD=1n\nRL far 0 50\nC1 far 0 10p IC=0\n.options GMIN=0 RELTOL=1e-7 VNTOL=1e-10 ABSTOL=1e-16 CHGTOL=1e-27\n.save all\n.end\n").unwrap();
    for method in [
        IntegrationMethod::Trapezoidal,
        IntegrationMethod::Gear2,
        IntegrationMethod::TrapGear,
    ] {
        let mut config = SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce);
        config.integration_method = method;
        config.convergence_config.gmin_target = 0.0;
        config.max_timestep = 0.5e-12;
        config.min_timestep = 0.5e-15;
        let engine = Engine::new(config);
        let (full, saved) = engine
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &deck,
                3.2e-9,
                0.5e-12,
                rspice_core::engine::TransientStartupMode::OperatingPoint,
                &[2e-9, 2.3e-9],
                &rspice_core::NoAbort,
            )
            .unwrap();
        let voltage = full.try_voltage_waveform_named("far").unwrap();
        let current = full.try_branch_current_waveform_named("c1").unwrap();
        // The incident half-volt step arrives at 2 ns. The 50-ohm line
        // and 50-ohm termination drive C through 25 ohms: tau=.25 ns. The
        // arrival row is its left limit, as ngspice publishes it.
        for (i, &time) in full.time.iter().enumerate() {
            let decay = if time <= 2e-9 {
                0.0
            } else {
                (-(time - 2e-9) / 0.25e-9).exp()
            };
            let expected = if time <= 2e-9 {
                0.0
            } else {
                0.5 * (1.0 - decay)
            };
            assert!(
                (voltage[i] - expected).abs() < 3e-6,
                "{method:?} at {time:e}: {} != {expected}",
                voltage[i]
            );
            assert!((current[i] - 0.02 * decay).abs() < 1.2e-7);
        }
        let trace = full.current_impulses.as_ref().unwrap().iter().find(|trace| matches!(&trace.owner, rspice_core::CurrentImpulseOwner::Branch {branch_name} if branch_name.eq_ignore_ascii_case("c1"))).unwrap();
        assert!(
            trace.complete && trace.points.is_empty() && trace.derivatives.is_empty(),
            "{trace:?}"
        );
        for saved in saved {
            let checkpoint = TransientCheckpoint::from_bytes(
                &saved
                    .checkpoint
                    .to_bytes(rspice_core::engine::TransientCheckpointEncoding::Packed)
                    .unwrap(),
            )
            .unwrap();
            let (resumed, _) = engine
                .run_tran_resume_with_abort(
                    &deck,
                    &checkpoint,
                    3.2e-9,
                    0.5e-12,
                    &rspice_core::NoAbort,
                )
                .unwrap();
            let offset = full
                .time
                .iter()
                .position(|&time| time == checkpoint.time)
                .unwrap();
            assert_eq!(resumed.time, full.time[offset..]);
            for (actual, expected) in resumed
                .voltages
                .iter()
                .zip(&full.voltages)
                .chain(resumed.branch_currents.iter().zip(&full.branch_currents))
            {
                assert_eq!(actual, &expected[offset..]);
            }
        }
    }
}

#[test]
fn prescribed_capacitor_load_preserves_the_analytic_line_arrival() {
    // A matched source absorbs the reflection. After the 1 ns arrival the
    // line is a 1 V Thevenin drive with R=50 ohms. For C=C0*(1+t/T),
    // d(CV)/dt=(1-V)/R gives V=(1-(2/(1+t/T))^11)/1.1.
    let deck = Netlist::parse("Time capacitor on matched line\nV1 input 0 PWL(0 0 0 1 3n 1)\nR1 input near 50\nT1 near 0 out 0 Z0=50 TD=1n\nC1 out 0 C={2p*(1+time/1n)} IC=0\n.options GMIN=0 RELTOL=1e-7 ABSTOL=1e-16 VNTOL=1e-10 CHGTOL=1e-27\n.save all\n.end\n").unwrap();
    let mut config = SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce);
    config.max_timestep = 0.25e-12;
    config.min_timestep = 1e-16;
    config.convergence_config.gmin_target = 0.0;
    let engine = Engine::new(config);
    let (result, checkpoints) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &deck,
            2.4e-9,
            0.25e-12,
            rspice_core::engine::TransientStartupMode::Uic,
            &[1e-9, 1.6e-9],
            &rspice_core::NoAbort,
        )
        .unwrap();
    let voltage = result.try_voltage_waveform_named("out").unwrap();
    let current = result.try_branch_current_waveform_named("c1").unwrap();
    for (i, &time) in result.time.iter().enumerate() {
        // The arrival row is its left limit, as ngspice publishes it.
        let arrived = time > 1e-9;
        let expected = if arrived {
            (1.0 - (2.0 / (1.0 + time / 1e-9)).powi(11)) / 1.1
        } else {
            0.0
        };
        assert!(
            (voltage[i] - expected).abs() < 3e-6,
            "t={time:e}: {} != {expected}",
            voltage[i]
        );
        let expected_current = if arrived {
            (1.0 - voltage[i]) / 50.0
        } else {
            0.0
        };
        assert!(
            (current[i] - expected_current).abs() < 1e-10,
            "t={time:e}: {} != {expected_current}",
            current[i]
        );
    }
    for saved in checkpoints {
        let bytes = saved
            .checkpoint
            .to_bytes(rspice_core::engine::TransientCheckpointEncoding::Packed)
            .unwrap();
        let checkpoint = TransientCheckpoint::from_bytes(&bytes).unwrap();
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&deck, &checkpoint, 2.4e-9, 0.25e-12, &rspice_core::NoAbort)
            .unwrap();
        let offset = result
            .time
            .iter()
            .position(|&time| time == checkpoint.time)
            .unwrap();
        assert_eq!(resumed.time, result.time[offset..]);
        for (actual, full) in resumed
            .voltages
            .iter()
            .zip(&result.voltages)
            .chain(resumed.branch_currents.iter().zip(&result.branch_currents))
        {
            assert_eq!(actual, &full[offset..]);
        }
    }
}

/// Xyce BUG 662's deck: a matched line driven by a pulse train. The 25.1 ns
/// pulse corner (2.51e-8) and the arrival of the 5.1 ns corner after two line
/// delays (2.5100000000000003e-8) are one instant computed two ways, one ulp
/// apart under a Xyce floor of 5.6e-23 s. Landing on the first left the second
/// unreachable ("physical source/delay event ... cannot be reached"); the two
/// land together on the later clock, and the matched line's waves stay exact.
/// Xyce's BUG 662 deck: a pulse train through a line matched at both ends.
/// What reaches the far end is absorbed there, so nothing travels back to
/// land with a pulse corner, and each corner lands on its own clock.
#[test]
fn a_line_matched_at_both_ends_sends_nothing_back_to_a_pulse_corner() {
    use rspice_core::engine::{ConvergenceConfig, TransientStartupMode};
    use rspice_core::numerics::integration::IntegrationMethod;
    let deck = Netlist::parse(
        "BUG 662\n\
         T_T1 near 0 far 0 TD=10e-9 Z0=50\n\
         R_R1 drive near 50\n\
         R_R2 far 0 50\n\
         V_V1 drive 0 PULSE(0 5 0 0.1e-9 0.1e-9 5e-9 25e-9)\n\
         .end\n",
    )
    .unwrap();
    // The Xyce suite's transient engine settings.
    let mut convergence_config = ConvergenceConfig::robust();
    convergence_config.voltage_reltol = 1.0e-4;
    let engine = Engine::new(SimulationConfig {
        max_iterations: SimulationConfig::default().max_iterations.max(1200),
        convergence_config,
        spice_dialect: SpiceDialect::Xyce,
        numerical_policy: Some(rspice_core::config::NumericalPolicy::XYCE),
        integration_method: IntegrationMethod::Trapezoidal,
        temperature: 300.15,
        transient_initial_timestep: Some(1.0e-10),
        ..SimulationConfig::default()
    });
    let result = engine
        .run_tran_with_startup_mode_and_abort(
            &deck,
            100.0e-9,
            10.0e-9,
            TransientStartupMode::OperatingPoint,
            &NoAbort,
        )
        .unwrap();
    assert_eq!(result.time.last().copied(), Some(100.0e-9));
    let corner: f64 = 25.0e-9 + 0.1e-9;
    assert!(result.time.contains(&corner));
    assert!(!result.time.contains(&corner.next_up()));

    // The source sees 50 ohms on each side, so the near end is half the pulse
    // and the far end is the near end ten nanoseconds earlier.
    let half_pulse = |time: f64| {
        if time < 0.0 {
            return 0.0;
        }
        let phase = time % 25.0e-9;
        2.5 * if phase < 0.1e-9 {
            phase / 0.1e-9
        } else if phase <= 5.1e-9 {
            1.0
        } else if phase < 5.2e-9 {
            (5.2e-9 - phase) / 0.1e-9
        } else {
            0.0
        }
    };
    let near = result.try_voltage_waveform_named("near").unwrap();
    let far = result.try_voltage_waveform_named("far").unwrap();
    for (index, &time) in result.time.iter().enumerate() {
        assert!(
            (near[index] - half_pulse(time)).abs() < 1.0e-6,
            "v(near) at {time:e}: {}",
            near[index]
        );
        assert!(
            (far[index] - half_pulse(time - 10.0e-9)).abs() < 1.0e-6,
            "v(far) at {time:e}: {}",
            far[index]
        );
    }
}

/// Xyce's TRANSLINE/transline_step deck at its first step, NL=5 and F=0.5 GHz:
/// a matched 10 ns line driven by a pulse train. The line owns the 25 ns
/// corner's arrival, rounded up, at 3.5000000000000002e-8 s, ulps after the
/// rounded sum 3.4999999999999996e-8 s. A stop on the sum would leave the
/// arrival a tail under the solver floor, and fitting that tail halved the
/// interval on every step, so a run crept onto each arrival through intervals
/// down to 1e-21 s. The run lands on the line's own arrival, never on the sum,
/// with no interval that short. Rows are Xyce 7.10's.
#[test]
fn a_breakpoint_ulps_before_a_line_arrival_lands_on_the_arrival() {
    use rspice_core::engine::{ConvergenceConfig, TransientStartupMode};
    use rspice_core::numerics::integration::IntegrationMethod;
    let deck = Netlist::parse(
        "transline_step\n\
         VIN in 0 PULSE(0 5 0 0.1N 0.1N 5N 25N)\n\
         RIN1 in near 50\n\
         TLINE1 near 0 far 0 Z0=50 F=0.5GHZ NL=5\n\
         RL1 far 0 50\n\
         .end\n",
    )
    .unwrap();
    // The Xyce suite's transient engine settings for this deck.
    let mut convergence_config = ConvergenceConfig::robust();
    convergence_config.voltage_reltol = 1.0e-4;
    let engine = Engine::new(SimulationConfig {
        max_iterations: SimulationConfig::default().max_iterations.max(1200),
        convergence_config,
        spice_dialect: SpiceDialect::Xyce,
        numerical_policy: Some(rspice_core::config::NumericalPolicy::XYCE),
        integration_method: IntegrationMethod::Trapezoidal,
        temperature: 300.15,
        transient_initial_timestep: Some(0.25e-9),
        ..SimulationConfig::default()
    });
    let result = engine
        .run_tran_with_startup_mode_and_abort(
            &deck,
            60.0e-9,
            6.0e-9,
            TransientStartupMode::OperatingPoint,
            &NoAbort,
        )
        .unwrap();
    // The rounded sum of the 25 ns corner and the delay, and the line's own arrival.
    let breakpoint: f64 = 25.0e-9 + 10.0e-9;
    let arrival: f64 = 25.0e-9_f64.next_up() + 10.0e-9;
    assert!(breakpoint < arrival);
    assert!(result.time.contains(&arrival));
    assert!(!result.time.contains(&breakpoint));
    let shortest = result
        .time
        .windows(2)
        .map(|pair| (pair[1] - pair[0], pair[1]))
        .fold((f64::INFINITY, 0.0), |a, b| if b.0 < a.0 { b } else { a });
    assert!(
        shortest.0 > 1.0e-17,
        "{} points; interval {:e} s before {:.17e} s",
        result.time.len(),
        shortest.0,
        shortest.1
    );

    // Xyce 7.10: time, V(near), V(far).
    let xyce = [
        (1.418799999999997e-8, 0.0, 2.5),
        (1.51e-8, 0.0, 2.5),
        (1.5100625e-8, 0.0, 2.484375000000003),
        (1.5105000000000002e-8, 0.0, 2.3749999999999623),
        (1.5140000000000002e-8, 0.0, 1.499999999999962),
        (1.518e-8, 0.0, 0.4999999999999867),
        (1.52e-8, 0.0, 0.0),
        (3.428800000000004e-8, 0.0, 0.0),
        (3.5e-8, 0.0, 0.0),
        (3.5000009765625e-8, 0.0, 0.0002441406250170789),
        (3.5000312500000004e-8, 0.0, 0.007812500000050217),
        (3.5002500000000005e-8, 0.0, 0.06250000000007086),
    ];
    let near = result.try_voltage_waveform_named("near").unwrap();
    let far = result.try_voltage_waveform_named("far").unwrap();
    let at = |values: &[f64], time: f64| {
        let high = result.time.partition_point(|&sample| sample < time);
        if result.time[high] == time {
            return values[high];
        }
        let (t0, t1) = (result.time[high - 1], result.time[high]);
        values[high - 1] + (values[high] - values[high - 1]) * (time - t0) / (t1 - t0)
    };
    for (time, v_near, v_far) in xyce {
        assert!(
            (at(near, time) - v_near).abs() < 1.0e-6,
            "v(near) at {time:e}"
        );
        assert!((at(far, time) - v_far).abs() < 1.0e-6, "v(far) at {time:e}");
    }
}

#[test]
fn a_short_line_reaches_each_arrival_when_the_steps_are_as_long_as_its_delay() {
    // Nothing but the line limits the steps here: its arrivals while the
    // sine's starting corner still reflects, then its delay. The 3 ns
    // arrival rounds up a unit in the last place, past `3 ns - TD`, and was
    // refused as reaching beyond accepted history.
    let deck = Netlist::parse(
        "short line\nV1 in 0 SIN(0 1 1meg)\nR1 in a 30\nT1 a 0 b 0 Z0=75 TD=1n\nR2 b 0 300\n.end\n",
    )
    .unwrap();
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&deck, 10e-9, 1e-6)
        .unwrap();
    // The closed form: the source wave and its reflections between the
    // mismatched ends, each round trip two delays later.
    let (rs, z0, rl, td): (f64, f64, f64, f64) = (30.0, 75.0, 300.0, 1e-9);
    let (launch, source_reflection, load_reflection) =
        (z0 / (rs + z0), (rs - z0) / (rs + z0), (rl - z0) / (rl + z0));
    let forward = |t: f64| {
        (0..)
            .map(|trip| t - 2.0 * f64::from(trip) * td)
            .take_while(|&delayed| delayed >= 0.0)
            .zip(0..)
            .map(|(delayed, trip)| {
                (source_reflection * load_reflection).powi(trip)
                    * launch
                    * (std::f64::consts::TAU * 1e6 * delayed).sin()
            })
            .sum::<f64>()
    };
    let near = result.try_voltage_waveform_named("a").unwrap();
    let far = result.try_voltage_waveform_named("b").unwrap();
    for (index, &time) in result.time.iter().enumerate() {
        for (node, voltage, expected) in [
            (
                "a",
                near[index],
                forward(time) + load_reflection * forward(time - 2.0 * td),
            ),
            (
                "b",
                far[index],
                (1.0 + load_reflection) * forward(time - td),
            ),
        ] {
            // Within VNTOL: the history is read over steps one delay long,
            // linearly between two events, |w''| TD^2/8 <= 3.5e-7 V here.
            assert!(
                (voltage - expected).abs() < 1e-6,
                "v({node}) at {time:e}: {voltage:e} vs {expected:e}"
            );
        }
    }
    assert!(result.time.contains(&3.0000000000000004e-9));
    assert!(
        result
            .time
            .windows(2)
            .all(|step| step[1] - step[0] <= td * (1.0 + 4.0 * f64::EPSILON))
    );
    assert_eq!(result.time.last(), Some(&10e-9));
}
