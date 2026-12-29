use rspice_core::{Engine, Netlist};

const RISE: f64 = 1e-9;
const FALL: f64 = 1.001e-9;
const MAX_STEP: f64 = 100e-12;
const STOP: f64 = 10e-9;

#[test]
fn leaving_coincident_source_edges_cannot_snap_back_to_their_start() {
    let net = Netlist::parse(
        "short edge on a long clock\nV1 a 0 PULSE(0 1 .5 25p 25p .1 3)\n\
         V2 b 0 PWL(0 1 .5 1 .500000000025 0 2 0)\nR1 a 0 1k\nC1 a 0 1p\nC2 b 0 1p\n.end",
    )
    .unwrap();
    let result = Engine::default().run_tran(&net, 2.0, 1.0).unwrap();
    assert!(result.time.windows(2).all(|w| w[0] < w[1]));
    let a = result.try_voltage_waveform_named("a").unwrap();
    let b = result.try_voltage_waveform_named("b").unwrap();
    for (time, first, second) in [(0.5, 0.0, 1.0), (0.5 + 25e-12, 1.0, 0.0)] {
        let i = result.time.iter().position(|&t| t == time).unwrap();
        assert!((a[i] - first).abs() < 1e-12);
        assert!((b[i] - second).abs() < 1e-12);
    }
}

