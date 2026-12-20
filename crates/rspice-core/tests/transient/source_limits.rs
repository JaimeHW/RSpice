use rspice_core::{Engine, Netlist};

const RISE: f64 = 1e-9;
const FALL: f64 = 1.001e-9;
const MAX_STEP: f64 = 100e-12;
const STOP: f64 = 10e-9;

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
