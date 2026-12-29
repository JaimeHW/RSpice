use rspice_core::NoAbort;
use rspice_core::ResourceLimits;
use rspice_core::abort_signal::ImmediateAbort;
use rspice_core::engine::{Engine, SimulationConfig, SimulationError};
use rspice_core::netlist::Netlist;

fn contains_time(events: &[f64], expected: f64) -> bool {
    let tolerance = 32.0 * f64::EPSILON * expected.abs().max(f64::MIN_POSITIVE);
    events
        .iter()
        .any(|event| (*event - expected).abs() <= tolerance)
}

fn event_deck() -> Netlist {
    Netlist::parse(
        "* independent source event schedule\n\
         Vpulse pulse 0 PULSE(0 1 1u 100n 200n 2u 5u)\n\
         Ipwl pwl 0 PWL(0 0 2u 1 4u 0)\n\
         Vquiet quiet 0 SIN(0 1 1k 3u)\n\
         Rpulse pulse 0 1k\n\
         Rpwl pwl 0 1k\n\
         Rquiet quiet 0 1k\n\
         .end\n",
    )
    .expect("event deck parses")
}

#[test]
fn repeating_pwl_events_preserve_distinct_authored_times_at_small_scales() {
    for scale in [1e-6, 1e-18, 1e-30] {
        let netlist = Netlist::parse(&format!(
            "scaled PWL events\nI1 0 out PWL(0 0 {scale:e} 1 {:e} 0) R=0\nR1 out 0 1\n.end\n",
            2.0 * scale,
        ))
        .unwrap();
        let events = Engine::default()
            .transient_source_event_times_with_abort(
                &netlist,
                6.5 * scale,
                scale / 16.0,
                &[],
                &NoAbort,
            )
            .unwrap();
        for knot in 0..=6 {
            assert!(
                contains_time(&events, f64::from(knot) * scale),
                "scale={scale:e}, knot={knot}: {events:?}"
            );
        }
        assert!(events.windows(2).all(|pair| pair[0] < pair[1]));
    }
}

#[test]
fn qspice_auto_edges_follow_the_card_and_the_original_stop_time() {
    use rspice_core::engine::{TransientCheckpoint, TransientCheckpointEncoding};
    use rspice_core::netlist::NetlistParseOptions;

    // The root only selects omission defaults. The library has the full
    // QSPICE profile, including inside wrappers and deferred subcircuits.
    let deck = "mixed profiles\n.options rspice_source=qspice\n.inc pulse.inc\n\
        Vroot root 0 PULSE(0 1 1n 0 0 7n 10n)\nR0 root 0 1k\n\
        X1 i 0 driver width=7n\nR1 i 0 1k\nR2 v 0 1k\n.param edge=0\n.tran 1n 40n\n.end";
    let library = ".options rspice_dialect=qspice\n\
        V1 v 0 DC .4 AC 2 PULSE(.2 1 1n {edge} 0 7n 10n)\n\
        .subckt driver p n params: width=5n\n\
        I1 n p PULSE(.2m 1m 1n 0 0 {width} 10n)\n.ends\n";
    let dir = std::env::temp_dir().join("rspice-mixed-pulse-profiles");
    let netlist = Netlist::parse_with_editor_sources_and_abort(
        deck,
        &dir.join("root.cir"),
        &[],
        &dir,
        &[(dir.join("pulse.inc"), library.into())],
        NetlistParseOptions::default(),
        &NoAbort,
    )
    .unwrap();
    let engine = Engine::default();
    let events = engine
        .transient_source_event_times_with_abort(&netlist, 40e-9, 1e-9, &[], &NoAbort)
        .unwrap();
    for clock in [1.004e-9, 8.004e-9, 8.008e-9, 2e-9] {
        assert!(
            contains_time(&events, clock),
            "{clock:e} missing from {events:?}"
        );
    }

    let (_, end) = engine
        .run_tran_checkpointed_with_abort(&netlist, 40e-9, 1e-9, &NoAbort)
        .unwrap();
    let packed = end
        .into_checkpoint()
        .unwrap()
        .to_bytes(TransientCheckpointEncoding::Packed)
        .unwrap();
    let checkpoint = TransientCheckpoint::from_bytes(&packed).unwrap();
    let (tail, _) = engine
        .run_tran_resume_with_abort(&netlist, &checkpoint, 95e-9, 2e-9, &NoAbort)
        .unwrap();
    for clock in [41.004e-9, 48.004e-9, 48.008e-9] {
        assert!(
            contains_time(&tail.time, clock),
            "missing resumed clock {clock:e}"
        );
    }
    for node in ["v", "i"] {
        let values = tail.try_voltage_waveform_named(node).unwrap();
        for (&t, &v) in tail.time.iter().zip(values) {
            let phase = (t - 1e-9).rem_euclid(10e-9);
            let ramp = phase.min(7.008e-9 - phase) / 4e-12;
            let expected = 0.2 + 0.8 * ramp.clamp(0., 1.);
            assert!((v - expected).abs() < 1e-8, "{node} at {t:e} = {v}");
        }
    }
}

#[test]
fn qspice_zero_edges_are_limited_by_width_and_period() {
    use rspice_core::circuit::VoltageSources;
    use rspice_core::netlist::{ElementKind, SourceRules};

    for (args, rise_ps, fall_ps, period_ps) in [
        ("0 0 7n 10n", 4., 4., 10000.),
        ("0 1n 100p 10n", 1., 1000., 10000.),
        ("1n 0 0 400p", 1000., 2., 1002.),
        ("0 0 0 0", 4., 4., 8.),
        ("0 0 7n 0", 4., 4., 7008.),
        ("0 0 7n", 4., 4., 0.),
        ("0 0", 0., 0., 0.),
    ] {
        let deck = format!(
            "edge caps\n.options rspice_dialect=qspice\nV1 v 0 PULSE(0 1 -1n {args})\n.end"
        );
        let netlist = Netlist::parse(&deck).unwrap();
        let ElementKind::VoltageSource(spec) = &netlist.elements[0].kind else {
            unreachable!()
        };
        let (td, tr, tf, _, per) = VoltageSources::resolve_source_pulse_timing_with_defaults(
            spec,
            1e-9,
            40e-9,
            SourceRules::default(),
        )
        .unwrap();
        for (actual, expected) in [(td, -1000.), (tr, rise_ps), (tf, fall_ps), (per, period_ps)] {
            assert!(
                (actual * 1e12 - expected).abs() < 1e-9,
                "{args}: {actual:e}"
            );
        }
    }
}

#[test]
fn qspice_advanced_one_shots_do_not_rearm_on_the_old_stop_time() {
    let netlist = Netlist::parse(
        "once\n.options rspice_dialect=qspice\n\
         V1 v 0 PULSE(0 1 -5n 0 0 7n)\nR1 v 0 1k\n\
         V2 quiet 0 PULSE(0 1 -8n 0 0 7n)\nR2 quiet 0 1k\n\
         V3 held 0 PULSE(0 1 -50n 2n 2n)\nR3 held 0 1k\n\
         V4 step 0 PULSE(0 1 -10f 0 0)\nR4 step 0 1k\n.end",
    )
    .unwrap();
    let engine = Engine::default();
    let events = engine
        .transient_source_event_times_with_abort(&netlist, 40e-9, 1e-9, &[], &NoAbort)
        .unwrap();
    assert_eq!(events.len(), 2, "{events:?}");
    assert!(contains_time(&events, 2.004e-9));
    assert!(contains_time(&events, 2.008e-9));
    let (head, end) = engine
        .run_tran_checkpointed_with_abort(&netlist, 40e-9, 1e-9, &NoAbort)
        .unwrap();
    let checkpoint = end.into_checkpoint().unwrap();
    let (tail, _) = engine
        .run_tran_resume_with_abort(&netlist, &checkpoint, 95e-9, 2e-9, &NoAbort)
        .unwrap();
    for run in [&head, &tail] {
        for (node, value) in [("quiet", 0.), ("step", 1.), ("held", 1.)] {
            let values = run.try_voltage_waveform_named(node).unwrap();
            assert!(values.iter().all(|v| (v - value).abs() < 1e-9), "{node}");
        }
        for (&time, &v) in run
            .time
            .iter()
            .zip(run.try_voltage_waveform_named("v").unwrap())
        {
            let expected = ((2.008e-9 - time) / 4e-12).clamp(0., 1.);
            assert!((v - expected).abs() < 1e-8, "t={time:e} v={v}");
        }
    }
}