#[test]
fn behavioral_sines_resolve_even_exact_aliases_of_the_initial_step() {
    use rspice_core::analysis::evaluate_tran_measurements;
    for cycles in [100, 256, 512, 1000, 1024, 2048, 4096] {
        let hz = cycles * 1000;
        let deck = Netlist::parse(&format!(
            "* behavioral sine\nB1 a 0 V=sin(2*pi*{hz}*time)\nR1 a 0 1k\n.tran 0 1m\n\
             .meas tran avg_v AVG V(a)\n.meas tran rms_v RMS V(a)\n.end"
        ))
        .unwrap();
        let result = Engine::default()
            .run_tran(&deck, 1e-3, 1e-3 / 1024.0)
            .unwrap();
        let values = result.try_voltage_waveform_named("a").unwrap();
        let crossings = values
            .windows(2)
            .filter(|pair| pair[0] > 0.0 && pair[1] <= 0.0)
            .count();
        let peak = values.iter().copied().fold(0.0_f64, f64::max);
        let measures = evaluate_tran_measurements(&deck, &result);
        let avg = measures[0].value.unwrap();
        let rms = measures[1].value.unwrap();
        assert_eq!(crossings, cycles);
        assert!((1.0 - peak).abs() < 1e-3, "{cycles} cycles, peak {peak}");
        assert!(avg.abs() < 1e-3, "{cycles} cycles, avg {avg}");
        assert!(
            (rms - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-3,
            "{cycles} cycles, rms {rms}"
        );
        assert!(
            values.len() < 80 * cycles,
            "{} samples for {cycles} cycles",
            values.len()
        );
    }
}

#[test]
fn behavioral_timing_tracks_signed_carriers_products_and_modulation() {
    let run = |drive: &str| {
        let deck =
            Netlist::parse(&format!("* carrier\n{drive}\nR1 a 0 1k\n.tran 0 10u\n.end")).unwrap();
        Engine::default().run_tran(&deck, 1e-5, 1e-6).unwrap()
    };
    let widest = |drive| {
        run(drive)
            .time
            .windows(2)
            .map(|t| t[1] - t[0])
            .fold(0.0_f64, f64::max)
    };
    let reference = widest("V1 a 0 SIN(0 1 1meg)");
    assert!(reference > 20e-9 && reference < 25e-9);
    for drive in [
        "B1 0 a I=1m*cos(-2*pi*1meg*(time-1u))",
        "B1 a 0 V=sin(2*pi*250k*time)*cos(2*pi*750k*time)",
        "B1 a 0 V=sin(2*pi*500k*time+2*sin(2*pi*250k*time))",
    ] {
        let step = widest(drive);
        assert!(step <= reference * 1.00001, "{drive} uses {step:e}");
    }
    // A short high-frequency burst must release its limit outside its gate.
    let burst = run("B1 a 0 V=if(time<1u,sin(2*pi*10meg*time),0)");
    let mut inactive_max = 0.0_f64;
    for pair in burst.time.windows(2) {
        let dt = pair[1] - pair[0];
        if pair[1] <= 1e-6 {
            assert!(dt <= reference / 10.0 * 1.00001, "{dt:e}");
        } else if pair[0] >= 1e-6 {
            inactive_max = inactive_max.max(dt);
        }
    }
    // Formula samples can still interrupt the inactive intervals.
    assert!(inactive_max > 0.4 * reference, "{inactive_max:e}");
    let values = burst.try_voltage_waveform_named("a").unwrap();
    assert_eq!(
        values
            .windows(2)
            .filter(|p| p[0] > 0.0 && p[1] <= 0.0)
            .count(),
        10
    );
}

#[test]
fn behavioral_chirp_probes_inside_steps_even_when_endpoints_and_midpoint_agree() {
    let deck =
        Netlist::parse("* chirp\nB1 a 0 V=sin(2*pi*64*(time/1u)^2)\nR1 a 0 1k\n.tran 0 1u\n.end")
            .unwrap();
    let result = Engine::default().run_tran(&deck, 1e-6, 1e-6).unwrap();
    let values = result.try_voltage_waveform_named("a").unwrap();
    let crossings = values
        .windows(2)
        .filter(|p| p[0] > 0.0 && p[1] <= 0.0)
        .count();
    assert_eq!(crossings, 64);
    assert!(result.time.len() < 12_000, "{} samples", result.time.len());
}

#[test]
fn double_exponential_delivers_its_signed_area_at_both_source_kinds() {
    for polarity in [1.0, -1.0] {
        let deck = Netlist::parse(&format!(
            "* matched pulse shapes\n\
             I1 0 a DC 0 AC 1 EXP(0 {polarity}m 100u 0.1n 100u 1.1n)\n\
             C1 a 0 1p\nR1 a 0 100G\n\
             V2 b 0 DC 0 AC 1 EXP(0 {polarity} 100u 0.1n 100u 1.1n)\nR2 b 0 1k\n\
             .tran 0 1m\n.save V(a) V(b) I(I1)\n.end"
        ))
        .unwrap();
        let result = Engine::default()
            .run_tran(&deck, 1e-3, 1e-3 / 1024.0)
            .unwrap();
        let times = &result.time;
        let v = result.try_voltage_waveform_named("a").unwrap();
        let drive = result.try_voltage_waveform_named("b").unwrap();
        let current = result.try_branch_current_waveform_named("I1").unwrap();
        assert!(times.len() < 3000, "{} rows", times.len());
        assert_eq!(times.last(), Some(&1e-3));
        let mut charge = 0.0;
        for n in 1..times.len() {
            assert!((drive[n] * 1e-3 - current[n]).abs() < 1e-12);
            charge += (times[n] - times[n - 1]) * 0.5 * (current[n] + current[n - 1]);
        }
        let peak = v.iter().map(|x| x * polarity).fold(0.0_f64, f64::max);
        assert!((peak - 1.0).abs() < 0.01, "peak {peak}");
        assert!(
            (charge * polarity - 1e-12).abs() < 1e-14,
            "charge {charge:e}"
        );
        assert!((v.last().unwrap() * polarity - 0.9910403907).abs() < 0.005);
    }
}

#[test]
fn repeating_exp_resolves_each_pulse_without_tiny_steps_between_them() {
    for (dialect, td2) in [("qspice", "0"), ("ltspice", "100u")] {
        let deck = Netlist::parse(&format!(
            "* three short pulses\n.options rspice_exp_repeat={dialect}\n\
             I1 0 a EXP(0 1m 100u 0.1n {td2} 1.1n 200u 3)\n\
             C1 a 0 1p\nR1 a 0 100G\n.tran 0 1m\n.save V(a)\n.end"
        ))
        .unwrap();
        let result = Engine::default()
            .run_tran(&deck, 1e-3, 1e-3 / 1024.0)
            .unwrap();
        let v = result.try_voltage_waveform_named("a").unwrap();
        let expected = [0.009_f64, 0.007, 0.005]
            .map(|x| (-x).exp())
            .iter()
            .sum::<f64>();
        assert!(
            (v.last().unwrap() - expected).abs() < 0.015,
            "{dialect}: {:?}",
            v.last()
        );
        assert!(result.time.len() < 3000, "{} rows", result.time.len());
    }
}

#[test]
fn am_and_fm_measures_follow_nonintegral_windows() {
    use rspice_core::analysis::evaluate_tran_measurements;
    use std::f64::consts::TAU;
    for (source, am) in [
        ("AM(0 1 0.5 3.25k 80.75k)", true),
        ("SFFM(0 1 80.75k 0.7 3.25k)", false),
    ] {
        let deck = Netlist::parse(&format!(
            "* nonintegral window\nV1 a 0 {source}\nR1 a 0 1k\n.tran 0 1m\n\
             .meas tran avg_v AVG V(a)\n.meas tran rms_v RMS V(a)\n.end"
        ))
        .unwrap();
        let result = Engine::default()
            .run_tran(&deck, 1e-3, 1e-3 / 1024.0)
            .unwrap();
        let measurements = evaluate_tran_measurements(&deck, &result);
        // Independent midpoint quadrature on a dense uniform grid. Neither
        // the reference nor its window depends on any accepted step.
        let mut avg = 0.0;
        let mut square = 0.0;
        for n in 0..100_000 {
            let angle = TAU * (n as f64 + 0.5) / 100_000.0;
            let signal = (3.25 * angle).sin();
            let carrier = 80.75 * angle;
            let value = if am {
                (1.0 + 0.5 * signal) * carrier.sin()
            } else {
                (carrier + 0.7 * signal).sin()
            };
            avg += value / 100_000.0;
            square += value * value / 100_000.0;
        }
        assert!((measurements[0].value.unwrap() - avg).abs() < 0.003);
        assert!((measurements[1].value.unwrap() - square.sqrt()).abs() < 0.003);
    }
}

#[test]
fn finite_burst_resolves_the_active_cycle_and_releases_the_carrier() {
    let run = |cycles| {
        let deck = Netlist::parse(&format!(
            "* burst\nV1 a 0 SIN(0 1 1Meg 0 0 30 {cycles})\nR1 a 0 1k\n.tran 10u 1m\n.save V(a)\n.end"
        )).unwrap();
        Engine::default()
            .run_tran(&deck, 1e-3, 1e-3 / 1024.0)
            .unwrap()
    };
    let burst = run(1);
    let continuous = run(0);
    assert!(burst.time.len() * 10 < continuous.time.len());
    assert!(burst.time.contains(&1e-6));
    let v = burst.try_voltage_waveform_named("a").unwrap();
    for (i, &time) in burst.time.iter().enumerate() {
        let phase = std::f64::consts::TAU * (1e6 * time).min(1.0);
        assert!((v[i] - (phase + 30.0_f64.to_radians()).sin()).abs() < 1e-10);
        if time < 1e-6 {
            assert!(burst.time[i + 1] - time < 25e-9);
        }
    }
}

#[test]
fn signed_delayed_burst_holds_phase_while_the_envelope_and_other_carrier_continue() {
    use std::f64::consts::TAU;
    let deck = Netlist::parse(
        "* delayed burst and continuous tone\n\
         I1 0 a AC 1 SIN(0 1m -1Meg 10u 10k 30 1.25)\nR1 a 0 1k\n\
         V2 b 0 SIN(0 1 50k)\nR2 b 0 1k\n.tran 0 1m\n.save I(I1) V(b)\n.end",
    )
    .unwrap();
    let result = Engine::default()
        .run_tran(&deck, 1e-3, 1e-3 / 1024.0)
        .unwrap();
    let i = result.try_branch_current_waveform_named("I1").unwrap();
    let b = result.try_voltage_waveform_named("b").unwrap();
    let delay = 10.0 * 1e-6;
    let end = delay + 1.25 / 1e6;
    assert!(result.time.iter().any(|t| (t - end).abs() < 1e-18));
    let mut released = false;
    for (n, &t) in result.time.iter().enumerate().skip(1) {
        let age = (t - delay).max(0.0);
        let phase = 30.0_f64.to_radians() - TAU * (age * 1e6).min(1.25);
        let expected = phase.sin() * (-1e4 * age).exp();
        assert!((1e3 * i[n] - expected).abs() < 1e-10);
        assert!((b[n] - (TAU * 5e4 * t).sin()).abs() < 1e-10);
        let dt = t - result.time[n - 1];
        if t > delay + 1e-18 && t <= end + 1e-18 {
            assert!(dt < 25e-9);
        } else if t > end {
            assert!(dt < 500e-9);
            released |= dt > 250e-9;
        }
    }
    assert!(released);
}

#[test]
fn source_current_uses_the_solved_side_at_both_pwl_edges() {
    for second in ["", "I2 0 a PWL(0 0 1n 0 1n -250u 1001p -250u 1001p 0)"] {
        let deck = Netlist::parse(&format!(
            "* independent currents with coincident transitions\n\
             I1 0 a PWL(0 0 1n 0 1n 1m 1001p 1m 1001p 0)\n\
             {second}\nR1 a 0 1k\n.tran 100p 10n 0 100p\n.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, STOP, MAX_STEP).unwrap();
        let current = |name| result.try_branch_current_waveform_named(name).unwrap();
        let i1 = current("I1");
        let i2 = result.try_branch_current_waveform_named("I2");
        let ir = current("R1");
        let v = result.try_voltage_waveform_named("a").unwrap();
        for (i, &t) in result.time.iter().enumerate() {
            let drive = i1[i] + i2.map_or(0., |branch| branch[i]);
            assert!(
                (drive - ir[i]).abs() < 1e-10,
                "t={t:e} I={drive:e}, I(R1)={:e}",
                ir[i]
            );
            assert!((v[i] * drive - v[i] * ir[i]).abs() < 1e-10);
        }
        for (time, incoming) in [(RISE, 0.0), (FALL, 1e-3)] {
            let i = result.time.iter().position(|&t| t == time).unwrap();
            assert_eq!(i1[i], incoming);
            assert_eq!(i1[i + 1], 1e-3 - incoming);
        }
    }
}

#[test]
fn measuring_a_pulse_across_series_inductors_keeps_the_finite_fall_continuous() {
    let deck = Netlist::parse(
        "inductive divider\nV1 in 0 PULSE(0 1 0.1u 20n 20n 3.105u 6.25u)\n\
         L1 in out 10u\nL2 out 0 100u\n.tran 10n 3.3u 0 10n\n.meas tran avg_v AVG V(out)\n.end",
    )
    .unwrap();
    let result = Engine::default().run_tran(&deck, 3.3e-6, 10e-9).unwrap();
    let measures = rspice_core::analysis::evaluate_tran_measurements(&deck, &result);
    // L2 sees 10/11 of the source, whose two ramps add 20 ns of area.
    let expected = (10. / 11.) * (3.125 / 3.3);
    assert!((measures[0].value.unwrap() - expected).abs() < 1e-9);
}

#[test]
fn measured_voltage_jump_between_series_inductors_has_a_finite_limit_without_impulses() {
    let deck = Netlist::parse(
        "winding cutset\nV1 in 0 PWL(0 0 0.1u 0 0.1u 1)\nR1 in a 1\n\
         L1 a out 10u\nL2 out 0 100u\n.tran 10n 3.3u 0 10n\n.meas tran avg_v AVG V(out)\n.end",
    )
    .unwrap();
    let result = Engine::default().run_tran(&deck, 3.3e-6, 10e-9).unwrap();
    assert!(result.current_impulses.is_none() && result.voltage_impulses.is_none());
    let measures = rspice_core::analysis::evaluate_tran_measurements(&deck, &result);
    // After the jump V(out) = (100/110) exp(-(t - 0.1us) / 110us).
    let expected = -100. * (-3.2_f64 / 110.).exp_m1() / 3.3;
    assert!((measures[0].value.unwrap() - expected).abs() < 1e-8);
}

/// One picosecond of 1 mA is exactly 1 fC. The 100 ps step ceiling is
/// intentionally much wider than the pulse. A trapezoid across either
/// discontinuity makes the result depend on the controller's next step.
#[test]
fn finite_jump_measures_use_outgoing_currents_even_at_checkpoint_seams() {
    use rspice_core::analysis::evaluate_tran_measurements;
    use rspice_core::{NoAbort, engine::TransientStartupMode};
    let engine = Engine::default();
    for (drive, label, sign, extra, load) in [
        (
            "I1 0 a PWL(0 0 1n 0 1n 1m 1001p 1m 1001p 0)",
            "I1",
            1.,
            "",
            "I(R1)",
        ),
        (
            "V1 a 0 PWL(0 0 1n 0 1n 1 1001p 1 1001p 0)",
            "V1",
            -1.,
            "",
            "I(R1)",
        ),
        (
            "I1 a 0 PWL(0 0 1n 0 1n -1m 1001p -1m 1001p 0)",
            "I1",
            -1.,
            "C1 a 0 1p",
            "{I(C1)+I(R1)}",
        ),
    ] {
        let deck = Netlist::parse(&format!(
            "* finite jump controls\n{drive}\n{extra}\nR1 a 0 1k\n.tran 100p 10n 0 100p\n\
             .meas tran source INTEG I({label})\n\
             .meas tran load INTEG {load}\n\
             .meas tran clipped INTEG I({label}) FROM=1000.25p TO=1000.75p\n\
             .meas tran avg_i AVG I({label}) FROM=0 TO=10n\n\
             .meas tran rms_i RMS I({label}) FROM=0 TO=10n\n.end"
        ))
        .unwrap();
        let result = engine.run_tran(&deck, STOP, MAX_STEP).unwrap();
        let measures = |result| {
            evaluate_tran_measurements(&deck, result)
                .into_iter()
                .map(|measurement| measurement.value.unwrap())
                .collect::<Vec<_>>()
        };
        let values = measures(&result);
        let expected = [sign * 1e-15, 1e-15, sign * 0.5e-15, sign * 1e-7, 1e-5];
        assert_eq!(values.len(), expected.len());
        for (v, want) in values.iter().zip(expected) {
            assert!((v / want - 1.).abs() < 1e-6, "{drive} {v:e} vs {want:e}");
        }

        // End the chunks on the two jumps, so both outgoing values must
        // survive into the next chunk.
        if extra.is_empty() {
            let columns = result
                .branch_currents
                .iter()
                .map(|v| Some(v.as_slice()))
                .chain(
                    result
                        .store_traces
                        .iter()
                        .map(|trace| Some(trace.values.as_slice())),
                )
                .collect::<Vec<_>>();
            let mut stream =
                rspice_core::analysis::TranMeasureStream::plan(&deck, &result, &columns, &NoAbort)
                    .unwrap()
                    .unwrap();
            assert!(!stream.derives());
            stream.axis(&result.time);
            let mut start = 0;
            for edge in [RISE, FALL, STOP] {
                let end = result.time.partition_point(|&t| t <= edge);
                let inputs = stream
                    .columns()
                    .iter()
                    .map(|&i| &columns[i].unwrap()[start..end])
                    .collect::<Vec<_>>();
                stream.rows(&result.time[start..end], &inputs);
                start = end;
            }
            assert!(!stream.next_pass());
            let streamed = stream.finish(&deck, &result, &NoAbort).unwrap().unwrap();
            assert_eq!(streamed.len(), expected.len());
            for (item, want) in streamed.iter().zip(expected) {
                assert!(
                    (item.value.unwrap() / want - 1.).abs() < 1e-6,
                    "{drive} {item:?}"
                );
            }
        }
        for seam in [RISE, FALL] {
            let (first, end) = engine
                .run_tran_checkpointed_at_with_startup_mode_and_abort(
                    &deck,
                    (STOP, MAX_STEP),
                    seam,
                    TransientStartupMode::OperatingPoint,
                    &NoAbort,
                )
                .unwrap();
            let checkpoint = end.into_checkpoint().unwrap();
            let (last, _) = engine
                .run_tran_resume_with_abort(&deck, &checkpoint, STOP, MAX_STEP, &NoAbort)
                .unwrap();
            for name in [label, "R1"] {
                assert_eq!(
                    first
                        .try_branch_current_waveform_named(name)
                        .unwrap()
                        .last(),
                    last.try_branch_current_waveform_named(name)
                        .unwrap()
                        .first(),
                    "{drive} at {seam:e}"
                );
            }
            let partial = |result: &_| evaluate_tran_measurements(&deck, result)[0].value.unwrap();
            assert!(
                (partial(&first) + partial(&last) - expected[0]).abs() < 1e-21,
                "{drive} at {seam:e}"
            );
        }
    }
}

#[test]
fn a_measurement_needs_no_source_time_basis_in_a_passive_circuit() {
    let deck = Netlist::parse(
        "* free decay\nR1 a 0 1k\nC1 a 0 1p\n.ic V(a)=1\n.tran 1p 1n\n.meas tran q INTEG I(R1)\n.end",
    ).unwrap();
    let result = Engine::default().run_tran(&deck, 1e-9, 1e-12).unwrap();
    let q = rspice_core::analysis::evaluate_tran_measurements(&deck, &result)[0]
        .value
        .unwrap();
    assert!((q / 1e-12 - (1. - (-1.0_f64).exp())).abs() < 1e-3);
}

#[test]
fn bare_voltage_operands_observe_the_outgoing_value_without_a_wrapped_probe() {
    for operand in ["a", "{a}", "{2*a-a}"] {
        let deck = Netlist::parse(&format!(
            "bare voltage\nV1 a 0 PWL(0 0 1n 0 1n 1 1001p 1 1001p 0)\nR1 a 0 1k\n\
             .tran 100p 10n 0 100p\n.meas tran vs INTEG {operand}\n.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, STOP, MAX_STEP).unwrap();
        let values = rspice_core::analysis::evaluate_tran_measurements(&deck, &result);
        assert!(
            (values[0].value.unwrap() / 1e-12 - 1.).abs() < 1e-6,
            "{operand}"
        );
    }
}

#[test]
fn outgoing_measurements_resolve_subcircuit_pins_even_without_a_physical_probe() {
    let deck = Netlist::parse(
        "aliased jumps\n\
         V1 a 0 PWL(0 0 1n 0 1n 1 1001p 1 1001p 0)\n\
         X1 a 0 outer\n.subckt outer p n\nX2 p n cell\n.ends\n\
         .subckt cell hi lo\nR1 hi m 500\nR2 m lo 500\n.ends\n\
         .tran 100p 10n 0 100p\n\
         .meas tran vs INTEG V(X1:p)\n.meas tran avg1 AVG V(X1.X2:hi,X1:n)\n\
         .meas tran rms1 RMS {V(X1:x2.hi)-V(X1.X2:m)}\n.end",
    )
    .unwrap();
    let result = Engine::default().run_tran(&deck, STOP, MAX_STEP).unwrap();
    let measures = rspice_core::analysis::evaluate_tran_measurements(&deck, &result);
    let expected = [1e-12, 1e-4, 5e-3];
    assert_eq!(measures.len(), expected.len());
    for (item, want) in measures.iter().zip(expected) {
        assert!((item.value.unwrap() / want - 1.).abs() < 1e-6, "{item:?}");
    }
}

#[test]
fn differential_averages_and_expressions_share_outgoing_node_values() {
    let deck = Netlist::parse(
        "coincident jumps\n\
         V1 a 0 PWL(0 0 1n 0 1n 1 1001p 1 1001p 0)\n\
         V2 b 0 PWL(0 0 1n 0 1n -1 1001p -1 1001p 0)\n\
         R1 a b 1k\n.tran 100p 10n 0 100p\n\
         .meas tran av AVG V(b,a)\n.meas tran rms RMS V(a,b)\n\
         .meas tran vs INTEG {V(a,b)*V(0,a)}\n.meas tran pos INTEG V(a,0)\n\
         .meas tran neg INTEG V(0,a)\n.end",
    )
    .unwrap();
    let result = Engine::default().run_tran(&deck, STOP, MAX_STEP).unwrap();
    let measures = rspice_core::analysis::evaluate_tran_measurements(&deck, &result);
    // A 2 V difference for 1 ps out of 10 ns. Requesting individual
    // differences must not change the product in the third measurement.
    let expected = [-2e-4, 2e-2, -2e-12, 1e-12, -1e-12];
    assert_eq!(measures.len(), expected.len());
    for (item, want) in measures.iter().zip(expected) {
        assert!((item.value.unwrap() / want - 1.).abs() < 1e-6, "{item:?}");
    }
}

#[test]
fn derived_current_and_internal_node_probes_observe_the_outgoing_side() {
    for (probe, expected) in [
        ("IM(V1)", 1e-15),
        ("v1#bRanch", -1e-15),
        ("{IR(V1)}", -1e-15),
        ("{IM(X1:R2)}", 1e-15),
        ("N(a)", 1e-12),
        ("N(X1:p)", 1e-12),
        ("{N(X1.p)}", 1e-12),
        ("{N(a)*IR(V1)}", -1e-15),
    ] {
        let deck = Netlist::parse(&format!(
            "derived probes\nV1 a 0 PWL(0 0 1n 0 1n 1 1001p 1 1001p 0)\n\
             X1 a 0 cell\n.subckt cell p n\nR2 p n 1k\n.ends\n\
             .tran 100p 10n 0 100p\n.meas tran value INTEG {probe}\n.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, STOP, MAX_STEP).unwrap();
        let values = rspice_core::analysis::evaluate_tran_measurements(&deck, &result);
        assert!(
            values[0]
                .value
                .is_some_and(|v| (v / expected - 1.).abs() < 1e-6),
            "{probe} {:?}",
            values[0]
        );
    }
}

#[test]
fn measured_power_uses_outgoing_voltage_and_current_without_extra_probe_requests() {
    for (source, name) in [
        ("I1 0 a PWL(0 0 1n 0 1n 1m 1001p 1m 1001p 0)", "I1"),
        ("V1 a 0 PWL(0 0 1n 0 1n 1 1001p 1 1001p 0)", "V1"),
    ] {
        let deck = Netlist::parse(&format!(
            "power\n{source}\nR1 a b 500\nX1 b 0 cell\n.subckt cell p n\nR2 p n 500\n.ends\n\
             .save V(b)\n.tran 100p 10n 0 100p\n\
             .meas tran drive INTEG P({name})\n.meas tran load INTEG W(R1)\n\
             .meas tran average AVG P(R1)\n.meas tran rms1 RMS {{W(X1:R2)}}\n\
             .meas tran total INTEG {{P(R1)+W(X1:R2)}}\n.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, STOP, MAX_STEP).unwrap();
        let measures = rspice_core::analysis::evaluate_tran_measurements(&deck, &result);
        let expected = [-1e-15, 5e-16, 5e-8, 5e-6, 1e-15];
        assert_eq!(measures.len(), expected.len());
        for (item, want) in measures.iter().zip(expected) {
            assert!(
                (item.value.unwrap() / want - 1.).abs() < 1e-6,
                "{name} {item:?}"
            );
        }
        assert_eq!(
            result
                .store_traces
                .iter()
                .filter(|trace| trace.name.starts_with("__RSPICE_OUTGOING__"))
                .count(),
            3
        );
    }
}

#[test]
fn lead_power_uses_the_solved_reference_and_the_decks_ground_aliases() {
    use rspice_core::config::ExpressionDialect;
    use rspice_core::netlist::NetlistParseOptions;
    for (xyce, positive, negative) in [
        (false, "GND!", "0"),
        (true, "gnd", "0"),
        (true, "GND!", "0"),
        (false, "live", "gnd"),
        (true, "live", "return"),
    ] {
        let mut options = NetlistParseOptions::default();
        if xyce {
            options.expression_dialect = ExpressionDialect::Xyce;
        }
        let netlist = Netlist::parse_with_options(
            &format!(
                "Power reference\nV1 {positive} {negative} PWL(0 0 1n 0 1n 2 2n 2 2n 0)\n\
                 R1 {positive} {negative} 1k\n.tran 100p 10n 0 100p\n\
                 .meas tran absorbed INTEG P(R1)\n.meas tran delivered INTEG W(V1)\n.end"
            ),
            options,
        )
        .unwrap();
        let result = Engine::default()
            .run_tran(&netlist, STOP, MAX_STEP)
            .unwrap();
        let values = rspice_core::analysis::evaluate_tran_measurements(&netlist, &result);
        assert_eq!(values.len(), 2);
        for (item, expected) in values.iter().zip([4e-12, -4e-12]) {
            assert!(
                item.value
                    .is_some_and(|value| (value / expected - 1.).abs() < 1e-7),
                "{positive} {negative} {item:?}"
            );
        }
    }
}

#[test]
fn current_parameters_share_branch_storage_and_include_physical_impulses() {
    use rspice_core::analysis::{
        evaluate_tran_measurements, evaluate_tran_output_requests_with_abort,
    };
    let run = |selection: &str| {
        let deck = Netlist::parse(&format!(
            "Current parameters\nV1 in 0 PWL(0 0 4n 0 4n 2)\nR1 in 0 1k\nC1 in 0 1p\nR2 spare 0 1k\n\
             .save V(in)\n{selection}\n.tran 100p 10n 0 100p\n.end"
        )).unwrap();
        let result = Engine::default().run_tran(&deck, STOP, MAX_STEP).unwrap();
        (deck, result)
    };
    for selection in [
        ".save @R1[i]",
        ".save @R*[I]",
        ".save R1:i",
        ".print tran {@r1[i]}",
        ".print tran {r1#branch}",
    ] {
        let (deck, result) = run(selection);
        let current = result.try_device_op_waveform_named("R1", "i").unwrap();
        assert_eq!(current.len(), result.time.len(), "{selection}");
        assert!((current.last().unwrap() - 0.002).abs() < 1e-12);
        assert!(std::ptr::eq(
            current,
            result.try_branch_current_waveform_named("R1").unwrap()
        ));
        assert_eq!(
            result
                .try_branch_current_waveform_named("R2")
                .is_some_and(|i| !i.is_empty()),
            selection.contains('*'),
            "{selection}"
        );
        if selection.starts_with(".print") {
            let columns = evaluate_tran_output_requests_with_abort(
                &deck,
                &result,
                Default::default(),
                &rspice_core::NoAbort,
            )
            .unwrap();
            assert_eq!(columns.len(), 1);
            assert_eq!(columns[0].2, current);
        }
    }
    let (deck, result) = run(".meas tran q1 INTEG @R1[i]\n.meas tran q2 INTEG {@C1[i]}\n\
         .meas tran q3 INTEG @V1[i]\n.meas tran q4 INTEG {R1:i + @C1[i]}\n.meas tran q5 INTEG {2*v1#BRANCH}");
    let values = evaluate_tran_measurements(&deck, &result);
    assert_eq!(values.len(), 5);
    for (item, expected) in values.iter().zip([12e-12, 2e-12, -14e-12, 14e-12, -28e-12]) {
        assert!(
            item.value.is_some_and(|v| (v / expected - 1.).abs() < 1e-6),
            "{item:?}"
        );
    }
}

#[test]
fn power_parameters_retain_only_the_required_passive_leads() {
    for selection in [
        ".save @r1[p]",
        ".save @r*[P]",
        ".print tran {@R1[p]}",
        ".save R1:p",
        ".meas tran energy INTEG {@R1[p]}",
        ".meas tran energy INTEG R1:p",
    ] {
        let deck = Netlist::parse(&format!(
            "Parameter power\nV1 in 0 PWL(0 0 1n 0 1n 2 2n 2 2n 0)\nR1 in 0 1k\n\
             R2 spare 0 1k\n.save V(in)\n{selection}\n.tran 100p 10n 0 100p\n.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, STOP, MAX_STEP).unwrap();
        let power = result
            .try_device_op_waveform_named("R1", "p")
            .unwrap_or_else(|| panic!("{selection}"));
        assert!(
            power.iter().any(|&v| (v - 0.004).abs() < 1e-12),
            "{selection}"
        );
        assert_eq!(
            result.try_device_op_waveform_named("R2", "p").is_some(),
            selection.contains('*'),
            "{selection}"
        );
        for item in rspice_core::analysis::evaluate_tran_measurements(&deck, &result) {
            assert!(
                item.value.is_some_and(|v| (v / 4e-12 - 1.).abs() < 1e-7),
                "{selection} {item:?}"
            );
        }
    }
}

#[test]
fn lead_power_checks_impulses_on_the_observed_device_in_its_own_window() {
    use rspice_core::analysis::evaluate_tran_measurements;
    let netlist = Netlist::parse(
        "Lead power\nV1 out 0 PWL(0 2 4n 2 4n 1)\nC1 out 0 1p\nR1 out 0 1k\n\
         V2 other 0 2\nR2 other 0 1k\n.save P(V1) P(R1) P(V2)\n.tran 100p 10n 0 100p\n\
         .meas tran resistor INTEG P(R1)\n.meas tran alias INTEG {@R1[p]}\n\
         .meas tran unrelated INTEG W(V2)\n.meas tran before INTEG P(V1) FROM=1n TO=3n\n\
         .meas tran ideal INTEG W(V1)\n.meas tran param_integ INTEG @V1[p]\n.end",
    )
    .unwrap();
    let result = Engine::default()
        .run_tran(&netlist, STOP, MAX_STEP)
        .unwrap();
    let values = evaluate_tran_measurements(&netlist, &result);
    assert_eq!(values.len(), 6);
    for (item, expected) in values.iter().zip([22e-12, 22e-12, -40e-12, -8e-12]) {
        assert!(
            item.value.is_some_and(|v| (v / expected - 1.).abs() < 1e-6),
            "{item:?}"
        );
    }
    for item in &values[4..] {
        assert!(
            item.error
                .as_ref()
                .is_some_and(|e| e.contains("impulse product")),
            "{item:?}"
        );
    }
}

#[test]
fn saved_power_and_a_same_named_node_keep_distinct_outgoing_values() {
    for (extra, node) in [("", 1e-15), ("V2 R1.p 0 5", 5.0 * STOP)] {
        let deck = Netlist::parse(&format!(
            "saved power\nV1 a 0 PWL(0 0 1n 0 1n 1 1001p 1 1001p 0)\nR1 a 0 1k\n\
             {extra}\n.save P(R1)\n.tran 100p 10n 0 100p\n\
             .meas tran device INTEG R1:p\n.meas tran saved INTEG @R1[p]\n\
             .meas tran expr INTEG {{2*@R1[p]}}\n.meas tran bare INTEG R1.p\n\
             .meas tran internal INTEG N(R1:p)\n.end"
        ))
        .unwrap();
        let result = Engine::default().run_tran(&deck, STOP, MAX_STEP).unwrap();
        let values = rspice_core::analysis::evaluate_tran_measurements(&deck, &result);
        let expected = [1e-15, 1e-15, 2e-15, node, node];
        assert_eq!(values.len(), expected.len());
        for (item, want) in values.iter().zip(expected) {
            assert!(
                item.value.is_some_and(|v| (v / want - 1.).abs() < 1e-6),
                "{extra} {item:?}"
            );
        }
    }
}

#[test]
fn mixed_energy_and_voltage_integrals_use_the_same_side_as_the_load() {
    use rspice_core::analysis::evaluate_tran_measurements;
    let mut ladder = String::new();
    for k in 1..=1024 {
        ladder.push_str(&format!("Rsh{k} n{k} 0 1k\nRl{k} n{k} n{} 1k\n", k - 1));
    }
    for extra in [
        "",
        "C2 b 0 1p\nR2 b 0 1k",
        "D1 b 0 D\nR2 b 0 1k\n.model D D",
        "Rk a b 1e15\nD1 b 0 D\n.model D D",
        &ladder,
    ] {
        for (drive, name, sign) in [
            ("I1 0 a PWL(0 0 1n 0 1n 1m 1001p 1m 1001p 0)", "I1", 1.),
            ("V1 a 0 PWL(0 0 1n 0 1n 1 1001p 1 1001p 0)", "V1", -1.),
        ] {
            let deck = Netlist::parse(&format!(
                "* rectangular pulse\n{drive}\n{extra}\nR1 a 0 1k\n.tran 100p 10n 0 100p\n\
               .meas tran q INTEG I(R1)\n.meas tran e INTEG {{V(a)*I(R1)}}\n\
               .meas tran vs INTEG V(a)\n.meas tran drv INTEG I({name})\n.meas tran dv INTEG V(0,a)\n.end"
            ))
            .unwrap();
            let result = Engine::default().run_tran(&deck, STOP, MAX_STEP).unwrap();
            let measures = evaluate_tran_measurements(&deck, &result);
            assert_eq!(measures.len(), 5);
            for (item, want) in measures
                .iter()
                .zip([1e-15, 1e-15, 1e-12, sign * 1e-15, -1e-12])
            {
                assert!(
                    (item.value.unwrap() / want - 1.).abs() < 1e-6,
                    "{drive} {:?}: {item:?} vs {want:e}",
                    extra.lines().next()
                );
            }
        }
    }
}
