//! Public fail-closed contracts for transient-waveform Fourier analysis.

use std::f64::consts::PI;

use rspice_core::Netlist;
use rspice_core::abort_signal::{CountingAbort, NoAbort};
use rspice_core::analysis::fourier::{
    FourierAnalysis, FourierConfig, FourierError, FourierMethod, FourierRecord, FourierResult,
};
use rspice_core::netlist::OutputSymbolKind::{Device, Node};
use rspice_core::netlist::{
    NetlistParseOptions, OutputDirectiveKind, ParseError, validate_output_requests,
    validate_output_symbols,
};

fn analyzer(fundamental: f64, harmonics: usize) -> FourierAnalysis {
    FourierAnalysis::new(FourierConfig::new(fundamental).with_harmonics(harmonics))
}

/// What the default rule reads of harmonic `k` sampled `per_period` times a
/// period: it integrates the samples' piecewise-linear interpolant, whose
/// series is the waveform's scaled by `sinc^2(pi k / N)`, with no phase shift.
fn interpolant_gain(harmonic: usize, per_period: usize) -> f64 {
    let x = PI * harmonic as f64 / per_period as f64;
    (x.sin() / x).powi(2)
}

fn full_period_fixture() -> (Vec<f64>, Vec<f64>) {
    let time: Vec<_> = (0..=24).map(|index| index as f64 / 24.0).collect();
    let values = vec![1.0; time.len()];
    (time, values)
}

#[test]
fn fourier_and_pss_share_finite_scale_invariant_quadrature() {
    for frequency in [1e-300, 1.0, 1e300, 1e308] {
        let period = 1.0 / frequency;
        let time = (0..=128)
            .map(|index| (index as f64 / 128.0) * period)
            .collect::<Vec<_>>();
        for amplitude in [1e-300, 1.0, 1e300] {
            let values = (0..=128)
                .map(|index| amplitude * (0.25 + (2.0 * PI * index as f64 / 128.0).sin()))
                .collect::<Vec<_>>();
            let fourier = analyzer(frequency, 1).analyze(&time, &values).unwrap();
            let mut pss = rspice_core::analysis::PssResult::new(period, 1, time.len());
            pss.time = time.clone();
            pss.waveforms[0] = rspice_core::analysis::PeriodicWaveform::from_values(values);
            let periodic = pss.harmonics(1, 1);
            for (harmonics, gain) in [
                (&fourier.harmonics, interpolant_gain(1, 128)),
                (&periodic, 1.0),
            ] {
                assert!((harmonics[0].magnitude / amplitude - 0.25).abs() < 2e-14);
                assert!((harmonics[1].magnitude / amplitude - gain).abs() < 2e-14);
                assert!((harmonics[1].phase + 90.0).abs() < 2e-12);
            }
        }
    }
}

#[test]
fn harmonics_of_a_small_ripple_are_independent_of_its_dc_level() {
    // These integer samples are all represented exactly, even on the large bias.
    // Clip the window inside two ramps to exercise boundary interpolation too.
    let time: Vec<_> = (0..=48).map(|i| i as f64 / 47.).collect();
    let wave: Vec<_> = (0..=48_i32).map(|i| (24 - (i - 24).abs()) as f64).collect();
    for method in [
        FourierMethod::Interpolant,
        FourierMethod::LinearGrid,
        FourierMethod::SplineGrid,
    ] {
        let mut config = FourierConfig::new(1.).with_harmonics(5).with_method(method);
        config.window_stop = Some(1.01);
        let analysis = FourierAnalysis::new(config);
        let reference = analysis.analyze(&time, &wave).unwrap();
        for level in [2_f64.powi(51), -2_f64.powi(51)] {
            let flat = analysis.analyze(&time, &vec![level; time.len()]).unwrap();
            assert_eq!(flat.dc_component, level);
            assert!(flat.harmonics[1..].iter().all(|h| h.magnitude == 0.));
            let biased: Vec<_> = wave.iter().map(|&v| level + v).collect();
            let result = analysis.analyze(&time, &biased).unwrap();
            assert!((result.thd.unwrap() - reference.thd.unwrap()).abs() < 1e-11);
            for (actual, expected) in result.harmonics[1..].iter().zip(&reference.harmonics[1..]) {
                assert!(
                    (actual.magnitude - expected.magnitude).abs() < 2e-13,
                    "{method:?} {actual:?} {expected:?}"
                );
            }
        }
    }
}

#[test]
fn a_tone_outside_the_requested_bins_does_not_supply_a_carrier() {
    let time = [0., 0.125, 0.25, 0.375, 0.5, 0.625, 0.75, 0.875, 1.];
    let wave = [0., 1., 0., -1., 0., 1., 0., -1., 0.];
    let result = analyzer(1., 1).analyze(&time, &wave).unwrap();
    assert!(result.fundamental().unwrap().magnitude < 1e-14);
    assert_eq!(result.thd, None);
}

#[test]
fn a_constant_on_a_fixed_grid_still_aliases_at_the_sampling_frequency() {
    for method in [FourierMethod::LinearGrid, FourierMethod::SplineGrid] {
        let config = FourierConfig::new(1.)
            .with_harmonics(200)
            .with_method(method);
        let result = FourierAnalysis::new(config)
            .analyze(&[0., 0.5, 1.], &[2.; 3])
            .unwrap();
        assert_eq!(result.harmonics[200].magnitude, 4.);
    }
}

#[test]
fn fourier_dc_retains_small_terms_between_canceling_large_contributions() {
    let time = (0..=128)
        .map(|index| index as f64 / 128.0)
        .collect::<Vec<_>>();
    for (large, small) in [(1e16, 1.0), (1e300, 1e-300)] {
        let mut values = vec![small; time.len()];
        values[0] = 0.0;
        values[1] = large;
        values[127] = -large;
        values[128] = 0.0;
        let result = analyzer(1.0, 1).analyze(&time, &values).unwrap();
        // Each of the 125 remaining interior knots has trapezoidal weight 1/128.
        assert!(
            (result.dc_component / small - 125.0 / 128.0).abs() < 2e-15,
            "{}",
            result.dc_component
        );
    }
}