#[test]
fn qspice_nonpositive_pulse_counts_hold_the_initial_level_without_clocks() {
    use rspice_core::netlist::{NetlistParseOptions, ParameterOverride};

    let deck = "quiet pulses\n.options rspice_dialect=qspice\n\
         V1 v 0 DC .4 AC 2 PULSE(.2 1 3n 1n 1n 7n 10n {count})\n\
         I1 0 i PULSE(.2m 1m -3n 1n 1n 7n 10n -1)\n\
         R1 v 0 1k\nR2 i 0 1k\n.param count=0\n.tran 0 40n\n.end";
    let netlist = Netlist::parse(deck).unwrap();
    let engine = Engine::default();
    assert_eq!(
        engine.transient_source_names(&netlist).unwrap(),
        ["I1", "V1"]
    );
    let events = engine
        .transient_source_event_times_with_abort(&netlist, 40e-9, 2e-9, &[], &NoAbort)
        .unwrap();
    assert!(events.is_empty(), "{events:?}");
    let dc = engine.run_dc_op(&netlist).unwrap();
    assert!((dc.try_voltage_named("v").unwrap() - 0.4).abs() < 1e-9);
    let ac = &engine.run_ac(&netlist, &[1e3]).unwrap()[0];
    let v = ac
        .node_names
        .iter()
        .position(|n| n.eq_ignore_ascii_case("v"))
        .unwrap();
    assert!((ac.voltages[v].norm() - 2.0).abs() < 1e-9);
    let result = engine.run_tran(&netlist, 40e-9, 2e-9).unwrap();
    for node in ["v", "i"] {
        let trace = result.try_voltage_waveform_named(node).unwrap();
        assert!(
            trace.iter().all(|v| (v - 0.2).abs() < 1e-9),
            "{node} {trace:?}"
        );
    }
    // Replaying the authored pulse with a positive count restores V2.
    let replay = netlist
        .replay_root_source_with_parameter_overrides_and_abort(
            deck,
            NetlistParseOptions::default(),
            &[ParameterOverride {
                name: "count".into(),
                value: 1.0,
                global: false,
                direction: false,
                reach: false,
            }],
            &NoAbort,
        )
        .unwrap();
    let result = engine.run_tran(&replay, 40e-9, 2e-9).unwrap();
    assert!(
        result
            .try_voltage_waveform_named("v")
            .unwrap()
            .contains(&1.0)
    );
}

#[test]
fn omitted_and_legacy_zero_pulse_counts_keep_repeating() {
    let engine = Engine::default();
    for (option, count) in [
        ("rspice_dialect=qspice", ""),
        ("rspice_dialect=ltspice", " 0"),
        ("rspice_source=qspice", " 0"),
    ] {
        let active = Netlist::parse(&format!(
            "active pulse\n.options {option}\nV1 v 0 PULSE(.2 1 0 1n 1n 7n 10n{count})\nR1 v 0 1k\n.end"
        )).unwrap();
        let events = engine
            .transient_source_event_times_with_abort(&active, 20e-9, 2e-9, &[], &NoAbort)
            .unwrap();
        assert!(contains_time(&events, 11e-9), "{option} {events:?}");
    }
}

#[test]
fn a_fractional_pulse_train_stops_inside_its_last_plateau() {
    // Convolving the truncated linear ramps with exp(-t/10ns)/10ns
    // gives these final voltages. With NP=1.25 both LTspice 26.1.1 and
    // QSPICE cut off at 12.5 ns. QSPICE also cuts NP=0.5 at 5 ns.
    for (count, stop, expected) in [
        (0.5, 12e-9, 0.179816585932635),
        (1.25, 20e-9, 0.259899725047998),
    ] {
        let netlist = Netlist::parse(&format!(
            "bounded pulse\nV1 v 0 PULSE(0 1 0 1n 1n 7n 10n {count})\n\
             R1 v out 1\nC1 out 0 10n\n.tran 0 {stop}\n.end"
        ))
        .unwrap();
        let engine = Engine::default();
        let events = engine
            .transient_source_event_times_with_abort(&netlist, stop, 4e-9, &[], &NoAbort)
            .unwrap();
        let cutoff = count * 1e-8;
        assert_eq!(events.last(), Some(&cutoff), "{events:?}");
        let result = engine.run_tran(&netlist, stop, 4e-9).unwrap();
        assert!(result.time.contains(&cutoff));
        let v = result.try_voltage_waveform_named("out").unwrap();
        let actual = v.last().unwrap();
        assert!((actual - expected).abs() < 0.002, "NP={count}: {actual}");
    }
}

#[test]
fn advancing_a_pulse_by_whole_periods_preserves_its_edges_and_ramps() {
    // Exactly representable periods. The entire rise is shorter than
    // the gap between adjacent represented delays at -3600 seconds.
    let tick = 2.0_f64.powi(-43);
    let period = 32.0 * tick;
    let stop = 3.25 * period;
    let step = 2.0 * tick;
    let engine = Engine::default();
    for profile in ["rspice", "qspice"] {
        for count in [None, Some(2.0), Some(2.25)] {
            let simulate = |delay: f64| {
                let np = count.map_or_else(String::new, |cycles| {
                    format!(" {}", cycles - delay / period)
                });
                let netlist = Netlist::parse(&format!(
                    "advanced pulse\n.options rspice_dialect={profile}\n\
                     V1 v 0 PULSE(0 1 {delay} {} {tick} {} {period}{np})\nR1 v 0 1k\n.end",
                    3.0 * tick,
                    9.0 * tick,
                ))
                .unwrap();
                let events = engine
                    .transient_source_event_times_with_abort(&netlist, stop, step, &[], &NoAbort)
                    .unwrap();
                let result = engine.run_tran(&netlist, stop, step).unwrap();
                let trace = result.try_voltage_waveform_named("v").unwrap().to_vec();
                (events, result.time, trace)
            };
            let expected = simulate(0.0);
            if let Some(cycles) = count {
                assert_eq!(expected.0.last(), Some(&(period * cycles)));
            }
            assert_eq!(simulate(-3600.0), expected, "{profile} NP={count:?}");
        }
    }
}

#[test]
fn repeated_pwl_holds_keep_the_first_pass_without_scheduling_idle_cycles() {
    use rspice_core::device::pwl_file::{register_table, unregister_table};
    let path = "rspice-constant-pwl-repeat.csv";
    register_table(path, std::sync::Arc::from(&b"0 0\n1 1\n2 1\n"[..]));
    let mut config = SimulationConfig::default();
    config.resource_limits.max_result_values = 1024;
    let engine = Engine::new(config);
    let deck = |source| {
        Netlist::parse(&format!("repeated hold\nV1 v 0 {source}\nR1 v 0 1k\n.end")).unwrap()
    };
    let (stop, step) = (0.01, 0.0005);
    let events = |netlist: &Netlist| {
        engine.transient_source_event_times_with_abort(netlist, stop, step, &[], &NoAbort)
    };
    for source in [
        "PWL(0 0 1u 1 2u 1) R=1u",
        "PWL(0 0 1u 0 1u 1 2u 1) R=1u",
        "PWL(0 1 1u 1 2u 1) R=0",
        "PWL(FILE='rspice-constant-pwl-repeat.csv' TSCALE=1u R=1.5)",
    ] {
        let netlist = deck(source);
        assert_eq!(events(&netlist).unwrap(), [0., 1e-6, 2e-6], "{source}");
        let trace = engine.run_tran(&netlist, stop, step).unwrap();
        assert_eq!(
            trace.try_voltage_waveform_named("v").unwrap().last(),
            Some(&1.)
        );
    }
    // Starting inside the ramp still needs every cycle.
    for source in [
        "PWL(0 0 1u 1 2u 1) R=.9u",
        "PWL(FILE='rspice-constant-pwl-repeat.csv' TSCALE=1u R=.9)",
    ] {
        assert!(matches!(
            events(&deck(source)),
            Err(SimulationError::ResourceLimit(_))
        ));
    }
    unregister_table(path);
}

#[test]
fn reverse_file_repeats_use_physical_clocks_without_a_line_or_capacitor() {
    use rspice_core::device::pwl_file::{register_table, unregister_table};
    use rspice_core::netlist::{ElementKind, SourceSpec};
    let path = "rspice-reverse-repeat.csv";
    register_table(path, std::sync::Arc::from(&b"0 0\n1 1\n2 0\n"[..]));
    let engine = Engine::default();
    for (start, expected) in [
        (0., vec![0., 1., 2., 3., 4., 5., 6., 7., 8.]),
        (0.5, vec![0., 1., 1.5, 2.5, 3., 4., 4.5, 5.5, 6., 7., 8.]),
    ] {
        let mut deck = Netlist::parse(&format!(
            "reverse\nV1 v 0 PWL(FILE='{path}' R={start} TOFFSET=8)\nR1 v 0 1k\n.end"
        ))
        .unwrap();
        // Reversed time scaling is available through the Rust API.
        let ElementKind::VoltageSource(SourceSpec::PwlFile { time_scale, .. }) =
            &mut deck.elements[0].kind
        else {
            unreachable!()
        };
        *time_scale = -1.;
        let events = engine
            .transient_source_event_times_with_abort(&deck, 9., 0.4, &[], &NoAbort)
            .unwrap();
        assert_eq!(events, expected);
        let run = engine.run_tran(&deck, 9., 0.4).unwrap();
        let values = run.try_voltage_waveform_named("v").unwrap();
        let peak = run.time.iter().position(|&t| t == 1.).unwrap();
        assert_eq!(values[peak], 1.);
    }
    unregister_table(path);
}

#[test]
fn repeated_file_events_skip_inactive_cycles_before_zero() {
    use rspice_core::device::pwl_file::{register_table, unregister_table};
    use rspice_core::engine::TransientStartupMode;

    let path = "rspice-advanced-pwl-source-events.csv";
    register_table(path, std::sync::Arc::from(&b"0 0\n1 1\n2 0\n"[..]));
    // These offsets advance an integral number of periods. In the decimal
    // case the quotient for the first seam rounds below the integer.
    for (scale, offset) in [
        (2.0_f64.powi(-28), -1.),
        (3e-9, -0.75),
        (2.0_f64.powi(-39), -3600.),
        // At 2^51 periods, adding this offset to the peak rounds
        // its physical clock to 4/5 of the requested interval.
        (5.0 * 2.0_f64.powi(-34), -1_310_720.),
    ] {
        let stop = 8.5 * scale;
        let step = scale / 2.;
        let netlist = Netlist::parse(&format!(
            "advanced triangle\nV1 v 0 PWL(FILE='{path}' TSCALE={scale} TOFFSET={offset} R=0)\n\
             R1 v 0 1k\n.tran 0 {stop}\n.end"
        ))
        .unwrap();
        let mut config = SimulationConfig::default();
        config.resource_limits.max_result_values = 9;
        let events = Engine::new(config)
            .transient_source_event_times_with_abort(&netlist, stop, step, &[], &NoAbort)
            .unwrap();
        assert_eq!(events.len(), 9, "{events:?}");
        assert_eq!(events[0], 0.);
        for (k, &t) in events.iter().enumerate() {
            assert!((t - k as f64 * scale).abs() <= f64::EPSILON, "{events:?}");
        }
        let engine = Engine::default();
        let whole = engine.run_tran(&netlist, stop, step).unwrap();
        let values = whole.try_voltage_waveform_named("v").unwrap();
        for (&t, &v) in whole.time.iter().zip(values) {
            let phase = (t / scale).rem_euclid(2.);
            assert!((v - phase.min(2. - phase)).abs() < 1e-7, "t={t:e} v={v}");
        }
        let (first, end) = engine
            .run_tran_checkpointed_at_with_startup_mode_and_abort(
                &netlist,
                (stop, step),
                events[4],
                TransientStartupMode::OperatingPoint,
                &NoAbort,
            )
            .unwrap();
        let checkpoint = end.into_checkpoint().unwrap();
        let (tail, _) = engine
            .run_tran_resume_with_abort(&netlist, &checkpoint, stop, step, &NoAbort)
            .unwrap();
        let seam = first.time.len() - 1;
        assert_eq!(tail.time, whole.time[seam..]);
        assert_eq!(
            tail.try_voltage_waveform_named("v").unwrap(),
            &values[seam..]
        );
    }
    unregister_table(path);
}

#[test]
fn advanced_pwl_keeps_finite_clocks_after_a_repeat_product_overflows() {
    use rspice_core::device::pwl_file::{register_table, unregister_table};

    let path = "rspice-advanced-large-pwl-events.csv";
    register_table(path, std::sync::Arc::from(&b"0 0\n4 1\n8 0\n"[..]));
    // The second cycle offset, 16 * scale, overflows before the
    // negative table offset brings both the peak and seam back in range.
    let scale = 2.0_f64.powi(1020);
    let offset = -12. * scale;
    let stop = 14. * scale;
    let deck = Netlist::parse(&format!(
        "advanced triangle\nV1 x 0 PWL(FILE='{path}' TSCALE={scale:e} TOFFSET={offset:e} R=0)\n\
         Rx x 0 1k\nB1 y 0 V=if(V(x)>0.5,1,0)\nRy y 0 1k\n.end"
    ))
    .unwrap();
    let engine = Engine::default();
    let events = engine
        .transient_source_event_times_with_abort(&deck, stop, scale, &[], &NoAbort)
        .unwrap();
    assert_eq!(events, [0., 4. * scale, 8. * scale, 12. * scale]);
    let trace = engine.run_tran(&deck, stop, scale).unwrap();
    unregister_table(path);
    assert!(events.iter().all(|t| trace.time.contains(t)));
    let values = trace.try_voltage_waveform_named("x").unwrap();
    for (&time, &value) in trace.time.iter().zip(values) {
        let phase = (time / scale) % 8.;
        let expected = (phase - 4.).abs() / 4.;
        assert!((value - expected).abs() < 1e-14, "t={time:e} v={value}");
    }
}

#[test]
fn ltspice_exp_uses_the_original_initial_step_for_omissions() {
    use rspice_core::engine::{TransientCheckpoint, TransientCheckpointEncoding};

    let engine = Engine::default();
    // LTspice 26.1.1 switches to TMAX/1000 above one percent of TMAX.
    for (tran, step) in [
        ("0 8n 0 2n", 2e-12),
        ("0.5p 8n 0 2n", 0.5e-12),
        ("20p 8n 0 2n", 20e-12),
        ("21p 8n 0 2n", 2e-12),
        ("0 8n 4n", 8e-9 / 1024.0 / 1000.0),
    ] {
        let netlist = Netlist::parse(&format!(
            "EXP defaults\n.options rspice_dialect=ltspice\nV1 v 0 EXP(0 1 1n 1n)\n\
             R1 v 0 1k\n.tran {tran}\n.end"
        ))
        .unwrap();
        let clocks = engine
            .transient_source_event_times_with_abort(&netlist, 8e-9, 1e-10, &[], &NoAbort)
            .unwrap();
        assert_eq!(clocks.len(), 2, "{tran}: {clocks:?}");
        assert!(contains_time(&clocks, 1e-9 + step), "{tran}: {clocks:?}");
    }
    // Direct API with no .TRAN. The continuation's maximum step must not
    // shorten a source whose first edge comes after the checkpoint.
    let netlist = Netlist::parse(
        "API defaults\n.options rspice_dialect=ltspice\nV1 v 0 DC 0 EXP(0 1 2u 1u 0 0)\nR1 v 0 1k\n.end"
    ).unwrap();
    let (_, end) = engine
        .run_tran_checkpointed_with_abort(&netlist, 1e-6, 1e-7, &NoAbort)
        .unwrap();
    let bytes = end
        .into_checkpoint()
        .unwrap()
        .to_bytes(TransientCheckpointEncoding::Packed)
        .unwrap();
    let checkpoint = TransientCheckpoint::from_bytes(&bytes).unwrap();
    let (tail, _) = engine
        .run_tran_resume_with_abort(&netlist, &checkpoint, 3e-6, 2e-8, &NoAbort)
        .unwrap();
    assert!(contains_time(&tail.time, 2e-6 + 1e-10));
    let values = tail.try_voltage_waveform_named("v").unwrap();
    for (&t, &v) in tail.time.iter().zip(values) {
        let rise = (-(t - 2e-6).max(0.0) / 1e-6).exp();
        let fall = (-(t - (2e-6 + 1e-10)).max(0.0) / 1e-10).exp();
        assert!((v - (fall - rise)).abs() < 1e-8, "{t:e}: {v}");
    }
}