#[test]
fn cooperative_abort_stops_fourier_qualification_before_completion() {
    let samples = 8_193usize;
    let time = (0..samples)
        .map(|index| index as f64 / (samples - 1) as f64)
        .collect::<Vec<_>>();
    let values = time
        .iter()
        .map(|time| (2.0 * PI * time).sin())
        .collect::<Vec<_>>();
    let abort = CountingAbort::new(5);

    assert!(matches!(
        analyzer(1.0, 16).analyze_with_abort(&time, &values, &abort),
        Err(FourierError::Aborted)
    ));
    assert_eq!(abort.observed_at(), Some(6));
    assert_eq!(
        abort.polls_after_abort(),
        0,
        "qualification must return at the poll that reported cancellation"
    );
}

#[test]
fn empty_and_misaligned_waveforms_fail_closed() {
    let analysis = analyzer(1.0, 3);

    assert!(matches!(
        analysis.analyze(&[], &[]),
        Err(FourierError::EmptyWaveform)
    ));
    assert!(matches!(
        analysis.analyze(&[0.0, 0.5, 1.0], &[1.0, 1.0]),
        Err(FourierError::LengthMismatch {
            time_points: 3,
            values: 2
        })
    ));
}

#[test]
fn nonfinite_time_and_value_samples_fail_with_their_indices() {
    let analysis = analyzer(1.0, 3);

    for (index, bad) in [(0, f64::NAN), (1, f64::INFINITY), (2, f64::NEG_INFINITY)] {
        let mut time = [0.0, 0.5, 1.0];
        time[index] = bad;
        assert!(matches!(
            analysis.analyze(&time, &[1.0, 1.0, 1.0]),
            Err(FourierError::NonFiniteTime {
                index: actual,
                ..
            }) if actual == index
        ));

        let mut values = [1.0, 1.0, 1.0];
        values[index] = bad;
        assert!(matches!(
            analysis.analyze(&[0.0, 0.5, 1.0], &values),
            Err(FourierError::NonFiniteValue {
                index: actual,
                ..
            }) if actual == index
        ));
    }
}

#[test]
fn invalid_fundamental_frequencies_are_rejected_before_computation() {
    let (time, values) = full_period_fixture();
    for frequency in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(matches!(
            analyzer(frequency, 3).analyze(&time, &values),
            Err(FourierError::InvalidFundamentalFrequency { .. })
        ));
    }
}

#[test]
fn four_directive_rejects_invalid_fundamentals_at_the_authored_line() {
    for authored in ["0", "-1k", "1e309"] {
        let deck =
            format!("invalid Fourier fundamental\nV1 out 0 1\n.four {authored} V(out)\n.end\n");
        let error = Netlist::parse(&deck).expect_err("invalid .FOUR fundamental must not parse");
        assert!(
            matches!(
                error,
                ParseError::Syntax { line: 3, ref message }
                    if message.contains(".FOUR fundamental frequency")
                        && message.contains("positive and finite")
            ),
            "invalid `.FOUR {authored}` lost its line-aware diagnostic: {error}"
        );
    }
}