#[test]
fn ltspice_exp_train_keeps_automatic_edges_through_restart() {
    let netlist = Netlist::parse(
        "train\n.options rspice_dialect=ltspice\nV1 n 0 DC 0 EXP(0 1 1n 0 0 0 5n 2)\nR1 n 0 1k\n.end",
    ).unwrap();
    let engine = Engine::default();
    let clocks = engine
        .transient_source_event_times_with_abort(&netlist, 8e-9, 2e-9, &[], &NoAbort)
        .unwrap();
    assert_eq!(clocks.len(), 4, "{clocks:?}");
    for edge in [1e-9, 1.002e-9, 6e-9, 6.002e-9] {
        assert!(contains_time(&clocks, edge), "{edge:e} {clocks:?}");
    }
    let (_, end) = engine
        .run_tran_checkpointed_with_abort(&netlist, 4e-9, 2e-9, &NoAbort)
        .unwrap();
    let (tail, _) = engine
        .run_tran_resume_with_abort(
            &netlist,
            &end.into_checkpoint().unwrap(),
            8e-9,
            0.1e-9,
            &NoAbort,
        )
        .unwrap();
    assert!(contains_time(&tail.time, 6.002e-9));
    for (&t, &v) in tail
        .time
        .iter()
        .zip(tail.try_voltage_waveform_named("n").unwrap())
    {
        let rise = (-(t - 6e-9).max(0.0) / 2e-12).exp();
        let fall = (-(t - 6.002e-9).max(0.0) / 2e-12).exp();
        assert!((v - (fall - rise)).abs() < 1e-8, "{t:e} {v}");
    }
}

#[test]
fn exp_profiles_keep_their_onsets_across_libraries_and_restart() {
    use rspice_core::netlist::NetlistParseOptions;

    let deck = "mixed EXP profiles\n.options rspice_source=qspice\n.inc q.inc\n.inc lt.inc\n\
        Vroot root 0 EXP(0 1 10n 1n 20n 1n)\nR0 root 0 1k\n\
        X1 q 0 driver width=20n\nR1 q 0 1k\nR2 lt 0 1k\n.param onset=10n\n.tran 0 35n\n.end";
    let q = ".options rspice_dialect=qspice\n\
        .subckt driver p n params: width=5n\n\
        I1 n p DC 0 AC 2 EXP(0 1m {onset} 1n {width} 1n)\n.ends\n";
    let lt = ".options rspice_dialect=ltspice\nVlt lt 0 EXP(0 1 {onset} 1n 2n 1n)\n";
    let dir = std::env::temp_dir().join("rspice-mixed-exp-profiles");
    let netlist = Netlist::parse_with_editor_sources_and_abort(
        deck,
        &dir.join("root.cir"),
        &[],
        &dir,
        &[
            (dir.join("q.inc"), q.into()),
            (dir.join("lt.inc"), lt.into()),
        ],
        NetlistParseOptions::default(),
        &NoAbort,
    )
    .unwrap();
    let engine = Engine::default();
    let events = engine
        .transient_source_event_times_with_abort(&netlist, 35e-9, 0.5e-9, &[], &NoAbort)
        .unwrap();
    assert_eq!(events.len(), 4, "{events:?}");
    for clock in [2e-9, 10e-9, 20e-9, 30e-9] {
        assert!(contains_time(&events, clock), "{events:?}");
    }
    let (first, end) = engine
        .run_tran_checkpointed_with_abort(&netlist, 14e-9, 0.5e-9, &NoAbort)
        .unwrap();
    let (tail, _) = engine
        .run_tran_resume_with_abort(
            &netlist,
            &end.into_checkpoint().unwrap(),
            35e-9,
            1e-9,
            &NoAbort,
        )
        .unwrap();
    for run in [first, tail] {
        for (node, fall) in [("root", 20e-9), ("q", 30e-9), ("lt", 2e-9)] {
            let values = run.try_voltage_waveform_named(node).unwrap();
            for (&t, &v) in run.time.iter().zip(values) {
                let rise = (-(t - 10e-9).max(0.0) / 1e-9).exp();
                let decay = (-(t - fall).max(0.0) / 1e-9).exp();
                assert!((v - (decay - rise)).abs() < 1e-8, "{node} {t:e}: {v}");
            }
        }
    }
}

#[test]
fn exp_train_schedules_budget_only_active_cycles() {
    let width = 2.0_f64.powi(-39);
    let tau = width / 4.;
    let period = width * 2.;
    let mut config = SimulationConfig::default();
    config.resource_limits.max_result_values = 9;
    let engine = Engine::new(config);
    let clocks = |delay: f64, count: &str, stop: f64| {
        let netlist = Netlist::parse(&format!(
            "advanced EXP\nV1 v 0 EXP(0 1 {delay:e} {tau:e} {width:e} {tau:e} {period:e} {count})\n\
             R1 v 0 1k\n.tran 0 {stop:e}\n.end"
        ))
        .unwrap();
        engine.transient_source_event_times_with_abort(&netlist, stop, tau, &[], &NoAbort)
    };
    let stop = 8.5 * width;
    assert!(clocks(-3600., "2000000000", stop).unwrap().is_empty());
    let ordinary = clocks(-128. * width, "", stop).unwrap();
    assert_eq!(ordinary.len(), 9);
    assert_eq!(clocks(-3600., "", stop).unwrap(), ordinary);
    // An explicit zero count repeats forever under QSPICE timing too.
    assert_eq!(clocks(-3600., "0", stop).unwrap(), ordinary);
    for count in ["", "0"] {
        let error = clocks(0., count, 1e10).unwrap_err();
        assert!(error.to_string().contains("result_values"), "{error}");
    }

    // Although the nominal period spans the entire run, the short gap
    // before the next train can generate hundreds of billions of onsets.
    let dense = Netlist::parse(&format!(
        "EXP gap\n.options rspice_dialect=ltspice\nV1 v 0 EXP(0 1 0 .25 .5 .125 1 2 {})\nR1 v 0 1k\n.end",
        1.0 + 2.0_f64.powi(-40),
    )).unwrap();
    let error = engine
        .transient_source_event_times_with_abort(&dense, 0.75, 0.1, &[], &NoAbort)
        .unwrap_err();
    assert!(error.to_string().contains("result_values"), "{error}");
}

#[test]
fn prbs_clocks_skip_pre_zero_bits_and_constant_patterns() {
    let period = 2.0_f64.powi(-30);
    let engine = Engine::default();
    let clocks = |levels: &str, bits: f64, register: &str, stop: f64| {
        let deck = Netlist::parse(&format!(
            "PRBS clocks\nV1 v 0 LFSR({levels} {:e} {:e} {:e} 1073741824 {register})\nR1 v 0 1k\n.end",
            -bits * period, period / 8.0, period / 4.0,
        )).unwrap();
        engine
            .transient_source_event_times_with_abort(&deck, stop, period / 16.0, &[], &NoAbort)
            .unwrap()
    };
    let stop = 12.0 * period;
    let ordinary = clocks("0 1", 31., "3 [2, 5]", stop);
    assert_eq!(ordinary.len(), 9);
    assert_eq!(
        clocks("0 1", 31. * 2.0_f64.powi(31), "3 [2, 5]", stop),
        ordinary
    );
    assert!(clocks("1 1", 0., "3 [2, 5]", 1e6).is_empty());
    assert!(clocks("0 1", 0., "7 [3, 2, 1]", 1e6).is_empty());
}