#[test]
fn unresolved_four_symbols_are_reported_in_authored_operand_order() {
    // Xyce builds one operator per `.FOUR` operand in sequence and reports
    // each failure as it reaches it, so its diagnostic order is the authored
    // order. `P` and `W` are operators RSpice does not classify as probes;
    // that must not push them behind the operands it does classify.
    let deck = "ill-formed .FOUR outputs\n\
                VS 1 0 SIN(0 1.0 1KHZ 0 0)\n\
                R1 1 0 100\n\
                .TRAN 0 1ms\n\
                .FOUR 1KHZ I(BogoDevice1) P(BogoDevice2) W(BogoDevice3) V(2) N(3)\n\
                .END\n";
    let netlist = Netlist::parse(deck).expect("the deck itself is well formed");
    let error = validate_output_symbols(&netlist)
        .expect_err("every `.FOUR` operand names a symbol the circuit does not define");
    let ParseError::OutputSymbolValidation(error) = error else {
        panic!("expected the typed output-symbol validation failure, got {error}");
    };
    let reported = error
        .unresolved
        .iter()
        .map(|symbol| {
            (
                symbol.operator.to_ascii_uppercase(),
                symbol.symbol.clone(),
                symbol.kind,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        reported,
        vec![
            ("I".to_string(), "BogoDevice1".to_string(), Device),
            ("P".to_string(), "BogoDevice2".to_string(), Device),
            ("W".to_string(), "BogoDevice3".to_string(), Device),
            ("V".to_string(), "2".to_string(), Node),
            ("N".to_string(), "3".to_string(), Node),
        ]
    );
    assert!(
        error
            .unresolved
            .iter()
            .all(|symbol| symbol.origin.line == 5),
        "every unresolved `.FOUR` symbol keeps its authored card line"
    );
}

#[test]
fn unresolved_print_symbols_are_typed_ordered_and_repeated() {
    // Each operand is its own request, so one name used twice is reported twice.
    let error = Netlist::parse_validated(
        "* invalid outputs\nV1 1 0 1\n.PRINT OP I(RBogo) V(2) {VP(bogo9)} {VM(bogo9)}\n.OP\n.END\n",
    )
    .expect_err("every `.PRINT` operand names a symbol the circuit does not define");
    let ParseError::OutputSymbolValidation(error) = error else {
        panic!("expected the typed output-symbol validation failure, got {error}");
    };
    let reported = error
        .unresolved
        .iter()
        .map(|symbol| {
            (
                symbol.directive,
                symbol.operator.as_str(),
                symbol.symbol.as_str(),
                symbol.kind,
                symbol.origin.line,
                symbol.origin.path.as_deref(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        reported,
        vec![
            (OutputDirectiveKind::Print, "I", "RBogo", Device, 3, None),
            (OutputDirectiveKind::Print, "V", "2", Node, 3, None),
            (OutputDirectiveKind::Print, "VP", "bogo9", Node, 3, None),
            (OutputDirectiveKind::Print, "VM", "bogo9", Node, 3, None),
        ]
    );
}

#[test]
fn unresolved_output_symbols_keep_the_deck_file_provenance() {
    let path =
        std::env::temp_dir().join(format!("rspice-invalid-output-{}.cir", std::process::id()));
    std::fs::write(
        &path,
        "invalid output\nV1 1 0 1\n.PRINT OP V(missing)\n.END\n",
    )
    .unwrap();
    let source = Netlist::read_source_with_options_and_abort(
        &path,
        NetlistParseOptions::default(),
        &NoAbort,
    )
    .unwrap();
    let netlist =
        Netlist::parse_with_path_and_options(&source, &path, NetlistParseOptions::default())
            .unwrap();
    let error =
        validate_output_requests(&netlist).expect_err("V(missing) names no node of the deck");
    let deck = std::fs::canonicalize(&path).unwrap();
    let ParseError::OutputSymbolValidation(error) = error else {
        panic!("expected the typed output-symbol validation failure, got {error}");
    };
    assert_eq!(error.unresolved.len(), 1);
    let item = &error.unresolved[0];
    assert_eq!(item.origin.line, 3);
    let origin = item
        .origin
        .path
        .as_deref()
        .expect("a deck read from a file names that file");
    assert_eq!(std::fs::canonicalize(origin).unwrap(), deck);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn empty_basis_and_zero_period_count_are_rejected() {
    let (time, values) = full_period_fixture();
    assert!(matches!(
        analyzer(1.0, 0).analyze(&time, &values),
        Err(FourierError::NoHarmonics)
    ));

    let mut config = FourierConfig::new(1.0).with_harmonics(3);
    config.num_periods = 0;
    assert!(matches!(
        FourierAnalysis::new(config).analyze(&time, &values),
        Err(FourierError::NoPeriods)
    ));
}

#[test]
fn unrepresentable_harmonic_capacity_is_rejected_before_waveform_work() {
    assert!(matches!(
        analyzer(1.0, usize::MAX).analyze(&[], &[]),
        Err(FourierError::HarmonicCapacity {
            num_harmonics: usize::MAX
        })
    ));
}

#[test]
fn insufficient_or_nonmonotone_sampling_is_rejected() {
    let analysis = analyzer(1.0, 3);
    assert!(matches!(
        analysis.analyze(&[0.0], &[1.0]),
        Err(FourierError::InsufficientSamples { samples: 1 })
    ));
    assert!(matches!(
        analysis.analyze(&[0.0, 0.5, 0.5], &[1.0, 1.0, 1.0]),
        Err(FourierError::NonIncreasingTime {
            index: 2,
            previous: 0.5,
            current: 0.5
        })
    ));
    assert!(matches!(
        analysis.analyze(&[0.0, 0.75, 0.5], &[1.0, 1.0, 1.0]),
        Err(FourierError::NonIncreasingTime {
            index: 2,
            previous: 0.75,
            current: 0.5
        })
    ));
    assert!(matches!(
        analysis.analyze(&[0.0, 0.25, 0.5], &[1.0, 1.0, 1.0]),
        Err(FourierError::InsufficientDuration { .. })
    ));
}

/// Steps coarser than an eighth of the highest harmonic's period are computed,
/// never refused: every simulator computes them. Four steps of a triangle
/// interpolate to an exact triangle wave, `8/pi^2 sum cos(2 pi k t)/k^2` over
/// odd `k`, and that interpolant is what the default rule integrates (QSPICE,
/// LTspice); a trapezoidal sum of the samples would read 1 for the
/// fundamental. ngspice's grid samples the same triangle 200 times, so it
/// differs only by aliases of order 1/200^2.
#[test]
fn a_coarsely_sampled_window_is_computed_by_each_dialect_s_rule() {
    let time = [0.0, 0.25, 0.5, 0.75, 1.0];
    let values = [1.0, 0.0, -1.0, 0.0, 1.0];
    let fundamental = 8.0 / (PI * PI);

    let exact = analyzer(1.0, 3).analyze(&time, &values).unwrap();
    assert!(exact.dc_component.abs() < 1e-15, "{exact:?}");
    assert!(
        (exact.harmonics[1].magnitude - fundamental).abs() < 1e-14,
        "{exact:?}"
    );
    assert!(exact.harmonics[1].phase.abs() < 1e-10, "{exact:?}");
    assert!(exact.harmonics[2].magnitude < 1e-14, "{exact:?}");
    assert!(
        (exact.harmonics[3].magnitude - fundamental / 9.0).abs() < 1e-14,
        "{exact:?}"
    );
    assert!(
        (exact.thd.unwrap() - 100.0 / 9.0).abs() < 1e-10,
        "{exact:?}"
    );

    let by = |method| {
        FourierAnalysis::new(
            FourierConfig::new(1.0)
                .with_harmonics(3)
                .with_method(method),
        )
        .analyze(&time, &values)
        .unwrap()
    };
    let linear = by(FourierMethod::LinearGrid);
    assert!(
        (linear.harmonics[1].magnitude / fundamental - 1.0).abs() < 1e-4,
        "{linear:?}"
    );
    assert!(by(FourierMethod::SplineGrid).thd.unwrap().is_finite());
}

#[test]
fn resampling_opposite_extremes_preserves_a_representable_triangle_spectrum() {
    // The first ramp crosses the window boundary. The span of the two
    // levels overflows, although the samples and every coefficient fit.
    let time = [0., 0.5, 1.25];
    for method in [
        FourierMethod::LinearGrid,
        FourierMethod::SplineGrid,
        FourierMethod::Interpolant,
    ] {
        let four = FourierAnalysis::new(FourierConfig::new(1.).with_method(method));
        let unit = four.analyze(&time, &[-1., 1., -1.]).unwrap();
        let large = four.analyze(&time, &[-1e308, 1e308, -1e308]).unwrap();
        for (a, b) in unit.harmonics.iter().zip(&large.harmonics) {
            assert!(
                (a.magnitude - b.magnitude / 1e308).abs() < 1e-13,
                "{method:?} {b:?}"
            );
        }
        assert!((unit.thd.unwrap() - large.thd.unwrap()).abs() < 1e-10);
    }
}

#[test]
fn nonfinite_computed_coefficients_are_errors_not_placeholder_results() {
    let (time, _) = full_period_fixture();
    // A full-scale square wave has a fundamental coefficient 4*MAX/pi,
    // which is not representable even though every authored sample is.
    let values: Vec<_> = time
        .iter()
        .map(|sample| {
            if (2.0 * PI * sample).cos() >= 0.0 {
                f64::MAX
            } else {
                -f64::MAX
            }
        })
        .collect();
    assert!(matches!(
        analyzer(1.0, 3).analyze(&time, &values),
        Err(FourierError::NonFiniteCoefficient { .. })
    ));
}

#[test]
fn zero_waveform_retains_a_zero_spectrum_with_undefined_thd() {
    const SAMPLES: usize = 100;
    let time: Vec<_> = (0..=SAMPLES)
        .map(|index| index as f64 / SAMPLES as f64)
        .collect();
    let values = vec![0.0; time.len()];

    let result = analyzer(1.0, 4)
        .analyze(&time, &values)
        .expect("a finite zero waveform has a valid zero spectrum");
    assert_eq!(result.thd, None);
    assert!(result.harmonics.iter().all(|component| {
        component.magnitude == 0.0 && component.frequency.is_finite() && component.phase.is_finite()
    }));
}

#[test]
fn thd_remains_scale_invariant_below_the_old_absolute_cutoff() {
    const FUNDAMENTAL: f64 = 1_000.0;
    const SAMPLES_PER_PERIOD: usize = 1_000;
    const PERIODS: usize = 2;
    let period = 1.0 / FUNDAMENTAL;
    let sample_count = PERIODS * SAMPLES_PER_PERIOD + 1;
    let mut time = Vec::with_capacity(sample_count);
    let mut values = Vec::with_capacity(sample_count);
    for index in 0..sample_count {
        let t = index as f64 * period / SAMPLES_PER_PERIOD as f64;
        let phase = 2.0 * PI * FUNDAMENTAL * t;
        time.push(t);
        values.push(1.0e-20 * phase.cos() + 2.5e-21 * (2.0 * phase).cos());
    }

    let result = analyzer(FUNDAMENTAL, 4)
        .analyze(&time, &values)
        .expect("tiny but finite nonzero harmonics remain analyzable");
    let thd =
        25.0 * interpolant_gain(2, SAMPLES_PER_PERIOD) / interpolant_gain(1, SAMPLES_PER_PERIOD);
    assert_eq!(
        result.thd.map(|value| (value - thd).abs() < 1.0e-9),
        Some(true)
    );
}

#[test]
fn four_table_phase_is_sine_referenced_like_spice() {
    // ngspice 46 `.four 1k` of SIN(0.5 1 1k), SIN(0 1 1k 0 0 90) and
    // (0.5 + sin)^2: fundamental phases 0 and 90 degrees, second harmonic of
    // the square -90 degrees (its -cos(2wt)/2 term).
    const FUNDAMENTAL: f64 = 1_000.0;
    let time = (0..=2_000)
        .map(|index| index as f64 / 2_000.0 / FUNDAMENTAL)
        .collect::<Vec<_>>();
    let phase_of = |values: Vec<f64>, harmonic: usize| {
        let result = analyzer(FUNDAMENTAL, 2).analyze(&time, &values).unwrap();
        result.harmonic(harmonic).unwrap().sine_referenced_phase()
    };
    let wave = |t: f64, degrees: f64| (2.0 * PI * FUNDAMENTAL * t + degrees.to_radians()).sin();

    let sine = phase_of(time.iter().map(|&t| 0.5 + wave(t, 0.0)).collect(), 1);
    assert!(sine.abs() < 1e-9, "SIN fundamental reads {sine}");
    let shifted = phase_of(time.iter().map(|&t| wave(t, 90.0)).collect(), 1);
    assert!(
        (shifted - 90.0).abs() < 1e-9,
        "90-degree SIN reads {shifted}"
    );
    let square = phase_of(
        time.iter().map(|&t| (0.5 + wave(t, 0.0)).powi(2)).collect(),
        2,
    );
    assert!(
        (square + 90.0).abs() < 1e-9,
        "second harmonic reads {square}"
    );
    let dc = analyzer(FUNDAMENTAL, 1)
        .analyze(&time, &vec![1.0; time.len()])
        .unwrap();
    assert_eq!(dc.harmonic(0).unwrap().sine_referenced_phase(), 0.0);
}

#[test]
fn known_dc_fundamental_and_second_harmonic_oracle_remains_accurate() {
    const FUNDAMENTAL: f64 = 1_000.0;
    const SAMPLES_PER_PERIOD: usize = 1_000;
    const PERIODS: usize = 2;
    let period = 1.0 / FUNDAMENTAL;
    let sample_count = PERIODS * SAMPLES_PER_PERIOD + 1;
    let mut time = Vec::with_capacity(sample_count);
    let mut values = Vec::with_capacity(sample_count);
    for index in 0..sample_count {
        let t = index as f64 * period / SAMPLES_PER_PERIOD as f64;
        let phase = 2.0 * PI * FUNDAMENTAL * t;
        time.push(t);
        values.push(
            1.25 + 2.0 * (phase + 30_f64.to_radians()).cos()
                + 0.5 * (2.0 * phase - 45_f64.to_radians()).cos(),
        );
    }

    let result: FourierResult = analyzer(FUNDAMENTAL, 4)
        .analyze(&time, &values)
        .expect("finite known-harmonic waveform has a Fourier decomposition");
    let fundamental = result
        .fundamental()
        .expect("fundamental component retained");
    let second = result.harmonic(2).expect("second harmonic retained");

    let (first_gain, second_gain) = (
        interpolant_gain(1, SAMPLES_PER_PERIOD),
        interpolant_gain(2, SAMPLES_PER_PERIOD),
    );
    assert!((result.dc_component - 1.25).abs() < 1.0e-10);
    assert!((fundamental.magnitude - 2.0 * first_gain).abs() < 1.0e-10);
    assert!((fundamental.phase - 30.0).abs() < 1.0e-9);
    assert!((second.magnitude - 0.5 * second_gain).abs() < 1.0e-10);
    assert!((second.phase + 45.0).abs() < 1.0e-9);
    assert_eq!(
        result
            .thd
            .map(|thd| (thd - 25.0 * second_gain / first_gain).abs() < 1.0e-9),
        Some(true)
    );
    assert!(result.harmonics.iter().all(|component| {
        component.frequency.is_finite()
            && component.magnitude.is_finite()
            && component.phase.is_finite()
    }));
}

//=============================================================================
// The window the card names
//=============================================================================

/// A configuration integrating `periods` whole fundamental periods.
fn windowed(fundamental: f64, harmonics: usize, periods: usize) -> FourierConfig {
    let mut config = FourierConfig::new(fundamental).with_harmonics(harmonics);
    config.num_periods = periods;
    config
}

/// Oracle 1. A waveform built from a constant, a fundamental sine and a third
/// harmonic cosine decomposes back into exactly those terms, and the answer
/// does not depend on how many whole periods of it are integrated.
///
/// Tolerance 1e-12 on the magnitudes: on a uniform grid of 256 points per
/// period the samples' piecewise-linear interpolant carries every harmonic
/// below 128 scaled by exactly `sinc^2(pi k / 256)` and no other, so what is
/// asserted here is accumulated floating-point error and nothing else. Phases are asserted to 1e-10 degrees because a coefficient
/// error of `e` shows up in the angle as `e/|c| * 180/pi`, two orders larger;
/// a wrong phase reference would be off by 90 degrees or more.
#[test]
fn a_sine_with_a_third_harmonic_has_the_coefficients_it_was_built_from() {
    const FUNDAMENTAL: f64 = 1.0;
    const PER_PERIOD: usize = 256;
    const RECORD_PERIODS: usize = 8;
    const OFFSET: f64 = 0.75;
    const AMPLITUDE: f64 = 2.0;
    const PHASE: f64 = 0.3;
    const THIRD: f64 = 0.5;

    let samples = RECORD_PERIODS * PER_PERIOD;
    let time = (0..=samples)
        .map(|index| index as f64 / PER_PERIOD as f64)
        .collect::<Vec<_>>();
    let values = time
        .iter()
        .map(|&t| {
            OFFSET
                + AMPLITUDE * (2.0 * PI * FUNDAMENTAL * t + PHASE).sin()
                + THIRD * (2.0 * PI * 3.0 * FUNDAMENTAL * t).cos()
        })
        .collect::<Vec<_>>();

    // The record ends a whole number of periods after it starts, so every
    // window below begins on a period boundary and shares one cosine
    // reference: a sine of phase `PHASE` is a cosine of `PHASE - pi/2`.
    let expected_fundamental_phase = (PHASE - std::f64::consts::FRAC_PI_2).to_degrees();
    let amplitude = AMPLITUDE * interpolant_gain(1, PER_PERIOD);
    let third_amplitude = THIRD * interpolant_gain(3, PER_PERIOD);
    for periods in [1, 4] {
        let result = FourierAnalysis::new(windowed(FUNDAMENTAL, 5, periods))
            .analyze(&time, &values)
            .unwrap_or_else(|error| panic!("{periods} period(s) must decompose: {error}"));
        assert!(
            (result.dc_component - OFFSET).abs() < 1e-12,
            "{periods}: DC {} != {OFFSET}",
            result.dc_component
        );
        let first = result.harmonic(1).expect("fundamental");
        assert!(
            (first.magnitude - amplitude).abs() < 1e-12,
            "{periods}: |c1| {} != {amplitude}",
            first.magnitude
        );
        assert!(
            (first.phase - expected_fundamental_phase).abs() < 1e-10,
            "{periods}: arg c1 {} != {expected_fundamental_phase}",
            first.phase
        );
        let third = result.harmonic(3).expect("third harmonic");
        assert!(
            (third.magnitude - third_amplitude).abs() < 1e-12,
            "{periods}: |c3| {} != {third_amplitude}",
            third.magnitude
        );
        assert!(
            third.phase.abs() < 1e-10,
            "{periods}: arg c3 {}",
            third.phase
        );
        for absent in [2, 4, 5] {
            let component = result.harmonic(absent).expect("requested harmonic");
            assert!(
                component.magnitude < 1e-12,
                "{periods}: harmonic {absent} is not in the waveform, got {}",
                component.magnitude
            );
        }
        let thd = result.thd.expect("a non-zero fundamental defines THD");
        assert!(
            (thd - 100.0 * third_amplitude / amplitude).abs() < 1e-10,
            "{periods}: THD {thd}"
        );
    }
}

/// Oracle 2. A half-wave rectified sine of amplitude `A` has the series
/// `A/pi + (A/2) sin(wt) - (2A/pi) sum_m cos(2 m wt)/(4 m^2 - 1)`: every odd
/// harmonic above the fundamental is absent, and THD follows from those terms.
///
/// Tolerance 1e-7: the samples' piecewise-linear interpolant scales harmonic
/// `k` by about `1 - (pi k / N)^2 / 3` and folds in only harmonics above `N`,
/// which at 16384 samples per period leaves every coefficient within 2e-8 of
/// the series. Every term asserted below differs from its neighbours by more
/// than 1e-2.
#[test]
fn a_half_wave_rectified_sine_has_its_closed_form_series() {
    const FUNDAMENTAL: f64 = 1.0;
    const PER_PERIOD: usize = 16_384;
    const AMPLITUDE: f64 = 1.5;
    const HARMONICS: usize = 9;
    const TOLERANCE: f64 = 1e-7;

    let samples = 2 * PER_PERIOD;
    let time = (0..=samples)
        .map(|index| index as f64 / PER_PERIOD as f64)
        .collect::<Vec<_>>();
    let values = time
        .iter()
        .map(|&t| AMPLITUDE * (2.0 * PI * FUNDAMENTAL * t).sin().max(0.0))
        .collect::<Vec<_>>();

    let result = FourierAnalysis::new(windowed(FUNDAMENTAL, HARMONICS, 1))
        .analyze(&time, &values)
        .expect("a rectified sine has a Fourier series");

    let closed_form = |n: usize| -> f64 {
        match n {
            0 => AMPLITUDE / PI,
            1 => AMPLITUDE / 2.0,
            even if even.is_multiple_of(2) => {
                let m = (even / 2) as f64;
                2.0 * AMPLITUDE / (PI * (4.0 * m * m - 1.0))
            }
            _ => 0.0,
        }
    };

    assert!(
        (result.dc_component - closed_form(0)).abs() < TOLERANCE,
        "DC {} != A/pi {}",
        result.dc_component,
        closed_form(0)
    );
    for n in 1..=HARMONICS {
        let component = result.harmonic(n).expect("requested harmonic");
        assert!(
            (component.magnitude - closed_form(n)).abs() < TOLERANCE,
            "harmonic {n}: {} != {}",
            component.magnitude,
            closed_form(n)
        );
    }
    // The window starts on a zero crossing of the generating sine, so the
    // fundamental is a pure sine and every even term is a negated cosine.
    let fundamental_phase = result.harmonic(1).expect("fundamental").phase;
    assert!(
        (fundamental_phase + 90.0).abs() < 1e-5,
        "arg c1 {fundamental_phase}"
    );
    for m in 1..=4 {
        let phase = result.harmonic(2 * m).expect("even harmonic").phase;
        assert!(
            (phase.abs() - 180.0).abs() < 1e-5,
            "arg c{} = {phase}",
            2 * m
        );
    }

    let harmonic_norm = (2..=HARMONICS)
        .map(|n| closed_form(n) * closed_form(n))
        .sum::<f64>()
        .sqrt();
    let expected_thd = 100.0 * harmonic_norm / closed_form(1);
    let thd = result.thd.expect("THD is defined");
    assert!(
        (thd - expected_thd).abs() < 1e-5,
        "THD {thd} != {expected_thd}"
    );
}

/// Oracle 3. `exp(-t/tau)` has mean
/// `tau (exp(-t0/tau) - exp(-t1/tau)) / (t1 - t0)` over `[t0, t1]`, so the DC
/// term alone says which interval was integrated. Three windows over one
/// record: two ending where the card says, one ending at the record.
///
/// Tolerance 1e-8: the composite trapezoid on a smooth exponential errs by
/// `(h^2/12)(f'(t0) - f'(t1))/(t1 - t0)`, about 1.6e-10 here, while the three
/// windows are 0.027 apart.
#[test]
fn the_window_ends_where_the_card_says() {
    const TAU: f64 = 1e-3;
    const FUNDAMENTAL: f64 = 1_000.0;
    const STEP: f64 = 2.5e-7;
    const SAMPLES: usize = 20_000;

    let time = (0..=SAMPLES)
        .map(|index| index as f64 * STEP)
        .collect::<Vec<_>>();
    let values = time.iter().map(|&t| (-t / TAU).exp()).collect::<Vec<_>>();
    let mean =
        |start: f64, stop: f64| TAU * ((-start / TAU).exp() - (-stop / TAU).exp()) / (stop - start);

    for (stop, periods, start) in [
        (Some(4e-3), 1, 3e-3),
        (Some(4e-3), 2, 2e-3),
        (None, 1, 4e-3),
    ] {
        let mut config = windowed(FUNDAMENTAL, 4, periods);
        config.window_stop = stop;
        let end = stop.unwrap_or(SAMPLES as f64 * STEP);
        let result = FourierAnalysis::new(config)
            .analyze(&time, &values)
            .unwrap_or_else(|error| panic!("{stop:?}/{periods}: {error}"));
        let expected = mean(start, end);
        assert!(
            (result.dc_component - expected).abs() < 1e-8,
            "{stop:?}/{periods}: DC {} != {expected}",
            result.dc_component
        );
    }
}

/// Oracle 4. `x = t` has mean `(t0 + t1)/2` over any interval, and the
/// trapezoidal rule is exact for it on any partition. With both window edges
/// falling strictly between samples of a non-uniform grid, that mean is the
/// witness that neither edge was snapped to a neighbouring sample: snapping
/// either would move the answer by about a sample spacing, 1e-2 relative,
/// while the assertion below holds to 1e-12.
#[test]
fn both_window_edges_are_interpolated_between_samples() {
    const FUNDAMENTAL: f64 = 16.0;
    const PERIODS: usize = 3;
    const STOP: f64 = 0.5013;

    let mut time = vec![0.0_f64];
    let mut coarse = false;
    while *time.last().expect("seeded") < 0.6 {
        let next = time.last().expect("seeded") + if coarse { 0.005 } else { 0.002 };
        coarse = !coarse;
        time.push(next);
    }
    let values = time.clone();

    let start = STOP - PERIODS as f64 / FUNDAMENTAL;
    for edge in [start, STOP] {
        let above = time.partition_point(|&sample| sample < edge);
        assert!(
            above > 0 && above < time.len() && time[above] > edge && time[above - 1] < edge,
            "{edge} must fall strictly between two samples, not on one"
        );
    }

    let mut config = windowed(FUNDAMENTAL, 1, PERIODS);
    config.window_stop = Some(STOP);
    let result = FourierAnalysis::new(config)
        .analyze(&time, &values)
        .expect("a ramp over an interpolated window has a mean");
    let expected = 0.5 * (start + STOP);
    assert!(
        (result.dc_component - expected).abs() < 1e-12,
        "DC {} != (t0 + t1)/2 = {expected}",
        result.dc_component
    );
}

/// One period of a 1 kHz sine sampled at 1 us, long enough for four.
fn four_millisecond_sine() -> (Vec<f64>, Vec<f64>) {
    let time = (0..=4_000)
        .map(|index| index as f64 * 1e-6)
        .collect::<Vec<_>>();
    let values = time
        .iter()
        .map(|&t| (2.0 * PI * 1_000.0 * t).sin())
        .collect::<Vec<_>>();
    (time, values)
}

/// Oracle 5a. A window that reaches back past the authored earliest start is
/// refused, naming both times, rather than quietly shortened: shortening it
/// would integrate a fraction of a period and bias every coefficient.
#[test]
fn a_window_that_starts_before_from_is_refused_by_name() {
    let (time, values) = four_millisecond_sine();

    let mut config = windowed(1_000.0, 4, 3);
    config.window_stop = Some(4e-3);
    config.earliest_start = Some(2e-3);
    let error = FourierAnalysis::new(config)
        .analyze(&time, &values)
        .expect_err("a window reaching back past FROM must fail closed");
    let rendered = error.to_string();
    assert!(
        matches!(
            error,
            FourierError::WindowStartsBeforeEarliestStart { start, earliest }
                if (start - 1e-3).abs() < 1e-12 && (earliest - 2e-3).abs() < 1e-12
        ),
        "{rendered}"
    );
    assert!(
        rendered.contains("before FROM = 0.002 s")
            && rendered.contains("lower PERIODS or FROM, or raise TO"),
        "{rendered}"
    );

    // The same guard with a window that clears it runs.
    let mut config = windowed(1_000.0, 4, 2);
    config.window_stop = Some(4e-3);
    config.earliest_start = Some(2e-3);
    FourierAnalysis::new(config)
        .analyze(&time, &values)
        .expect("a window that starts exactly at FROM is admissible");
}

#[test]
fn the_from_guard_is_measured_against_the_requested_duration() {
    let mut config = windowed(1., 2, 1);
    config.earliest_start = Some(0.005);
    config.window_stop = Some(1.005);
    FourierAnalysis::new(config)
        .analyze(&[0., 0.25, 0.75, 1.25], &[0., 1., -1., 0.])
        .expect("one full period, despite rounding in TO minus the period");

    let base = 2_f64.powi(40);
    let mut config = windowed(1., 2, 1);
    config.earliest_start = Some(base + 1. / 128.);
    assert!(matches!(
        FourierAnalysis::new(config).analyze(
            &[base, base + 0.25, base + 0.75, base + 1.],
            &[0., 1., -1., 0.]
        ),
        Err(FourierError::WindowStartsBeforeEarliestStart { .. })
    ));
}

/// Oracle 5b. A window end the run never reached is refused, naming the record
/// it would have had to lie inside, rather than silently becoming the last
/// accepted time and reporting a different spectrum.
#[test]
fn a_window_end_outside_the_record_is_refused_by_name() {
    let (time, values) = four_millisecond_sine();

    for stop in [5e-3, f64::NAN, 0.0] {
        let mut config = windowed(1_000.0, 4, 1);
        config.window_stop = Some(stop);
        let error = FourierAnalysis::new(config)
            .analyze(&time, &values)
            .expect_err("a window end outside the record must fail closed");
        assert!(
            matches!(error, FourierError::WindowStopOutsideRecord { .. }),
            "{stop}: {error}"
        );
        assert!(
            error.to_string().contains("no later than the last at"),
            "{stop}: {error}"
        );
    }

    // An end one rounding step past the record's own last time is that time: a
    // deck writing `TO=4m` beside `.TRAN ... 4m` asks for the record it got.
    let last = time[time.len() - 1];
    let mut config = windowed(1_000.0, 4, 1);
    config.window_stop = Some(last + last * f64::EPSILON);
    FourierAnalysis::new(config)
        .analyze(&time, &values)
        .expect("TO at the record's own end is the record's end");
}

#[test]
fn a_fourier_record_requires_aligned_chunks_even_outside_the_window() {
    let analysis = analyzer(1., 1);
    for (time, values) in [(&[0.][..], &[][..]), (&[][..], &[0.][..])] {
        let mut record = FourierRecord::new();
        record.push(time, values);
        record.push(&[0., 0.5, 1.], &[0., 1., 0.]);
        record.push(values, time);
        assert!(matches!(
            analysis.record_window(&record),
            Err(FourierError::LengthMismatch { time_points, values: count })
                if time_points == time.len() && count == values.len()
        ));
    }
}

/// What the whole-record and record-plus-window paths give for one waveform: the window rows run
/// from the last sample before the record's window through the first one after it, and the
/// record is gathered over the samples in uneven spans, as a store's chunks give them.
fn whole_and_windowed(
    config: &FourierConfig,
    result: &rspice_core::engine::TransientResult,
    values: &[f64],
) -> (
    Result<FourierResult, FourierError>,
    Result<FourierResult, FourierError>,
) {
    let analysis = FourierAnalysis::new(config.clone());
    let whole =
        analysis.analyze_transient_output_with_abort(None, result, "v(out)", values, &NoAbort);
    let mut record = FourierRecord::new();
    let mut first = 0;
    for span in [1, 7, 300].into_iter().cycle() {
        let end = (first + span).min(values.len());
        record.push(&result.time[first..end], &values[first..end]);
        first = end;
        if first == values.len() {
            break;
        }
    }
    let rows = match analysis.record_window(&record) {
        Ok((start, stop)) => {
            let low = result
                .time
                .partition_point(|&t| t < start)
                .saturating_sub(1);
            let high = result
                .time
                .partition_point(|&t| t <= stop)
                .min(result.time.len() - 1);
            low..high + 1
        }
        Err(_) => 0..result.time.len().min(2),
    };
    let mut window = result.clone();
    window.time = result.time[rows.clone()].to_vec();
    for column in &mut window.voltages {
        *column = column[rows.clone()].to_vec();
    }
    let windowed =
        analysis.analyze_transient_record_with_abort(&record, &window, &values[rows], &NoAbort);
    (whole, windowed)
}

/// All 65 knots survive the shift by one second exactly. The 200
/// resampled ordinates can be finer than one tick of that clock.
#[test]
fn shifting_the_record_does_not_move_the_fourier_grid_or_change_thd() {
    let values: Vec<_> = (0..=64)
        .map(|i| {
            let phase = PI * i as f64 / 32.;
            phase.sin() + 0.1 * (3. * phase).sin()
        })
        .collect();
    for period in [2_f64.powi(-40), 2_f64.powi(-46)] {
        for method in [FourierMethod::LinearGrid, FourierMethod::SplineGrid] {
            let analysis =
                FourierAnalysis::new(FourierConfig::new(1. / period).with_method(method));
            let at = |origin: f64, with_impulse: bool| {
                let time: Vec<_> = (0..=64).map(|i| origin + period * i as f64 / 64.).collect();
                if !with_impulse {
                    return analysis.analyze(&time, &values).unwrap();
                }
                let trace = rspice_core::VoltageImpulseTrace {
                    node_name: "n".into(),
                    complete: true,
                    points: vec![rspice_core::VoltageImpulsePoint {
                        time: origin + period / 4.,
                        volt_seconds: 0.1 * period,
                    }],
                    derivatives: vec![],
                };
                analysis
                    .analyze_impulses_with_abort(
                        &time,
                        &values,
                        &[(rspice_core::ImpulseTraceRef::Voltage(&trace), 1.)],
                        &NoAbort,
                    )
                    .unwrap()
            };
            let reference = at(0., false);
            assert!((reference.thd.unwrap() - 10.).abs() < 0.1);
            assert_eq!(at(1., false), reference, "{method:?} period {period:e}");
            // The physical window opens a quarter turn into an absolute cycle.
            let shifted = at(1. + period / 4., true);
            assert!((shifted.dc_component - 0.1).abs() < 1e-12);
            assert_eq!(shifted, at(0., true));
        }
    }
}

/// A store holds a run in chunks and `.FOUR` reads it in two passes: one over every row gathers
/// what the transform reads of the whole record (its first and last time and whether every
/// sample is finite and increasing), and the rows around the window follow. The spectrum, and
/// the refusal when there is none, are the ones the whole record gives, refusals in the same
/// order: the window's before the samples'.
#[test]
fn a_record_and_the_rows_around_its_window_give_the_whole_record_s_spectrum() {
    let netlist = Netlist::parse(
        "rc\nv1 in 0 sin(0 1 1k)\nr1 in out 1k\nc1 out 0 100n\n.tran 10u 5m\n.end\n",
    )
    .expect("the deck parses");
    let result = rspice_core::Engine::default()
        .run_tran(&netlist, 5e-3, 1e-5)
        .expect("the RC runs");
    let out = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("v(out)");
    let values = result.voltages[out].clone();
    let last = *result.time.last().expect("rows");

    let mut record = FourierRecord::new();
    record.push(&result.time, &values);
    let mut short = result.clone();
    let analysis = analyzer(1_000., 3);
    short.time.pop();
    assert!(matches!(
        analysis.analyze_transient_record_with_abort(
            &record,
            &short,
            &values[..short.time.len()],
            &NoAbort
        ),
        Err(FourierError::InsufficientDuration { .. })
    ));
    short.time.push(f64::NAN);
    assert!(matches!(
        analysis.analyze_transient_record_with_abort(&record, &short, &values, &NoAbort),
        Err(FourierError::NonFiniteTime { .. })
    ));

    let mut configs = Vec::new();
    for method in [
        FourierMethod::Interpolant,
        FourierMethod::LinearGrid,
        FourierMethod::SplineGrid,
    ] {
        configs.push(windowed(1_000.0, 9, 2).with_method(method));
        let mut ending = windowed(1_000.0, 5, 1).with_method(method);
        ending.window_stop = Some(3.3e-3);
        configs.push(ending);
    }
    for config in &configs {
        let (whole, windowed) = whole_and_windowed(config, &result, &values);
        let whole = whole.expect("the whole record has a spectrum");
        assert_eq!(windowed.as_ref(), Ok(&whole), "{config:?}");
    }

    // Refusals: a window past the record's end, before a non-finite sample; a non-finite
    // sample; a record shorter than the window; a time that does not increase.
    let mut past_end = windowed(1_000.0, 5, 1);
    past_end.window_stop = Some(2.0 * last);
    let mut nan = values.clone();
    nan[17] = f64::NAN;
    let long = windowed(1_000.0, 5, 50);
    let mut stalled = result.clone();
    stalled.time[40] = stalled.time[39];
    for (config, result, values, expected) in [
        (&past_end, &result, &nan, "WindowStopOutsideRecord"),
        (&configs[0], &result, &nan, "NonFiniteValue"),
        (&long, &result, &values, "InsufficientDuration"),
        (&configs[0], &stalled, &values, "NonIncreasingTime"),
    ] {
        let (whole, windowed) = whole_and_windowed(config, result, values);
        let whole = whole.expect_err("the whole record is refused");
        assert!(format!("{whole:?}").starts_with(expected), "{whole:?}");
        // By its rendering: a NaN sample's refusal carries the NaN, which equals nothing.
        let windowed = windowed.expect_err("the windowed record is refused");
        assert_eq!(format!("{windowed:?}"), format!("{whole:?}"));
    }
}