#[test]
fn pat_cycles_share_one_seam_clock_and_keep_the_finite_endpoint() {
    for (delay, sample, edge) in [(0.0, 1e-8, 1e-9), (0.13, 0.1, 0.01)] {
        let period = 2.0 * sample;
        for repeats in [-1, 14] {
            let deck = Netlist::parse(&format!(
                "PAT seam\nV1 v 0 PAT(1 0 {delay:e} {edge:e} {edge:e} {sample:e} b10) R={repeats}\nR1 v 0 1k\n.end",
            )).unwrap();
            let stop = delay + 16.0 * period;
            let actual = Engine::default()
                .transient_source_event_times_with_abort(&deck, stop, edge, &[], &NoAbort)
                .unwrap();
            let mut expected = Vec::new();
            let cycles = if repeats < 0 { 16 } else { repeats + 1 };
            let half = 0.5 * edge;
            for k in 0..cycles {
                let base = delay + f64::from(k) * period;
                expected.extend(
                    [0.0, half, sample - half, sample + half, period - half].map(|t| base + t),
                );
            }
            expected.push(if repeats < 0 {
                stop
            } else {
                delay + f64::from(repeats) * period + period
            });
            assert_eq!(actual, expected);
        }
    }
}

#[test]
fn native_physical_events_preserve_a_resolvable_attosecond_tail() {
    // A separate voltage source across a capacitor selects the physical
    // event lane. This cannot move the current step onto the stop time.
    let start = 1e-18;
    let stop = start + 5e-31;
    let width = stop - start;
    for driver in ["DC 0", "PWL(0 0 0 1 1e-18 1) TD=1e-18"] {
        let deck = Netlist::parse(&format!(
            "pulse\nI1 0 v PWL(0 0 0 1 1e-18 1) TD=1e-18\n\
            C1 v 0 {width:e}\nR1 v 0 1e18\nVx x 0 {driver}\nCx x 0 1p\n.end"
        ))
        .unwrap();
        let trace = Engine::default().run_tran(&deck, stop, start / 8.).unwrap();
        assert!(trace.time.contains(&start));
        assert_eq!(trace.time.last(), Some(&stop));
        let end = trace
            .try_voltage_waveform_named("v")
            .unwrap()
            .last()
            .unwrap();
        assert!((end - 1.).abs() < 1e-12, "{driver} gave {end:e} V");
    }
}

#[test]
fn native_output_breakpoints_and_accurate_fft_keep_resolvable_sample_clocks() {
    for first in [1_f64, 1e-9] {
        let landing = first.next_up();
        let ulp = landing.next_up() - landing;
        let stop = landing + 4096. * ulp;
        let step = first / 8.;
        let width = 9. * ulp;
        let sample = landing + width;
        let run = |options: &str| {
            let deck = Netlist::parse(&format!(
                "authored clocks\n\
                 V1 x 0 PWL(0 0 0 1 {stop:e} 1) TD={first:e}\nRx x 0 1k\n\
                 I2 0 v PWL(0 0 0 1 {stop:e} 1) TD={landing:e}\nC1 v 0 {width:e}\nR1 v 0 1e18\n\
                 .tran {step:e} {stop:e}\n{options}\n.end"
            ))
            .unwrap();
            Engine::default().run_tran(&deck, stop, step)
        };
        let fft = format!(".fft V(v) START={sample:e} STOP={stop:e} NP=8");
        for option in [
            format!(".options output outputtimepoints={sample:e}"),
            format!(".options timeint breakpoints={sample:e}"),
            fft.clone(),
        ] {
            let trace = run(&option).unwrap();
            assert!(trace.time.contains(&landing));
            let row = trace.time.iter().position(|&time| time == sample).unwrap();
            let volts = trace.try_voltage_waveform_named("v").unwrap();
            assert!(volts.iter().all(|v| v.is_finite()));
            // A 1 A pulse drives C = elapsed time, giving exactly 1 V.
            assert!((volts[row] - 1.).abs() < 1e-12);
            if option == fft {
                let spacing = (stop - sample) / 8.;
                for i in 0..8 {
                    assert!(trace.time.contains(&(sample + i as f64 * spacing)));
                }
            } else if option.contains("outputtimepoints") {
                let selected = trace
                    .output_projection(&[sample], None, 0., stop, 2)
                    .unwrap();
                assert_eq!(selected.times(), &[sample, stop]);
            }
        }
        let off = run(&format!(".options fft fft_accurate=0\n{fft}")).unwrap();
        assert_eq!(off.time, run("").unwrap().time);
        let error = run(&format!(".options output outputtimepoints={first:e}")).unwrap_err();
        assert!(error.to_string().contains("OUTPUTTIMEPOINTS"));
    }
}

#[test]
fn native_adjacent_current_jumps_cancel_in_either_source_order() {
    use rspice_core::engine::TransientStartupMode;
    for first in [1e-9_f64, 1., 1.25] {
        let last = first.next_up();
        let stop = f64::from_bits(last.to_bits() + 4096);
        let step = first / 8.;
        let early = format!("I1 0 v PWL(0 0 0 1 1 1) TD={first:e}");
        let late = format!("I2 v 0 PWL(0 0 0 1 1 1) TD={last:e}");
        for sources in [format!("{early}\n{late}"), format!("{late}\n{early}")] {
            let deck = Netlist::parse(&format!(
                "opposing steps\n{sources}\nC1 v 0 {:e}\nR1 v 0 1e18\n.end",
                stop - last
            ))
            .unwrap();
            let engine = Engine::default();
            let trace = engine.run_tran(&deck, stop, step).unwrap();
            assert!(!trace.time.contains(&first));
            assert!(trace.time.contains(&last));
            let volts = trace.try_voltage_waveform_named("v").unwrap();
            // Both currents are zero on the incoming side and cancel
            // exactly on the outgoing side of their common landing.
            assert!(volts.iter().all(|&v| v == 0.));
            let (_, cut) = engine
                .run_tran_checkpointed_at_with_startup_mode_and_abort(
                    &deck,
                    (stop, step),
                    last,
                    TransientStartupMode::OperatingPoint,
                    &NoAbort,
                )
                .unwrap();
            let state = cut.into_checkpoint().unwrap();
            let (tail, _) = engine
                .run_tran_resume_with_abort(&deck, &state, stop, step, &NoAbort)
                .unwrap();
            let offset = trace.time.len() - tail.time.len();
            assert_eq!(tail.time, trace.time[offset..]);
            assert_eq!(
                tail.try_voltage_waveform_named("v").unwrap(),
                &volts[offset..]
            );
        }
    }
}

#[test]
fn native_stop_uses_each_coalesced_sources_incoming_clock() {
    use rspice_core::engine::TransientStartupMode;

    for stop in [1_f64, 1.25, 1e-9] {
        let before = stop.next_down();
        let earlier = f64::from_bits(stop.to_bits() - 3);
        let start = f64::from_bits(stop.to_bits() - 8);
        let width = stop - start;
        let step = stop / 8.;
        // The final activation of Ivalid is one resolvable step before
        // the stop. The later sources land at the stop itself and must
        // contribute no charge to the interval that ends there.
        let deck = Netlist::parse(&format!(
            "incoming clocks\n\
            Vquiet quiet 0 0\nR0 quiet 0 1\n\
            Vedge x 0 PWL(0 0 0 1 {stop:e} 1) TD={before:e}\nRx x 0 1k\n\
            Iedge 0 v PWL(0 0 0 2 {stop:e} 2) TD={earlier:e}\n\
            Ivalid 0 v PWL(0 0 0 1 {stop:e} 1) TD={start:e}\n\
            C1 v 0 {width:e}\nR1 v 0 1e18\n\
            Vother y 0 PWL(0 0 {stop:e} 1)\nRy y 0 1\n.end"
        ))
        .unwrap();
        let engine = Engine::default();
        let whole = engine.run_tran(&deck, stop, step).unwrap();
        assert_eq!(whole.time.last(), Some(&stop));
        assert!(whole.time.contains(&start));
        assert!(!whole.time.contains(&earlier));
        assert!(!whole.time.contains(&before));
        let end = |name| {
            *whole
                .try_voltage_waveform_named(name)
                .unwrap()
                .last()
                .unwrap()
        };
        assert_eq!(end("x"), 0.);
        assert_eq!(end("y"), 1.);
        assert!(
            (end("v") - 1.).abs() < 1e-12,
            "at {stop:e} got {:e} V",
            end("v")
        );

        let (_, cut) = engine
            .run_tran_checkpointed_at_with_startup_mode_and_abort(
                &deck,
                (stop, step),
                start,
                TransientStartupMode::OperatingPoint,
                &NoAbort,
            )
            .unwrap();
        let state = cut.into_checkpoint().unwrap();
        let (tail, _) = engine
            .run_tran_resume_with_abort(&deck, &state, stop, step, &NoAbort)
            .unwrap();
        let offset = whole.time.len() - tail.time.len();
        assert_eq!(tail.time, whole.time[offset..]);
        for node in ["v", "x", "y"] {
            assert_eq!(
                tail.try_voltage_waveform_named(node).unwrap(),
                &whole.try_voltage_waveform_named(node).unwrap()[offset..]
            );
        }
    }
}

#[test]
fn native_pulse_before_a_clock_spacing_change_keeps_its_final_step() {
    for stop in [
        1.0,
        1.0 + 3.0 * f64::EPSILON,
        1.0 + 7.0 * f64::EPSILON,
        1.25,
    ] {
        let delay = f64::from_bits(stop.to_bits() - 8);
        let width = stop - delay;
        let deck = Netlist::parse(&format!(
            "pulse\nI1 0 v PWL(0 0 0 1 .125 1) TD={delay:e}\nC1 v 0 {width:e}\nR1 v 0 1e18\n.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, stop, 0.125).unwrap();
        assert!(result.time.contains(&delay));
        assert_eq!(result.time.last(), Some(&stop));
        let voltage = *result
            .try_voltage_waveform_named("v")
            .unwrap()
            .last()
            .unwrap();
        assert!(
            (voltage - 1.).abs() < 1e-12,
            "at {stop:e} got {voltage:e} V"
        );
    }
}

#[test]
fn native_short_pulse_integrates_the_elapsed_clock_interval() {
    // The midpoint before a breakpoint can round to either side. Use a
    // capacitor and a rectangular pulse of matching duration so that its
    // exact charge gives 1 V whichever time steps were selected.
    // The two wider pulses still lose precision at their internal
    // steps, but need no tightening of the normal merge tolerance.
    for (ticks, tail) in [
        (9., 32.),
        (11., 32.),
        (31., 32.),
        (127., 32.),
        (450_361., 450_361.),
        (45_035_997., 45_035_997.),
    ] {
        let width = ticks * f64::EPSILON;
        let end = 1. + width;
        let stop = end + tail * f64::EPSILON;
        let deck = Netlist::parse(&format!(
            "pulse\nI1 0 out PWL(0 0 0 1 {width:e} 1 {width:e} 0) TD=1\nC1 out 0 {width:e}\nR1 out 0 1e18\n.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, stop, 0.125).unwrap();
        let first = result.time.iter().position(|&t| t == 1.).unwrap();
        let last = result.time.iter().position(|&t| t == end).unwrap();
        assert!(last > first);
        for i in first + 1..=last {
            assert_eq!(result.step_sizes[i], result.time[i] - result.time[i - 1]);
        }
        let voltage = result.try_voltage_waveform_named("out").unwrap()[last];
        assert!(
            (voltage - 1.).abs() < 1e-12,
            "{ticks} ticks gave {voltage:e}"
        );
    }
}

#[test]
fn native_steps_resolve_a_short_burst_after_a_long_idle_interval() {
    use rspice_core::engine::TransientStartupMode;

    // The maximum step through the idle second would merge a whole pulse.
    // Each period delivers one volt to the capacitor. PAT starts with a
    // half-bit hold in place of its first half-ramp.
    let width = 2.0_f64.powi(-40);
    let period = 2. * width;
    let stop = 1. + 4. * period;
    let step = 0.125;
    let cap = 0.01 * width;
    for (source, expected) in [
        (
            format!("PWL(0 0 0 10m {width:e} 10m {width:e} 0 {period:e} 0) R=0 TD=1"),
            4.,
        ),
        (
            format!("PULSE(0 10m 1 {width:e} {width:e} 0 {period:e})"),
            4.,
        ),
        (
            format!("PAT(10m 0 1 {width:e} {width:e} {width:e} b01) R=-1"),
            3.875,
        ),
    ] {
        let deck = Netlist::parse(&format!(
            "short burst\nI1 0 out {source}\nR1 out 0 1e18\nC1 out 0 {cap:e}\n.tran 0 {stop:e} 0 {step:e}\n.end"
        ))
        .unwrap();
        let engine = Engine::default();
        let clocks = engine
            .transient_source_event_times_with_abort(&deck, stop, step, &[], &NoAbort)
            .unwrap();
        let whole = engine.run_tran(&deck, stop, step).unwrap();
        for time in clocks {
            assert!(whole.time.contains(&time), "{source} missed {time:e}");
        }
        let voltage = whole.try_voltage_waveform_named("out").unwrap();
        let end = voltage.last().unwrap();
        assert!((end - expected).abs() < 0.01, "{source} ended at {end:e}");

        let (_, state) = engine
            .run_tran_checkpointed_at_with_startup_mode_and_abort(
                &deck,
                (stop, step),
                1. + 2. * period,
                TransientStartupMode::OperatingPoint,
                &NoAbort,
            )
            .unwrap();
        let checkpoint = state.into_checkpoint().unwrap();
        let (tail, _) = engine
            .run_tran_resume_with_abort(&deck, &checkpoint, stop, step, &NoAbort)
            .unwrap();
        let offset = whole.time.len() - tail.time.len();
        assert_eq!(tail.time, whole.time[offset..]);
        assert_eq!(
            tail.try_voltage_waveform_named("out").unwrap(),
            &voltage[offset..]
        );
    }
}

#[test]
fn pat_extended_holds_do_not_schedule_unplayed_patterns() {
    let mut config = SimulationConfig::default();
    config.resource_limits.max_result_values = 32;
    let engine = Engine::new(config);
    for (delay, rise, fall, repeats, expected) in [
        (-10., 24.5, 1., 3, vec![2.25]),
        (-10., 24.5, 1., 12, vec![2.25, 2.5, 3.5, 3.75]),
        (0., 1e7, 1., -1, vec![]),
        (
            0.,
            1.,
            1e7,
            -1,
            vec![0., 0.5, 1.5, 2., 2.5, 3.5, 4., 4.5, 5.5, 6.],
        ),
    ] {
        let netlist = Netlist::parse(&format!(
            "long edges\nV1 v 0 PAT(1 0 {delay} {rise} {fall} 1 b10) R={repeats}\nR1 v 0 1k\n.end"
        ))
        .unwrap();
        let events = engine
            .transient_source_event_times_with_abort(&netlist, 6., 0.1, &[], &NoAbort)
            .unwrap();
        assert_eq!(events, expected);
    }
}

#[test]
fn pat_uses_finite_clocks_even_when_the_elapsed_time_overflows() {
    use rspice_core::circuit::VoltageSources;
    use rspice_core::netlist::{ElementKind, SourceRules};

    let period = 2.0_f64.powi(1023);
    let edge = period / 8.0;
    let sample = period / 2.0;
    let stop = 1.75 * period;
    for repeats in [2, -1] {
        let netlist = Netlist::parse(&format!(
            "advanced pattern\nV1 v 0 PAT(1 0 -{period:e} {edge:e} {edge:e} {sample:e} b10) R={repeats}\nR1 v 0 1k\n.end"
        ))
        .unwrap();
        let events = Engine::default()
            .transient_source_event_times_with_abort(&netlist, stop, edge, &[], &NoAbort)
            .unwrap();
        assert_eq!(
            events,
            [0., 1., 7., 9., 15., 16., 17., 23., 25.].map(|tick| tick * (period / 16.))
        );
        let ElementKind::VoltageSource(spec) = &netlist.elements[0].kind else {
            unreachable!()
        };
        let source = VoltageSources::prepare_source_spec_with_dialect(
            spec,
            edge,
            stop,
            SourceRules::default(),
        );
        assert_eq!(source.value_at(1.25 * period), 1.0);
        assert_eq!(source.value_at(1.5 * period), 0.5);
        assert_eq!(source.value_at(1.75 * period), 0.0);
    }
}

#[test]
fn pat_schedules_only_the_cycles_that_touch_the_window() {
    let sample = 2.0_f64.powi(-39);
    let edge = sample / 4.;
    let stop = 4.5 * sample;
    let count = 2_000_000_000;
    for (delay, repeats, clocks) in [
        (1., count, 0),
        (-3600., count, 0),
        (-2. * sample * f64::from(count), count, 6),
        (-3600., -1, 12),
    ] {
        let netlist = Netlist::parse(&format!(
            "advanced pattern\nV1 v 0 PAT(1 0 {delay:e} {edge:e} {edge:e} {sample:e} b10) R={repeats}\n\
             R1 v 0 1k\n.tran 0 {stop:e}\n.end"
        )).unwrap();
        let mut config = SimulationConfig::default();
        config.resource_limits.max_result_values = 16;
        let events = Engine::new(config)
            .transient_source_event_times_with_abort(&netlist, stop, edge, &[], &NoAbort)
            .unwrap();
        assert_eq!(events.len(), clocks, "{delay}: {events:?}");
        let run = Engine::default().run_tran(&netlist, stop, edge).unwrap();
        for (&time, &v) in run
            .time
            .iter()
            .zip(run.try_voltage_waveform_named("v").unwrap())
        {
            let phase = (time / sample).rem_euclid(2.);
            let expected = if delay > 0. {
                1.
            } else if repeats >= 0
                && time >= delay + 2. * sample * f64::from(repeats) + 1.875 * sample
            {
                0.
            } else if phase < 0.125 {
                0.5 + 4. * phase
            } else if phase > 1.875 {
                4. * (phase - 1.875)
            } else {
                (4. * (1.125 - phase)).clamp(0., 1.)
            };
            assert!(
                (v - expected).abs() < 1e-8,
                "delay={delay} t={time:e} v={v}"
            );
        }
    }
}

#[test]
fn exact_pwl_events_do_not_budget_repetitions_before_activation() {
    // A lossless line requests physical clocks. Only the final few ns
    // of the window can contain repetitions, if any.
    for delay in [1., 0.125 - 6e-9] {
        let netlist = Netlist::parse(&format!(
            "late triangle\nV1 v 0 PWL(0 0 1n 1 2n 0) TD={delay} R=0\n\
             T1 v 0 out 0 Z0=50 TD=.01\nR1 out 0 50\n.tran 0 .125\n.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&netlist, 0.125, 0.01).unwrap();
        let values = result.try_voltage_waveform_named("v").unwrap();
        let peak = values.iter().copied().fold(0.0_f64, f64::max);
        assert_eq!(peak, if delay > 0.125 { 0. } else { 1. });
    }
}

#[test]
fn a_pwl_repeat_beyond_the_finite_clock_range_keeps_its_first_ramp() {
    use rspice_core::device::pwl_file::{register_table, unregister_table};
    let path = "rspice-future-ramp.csv";
    register_table(path, std::sync::Arc::from(&b"0 0\n8 1\n"[..]));
    let scale = 2.0_f64.powi(1020);
    let start = 10. * scale;
    let stop = 15. * scale;
    for source in [
        format!("PWL(0 0 {:e} 1) TD={start:e} R=0", 8. * scale),
        format!("PWL(FILE='{path}' TSCALE={scale:e} TOFFSET={start:e} R=0)"),
    ] {
        let deck = Netlist::parse(&format!(
            "future ramp\nV1 x 0 {source}\nRx x 0 1k\n\
             B1 y 0 V=if(V(x)>0.25,1,0)\nRy y 0 1k\n.end"
        ))
        .unwrap();
        let engine = Engine::default();
        let events = engine
            .transient_source_event_times_with_abort(&deck, stop, scale, &[], &NoAbort)
            .unwrap();
        assert_eq!(events, [start]);
        let trace = engine.run_tran(&deck, stop, scale).unwrap();
        assert_eq!(
            trace.try_voltage_waveform_named("x").unwrap().last(),
            Some(&0.625)
        );
    }
    unregister_table(path);
}

#[test]
fn a_future_pwl_repeat_need_not_advance_at_the_delay_clock() {
    use rspice_core::device::pwl_file::{register_table, unregister_table};
    let path = "rspice-future-repeat.csv";
    register_table(path, std::sync::Arc::from(&b"0 0\n1 1\n"[..]));
    let engine = Engine::default();
    for (source, expected) in [
        ("PWL(-1.5 0 0 0 1e-18 1) TD=2 R=0", &[0.5][..]),
        (
            "PWL(FILE='rspice-future-repeat.csv' TSCALE=1e-18 TD=2 R=0)",
            &[],
        ),
    ] {
        let deck = Netlist::parse(&format!(
            "delayed train\nV1 v 0 {source}\nT1 v 0 out 0 Z0=50 TD=.1\nR1 out 0 50\n.end"
        ))
        .unwrap();
        let events =
            |stop| engine.transient_source_event_times_with_abort(&deck, stop, 0.05, &[], &NoAbort);
        assert_eq!(events(1.).unwrap(), expected);
        let run = engine.run_tran(&deck, 1., 0.05).unwrap();
        assert!(
            run.try_voltage_waveform_named("v")
                .unwrap()
                .iter()
                .all(|v| *v == 0.)
        );
        assert!(
            events(3.)
                .unwrap_err()
                .to_string()
                .contains("cannot advance")
        );
    }
    unregister_table(path);
}

#[test]
fn authored_event_catalog_keeps_redundant_flat_pwl_knots() {
    let netlist = Netlist::parse(
        "authored flat events\nV1 in 0 PWL(0 0 1n 0 2n 0 3n 1 4n 0) R=0\nR1 in 0 1k\n.end\n",
    )
    .unwrap();
    let events = Engine::default()
        .transient_source_event_times_with_abort(&netlist, 4e-9, 1e-10, &[], &NoAbort)
        .unwrap();
    for knot in 0..=4 {
        assert!(
            contains_time(&events, knot as f64 * 1e-9),
            "missing authored knot {knot}: {events:?}"
        );
    }
}

#[test]
fn selected_source_events_use_the_transient_breakpoint_contract() {
    let engine = Engine::new(SimulationConfig::default());
    let events = engine
        .transient_source_event_times_with_abort(
            &event_deck(),
            6.0e-6,
            1.0e-7,
            &["vPuLsE".to_string()],
            &NoAbort,
        )
        .expect("pulse event schedule");

    let expected = [1.0e-6, 1.1e-6, 3.1e-6, 3.3e-6, 6.0e-6];
    assert_eq!(events.len(), expected.len());
    assert!(
        expected
            .iter()
            .all(|expected| contains_time(&events, *expected))
    );
}

#[test]
fn ac_annotations_preserve_waveform_event_schedules() {
    use rspice_core::netlist::ElementKind;
    let mut netlist = event_deck();
    let engine = Engine::default();
    let expected = engine
        .transient_source_event_times_with_abort(&netlist, 6e-6, 1e-7, &[], &NoAbort)
        .unwrap();
    for element in &mut netlist.elements {
        if let ElementKind::VoltageSource(spec) | ElementKind::CurrentSource(spec) =
            &mut element.kind
        {
            *spec = spec.clone().with_ac(1.0, 0.0);
        }
    }
    let actual = engine
        .transient_source_event_times_with_abort(&netlist, 6e-6, 1e-7, &[], &NoAbort)
        .unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn transient_source_catalog_is_canonical_sorted_and_excludes_dc_only_sources() {
    let netlist = Netlist::parse(
        "source catalog\n\
         Vz z 0 PULSE(0 1 1u 1n 1n 1u 4u)\n\
         Ia a 0 SIN(0 1m 1k)\n\
         Vbias bias 0 1.2\n\
         Rz z 0 1k\n\
         Ra a 0 1k\n\
         Rbias bias 0 1k\n\
         .end\n",
    )
    .expect("catalog deck parses");

    let names = Engine::new(SimulationConfig::default())
        .transient_source_names(&netlist)
        .expect("source catalog resolves");
    assert_eq!(names, vec!["IA".to_string(), "VZ".to_string()]);
}

#[test]
fn all_source_events_are_sorted_and_deduplicated() {
    let engine = Engine::new(SimulationConfig::default());
    let events = engine
        .transient_source_event_times_with_abort(&event_deck(), 6.0e-6, 1.0e-7, &[], &NoAbort)
        .expect("complete event schedule");

    assert!(events.windows(2).all(|pair| pair[0] < pair[1]));
    for expected in [
        0.0, 1.0e-6, 1.1e-6, 2.0e-6, 3.0e-6, 3.1e-6, 3.3e-6, 4.0e-6, 6.0e-6,
    ] {
        assert!(
            contains_time(&events, expected),
            "missing expected source event {expected:e} from {events:?}"
        );
    }
}

#[test]
fn unknown_selected_source_is_rejected() {
    let engine = Engine::new(SimulationConfig::default());
    let error = engine
        .transient_source_event_times_with_abort(
            &event_deck(),
            6.0e-6,
            1.0e-7,
            &["missing".to_string()],
            &NoAbort,
        )
        .expect_err("unknown source must fail closed");

    assert!(
        matches!(error, SimulationError::Circuit(message) if message.contains("unknown independent source 'missing'"))
    );
}

#[test]
fn selected_sources_require_unique_time_varying_waveforms() {
    let engine = Engine::new(SimulationConfig::default());
    let duplicate = engine
        .validate_transient_source_names_with_abort(
            &event_deck(),
            &["VpUlSe".to_string(), "vpulse".to_string()],
            &NoAbort,
        )
        .expect_err("case-insensitive duplicate selections must fail");
    assert!(duplicate.to_string().contains("repeats independent source"));

    let dc_only =
        Netlist::parse("dc source\nVbias out 0 1\nR1 out 0 1k\n.end\n").expect("DC deck parses");
    let error = engine
        .validate_transient_source_names_with_abort(&dc_only, &["Vbias".to_string()], &NoAbort)
        .expect_err("DC-only source cannot be a modulation waveform");
    assert!(error.to_string().contains("no time-varying waveform"));
}

#[test]
fn event_enumeration_is_cancellable_and_resource_bounded() {
    let engine = Engine::new(SimulationConfig::default());
    let aborted = engine
        .transient_source_event_times_with_abort(
            &event_deck(),
            6.0e-6,
            1.0e-7,
            &["Vpulse".to_string()],
            &ImmediateAbort,
        )
        .expect_err("pre-aborted enumeration must stop");
    assert!(matches!(aborted, SimulationError::Aborted));

    let mut config = SimulationConfig::default();
    let mut limits = ResourceLimits::default();
    limits.max_result_values = 3;
    config.resource_limits = limits;
    let bounded = Engine::new(config)
        .transient_source_event_times_with_abort(
            &event_deck(),
            6.0e-6,
            1.0e-7,
            &["Vpulse".to_string()],
            &NoAbort,
        )
        .expect_err("event schedule must obey the configured value limit");
    assert!(
        bounded.to_string().contains("result_values") && bounded.to_string().contains("3"),
        "unexpected resource-bound error: {bounded}"
    );
}

#[test]
fn hierarchical_canonical_source_name_is_accepted() {
    let netlist = Netlist::parse(
        "hierarchical source\n\
         .subckt driver p n\n\
         Vmod p n PULSE(0 1 1u 10n 10n 1u 4u)\n\
         .ends driver\n\
         Xdrv out 0 driver\n\
         R1 out 0 1k\n\
         .end\n",
    )
    .expect("hierarchical deck parses");
    let engine = Engine::new(SimulationConfig::default());

    engine
        .validate_transient_source_names_with_abort(&netlist, &["Xdrv.Vmod".to_string()], &NoAbort)
        .expect("elaborated hierarchical source name should resolve");
    assert_eq!(
        engine
            .transient_source_names(&netlist)
            .expect("hierarchical source catalog resolves"),
        vec!["Xdrv.VMOD".to_string()]
    );
}

fn source_events(
    deck: &str,
    stop: f64,
    config: SimulationConfig,
) -> Result<Vec<f64>, SimulationError> {
    let netlist = Netlist::parse(deck).expect("deck parses");
    Engine::new(config).transient_source_event_times_with_abort(
        &netlist,
        stop,
        stop / 1.0e7,
        &[],
        &NoAbort,
    )
}

/// ngspice and Xyce schedule a repeating source for as many periods as the
/// run spans. Each of these used to be refused, or with an unlimited policy
/// silently truncated, past one million cycles; their edges now reach the
/// end of the run.
#[test]
fn repeating_sources_past_a_million_cycles_schedule_every_cycle() {
    // PULSE: 1.2 million 500 ns periods, four edges each.
    let pulse = source_events(
        "pulse train\nV1 p 0 PULSE(0 1 0 1n 1n 248n 500n)\nR1 p 0 1k\n.end\n",
        0.6,
        SimulationConfig::default(),
    )
    .expect("a 1.2-million-cycle pulse train is scheduled");
    assert!(pulse.len() >= 4 * 1_200_000, "{} edges", pulse.len());
    for cycle in [1_000_000.0, 1_100_000.0, 1_199_999.0] {
        let start = cycle * 500.0e-9;
        assert!(contains_time(&pulse, start), "cycle {cycle} start");
        assert!(
            contains_time(&pulse, start + 250.0e-9),
            "cycle {cycle} fall"
        );
    }

    // PAT: a two-bit pattern repeated 1.2 million times. Its 1-to-0 edge is
    // centred on the 10 ns bit boundary, 9.5 ns to 10.5 ns into each cycle.
    let pattern = source_events(
        "pattern\nV1 p 0 PAT(1 0 0 1n 1n 10n b10) R=-1\nR1 p 0 1k\n.end\n",
        24.0e-3,
        SimulationConfig::default(),
    )
    .expect("a 1.2-million-cycle pattern is scheduled");
    for cycle in [1_000_000.0, 1_199_999.0] {
        let start = cycle * 20.0e-9;
        assert!(
            contains_time(&pattern, start),
            "pattern cycle {cycle} start"
        );
        for edge in [9.5e-9, 10.5e-9] {
            assert!(
                contains_time(&pattern, start + edge),
                "pattern cycle {cycle} edge {edge:e}"
            );
        }
    }

    // PWL R=0: a 2 ns triangle repeated 1.2 million times.
    let pwl = source_events(
        "repeating pwl\nV1 p 0 PWL(0 0 1n 1 2n 0) R=0\nR1 p 0 1k\n.end\n",
        2.4e-3,
        SimulationConfig::default(),
    )
    .expect("a 1.2-million-cycle PWL repetition is scheduled");
    for cycle in [1_000_000.0, 1_199_999.0] {
        let start = cycle * 2.0e-9;
        assert!(
            contains_time(&pwl, start + 1.0e-9),
            "pwl cycle {cycle} peak"
        );
    }
}

/// A schedule no table can hold is refused before a single cycle is
/// enumerated: by the result-value policy when one is set, and by the
/// allocator as a typed failure when the policy is unlimited.
#[test]
fn a_repeating_source_no_table_can_hold_is_refused_before_enumeration() {
    let deck = "fine pulse\nV1 p 0 PULSE(0 1 0 1e-28 1e-28 1e-28 4e-28)\nR1 p 0 1k\n.end\n";
    let policy = source_events(deck, 1.0, SimulationConfig::default())
        .expect_err("2.5e27 cycles exceed the result-value policy");
    assert!(
        matches!(policy, SimulationError::ResourceLimit(_)),
        "{policy}"
    );

    let mut unlimited = SimulationConfig::default();
    unlimited.resource_limits = ResourceLimits::unlimited();
    let allocation =
        source_events(deck, 1.0, unlimited).expect_err("2.5e27 cycles exceed every address space");
    assert!(
        matches!(allocation, SimulationError::Allocation { .. }),
        "an unholdable schedule is an allocation failure, not an abort: {allocation:?}"
    );
}
