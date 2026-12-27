//! Focused regression tests for descriptor pole-zero semantics.
//!
//! These tests deliberately use the public dense analyzer so failures identify
//! pole-zero math/result-contract regressions without involving netlist parsing,
//! device stamping, or the sparse engine path.

use rspice_core::analysis::{
    PoleZeroAnalysisError, PoleZeroAnalyzer, PoleZeroConfig, PoleZeroResult, PzMatrix,
    RootSetEvidence, SpectrumCertificate, StabilityVerdict,
};
use rspice_core::{Complex64, Engine, Netlist, SimulationConfig};

fn poles_only(input: usize, output: usize) -> PoleZeroConfig {
    let mut config = PoleZeroConfig::poles_and_zeros(input, output);
    config.compute_zeros = false;
    config
}

fn assert_root_present(actual: &[Complex64], expected: Complex64, relative_tolerance: f64) {
    let found = actual.iter().any(|root| {
        let scale = root.norm().max(expected.norm()).max(1.0);
        (root.re - expected.re).abs() <= relative_tolerance * scale
            && (root.im - expected.im).abs() <= relative_tolerance * scale
    });
    assert!(
        found,
        "missing expected root {expected}; actual roots: {actual:#?}"
    );
}

#[test]
fn default_pole_zero_extraction_retains_qualified_fast_device_modes() {
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![1.0]]),
        PzMatrix::from_dense(vec![vec![1e-17]]),
    );
    let mut config = poles_only(0, 0);
    let result = analyzer.analyze(&config).unwrap();
    assert_eq!(result.poles.len(), 1);
    assert_root_present(&result.poles, Complex64::new(-1e17, 0.0), 1e-12);
    config.max_pole_freq = 1e15;
    assert!(matches!(
        analyzer.analyze(&config),
        Err(PoleZeroAnalysisError::FrequencyLimitExceeded { .. })
    ));
}

#[test]
fn voltage_port_dc_gain_uses_the_selected_source_equation() {
    for source_orientation in [None, Some(1.0), Some(-1.0)] {
        let mut g = vec![vec![1e-3, -1e-3], vec![-1e-3, 2e-3]];
        let mut c = vec![vec![0.0, 0.0], vec![0.0, 1e-6]];
        let mut config = PoleZeroConfig::poles_and_zeros(0, 1);
        config.input_is_current = false;
        if let Some(sign) = source_orientation {
            g[0].push(sign);
            g[1].push(0.0);
            g.push(vec![sign, 0.0, 0.0]);
            for row in &mut c {
                row.push(0.0);
            }
            c.push(vec![0.0; 3]);
            config.input_voltage_branch = Some(2);
            config.input_voltage_gain = sign;
        }
        let result = PoleZeroAnalyzer::new(PzMatrix::from_dense(g), PzMatrix::from_dense(c))
            .analyze(&config)
            .unwrap();
        let gain = result.dc_gain.expect("finite divider gain");
        assert!((gain - 0.5).abs() < 1e-12, "{source_orientation:?}: {gain}");
    }
}

#[test]
fn feedforward_gains_do_not_mix_separate_resonances() {
    let mut g = PzMatrix::zeros(6, 6);
    let frequencies = [1.0, 2_f64.powi(-60), 2_f64.powi(-120)];
    for (stage, w) in frequencies.into_iter().enumerate() {
        let i = 2 * stage;
        g.set(i, i + 1, -w);
        g.set(i + 1, i, w);
        if i > 0 {
            g.set(i + 1, i - 1, -1e12 * w);
        }
    }
    let result = PoleZeroAnalyzer::new(g, PzMatrix::identity(6))
        .pole_spectrum()
        .unwrap();
    assert_eq!(result.poles.len(), 6);
    for w in frequencies {
        for sign in [-1., 1.] {
            let pole = Complex64::new(0., sign * w);
            assert!(result.poles.iter().any(|p| (*p - pole).norm() < w * 1e-12));
        }
    }
}

#[test]
fn coupled_modes_resolve_the_middle_of_a_wide_spectrum() {
    // Three coupled RC nodes with conductance matrix tridiag(-1,2,-1)
    // and inverse capacitances 1, d, d². Eliminating each faster node
    // gives the successive conductances 2, 3/2, 4/3 to relative O(d).
    let d = 2_f64.powi(-60);
    let g = PzMatrix::from_dense(vec![
        vec![2., -1., 0.],
        vec![-1., 2., -1.],
        vec![0., -1., 2.],
    ]);
    let mut c = PzMatrix::identity(3);
    c.set(1, 1, 1. / d);
    c.set(2, 2, 1. / (d * d));
    let result = PoleZeroAnalyzer::new(g, c).pole_spectrum().unwrap();
    assert_eq!(result.poles.len(), 3);
    for (pole, expected) in result.poles.iter().zip([-4. * d * d / 3., -1.5 * d, -2.]) {
        assert!(
            (*pole / expected - 1.).norm() < 1e-9,
            "{pole} vs {expected}"
        );
    }
}

#[test]
fn an_integrator_does_not_hide_a_slow_unstable_mode() {
    // A three-node floating chain has a common mode at zero. With
    // either sign of conductance the remaining rates approach 2d and 1.
    let d = 2_f64.powi(-64);
    for sign in [1., -1.] {
        let g = PzMatrix::from_dense(vec![
            vec![sign, -sign, 0.],
            vec![-sign, 2. * sign, -sign],
            vec![0., -sign, sign],
        ]);
        let mut c = PzMatrix::identity(3);
        c.set(1, 1, 1. / d);
        c.set(2, 2, 1. / d);
        let result = PoleZeroAnalyzer::new(g, c).pole_spectrum().unwrap();
        assert_eq!(result.poles.len(), 3);
        assert_eq!(result.poles[0], Complex64::ZERO);
        assert!((result.poles[1] / (-2. * sign * d) - 1.).norm() < 1e-12);
        assert!((result.poles[2] / -sign - 1.).norm() < 1e-12);
    }
}

#[test]
fn buffered_sections_keep_exact_multiple_zeros_and_nearby_distinct_zeros() {
    // A low-pass 1/(s+1), followed by three (s+z)/(s+1) sections.
    // Each state contributes to the input of all subsequent sections.
    for (z, shift) in [(0., 0.), (1.5, 0.), (1.5, 2_f64.powi(-38))] {
        let mut g = PzMatrix::identity(6);
        let mut c = PzMatrix::zeros(6, 6);
        g.set(0, 4, -1.);
        for i in 0..4 {
            c.set(i, i, 1.);
            g.set(5, i, -1.);
            let zero = if i == 3 { z + shift } else { z };
            for j in 0..i {
                g.set(i, j, 1. - zero);
            }
        }
        let mut config = PoleZeroConfig::poles_and_zeros(4, 5);
        config.input_is_current = true;
        let result = PoleZeroAnalyzer::new(g, c).analyze(&config).unwrap();
        assert_eq!(result.poles, [Complex64::new(-1., 0.); 4]);
        assert_eq!(result.zeros.len(), 3);
        assert_eq!(result.zeros[0], Complex64::new(-z, 0.));
        assert_eq!(result.zeros[1], Complex64::new(-z, 0.));
        assert_eq!(result.zeros[2], Complex64::new(-(z + shift), 0.));
        assert!((result.dc_gain.unwrap() - z * z * (z + shift)).abs() < 1e-13);
    }
}

#[test]
fn repeated_modes_are_resolved_within_each_connected_section() {
    // det(sI+G) = (s+1)^3 (s²+4) (s+5). The one-way coupling is
    // deliberately large enough to obscure the roots in a dense solve.
    let mut g = PzMatrix::zeros(6, 6);
    g.set(0, 1, -1.);
    g.set(1, 2, -1.);
    for (j, x) in [1., 3., 3.].into_iter().enumerate() {
        g.set(2, j, x);
    }
    g.set(3, 2, 1e20);
    g.set(3, 4, -2.);
    g.set(4, 3, 2.);
    g.set(5, 5, 5.);
    let result = PoleZeroAnalyzer::new(g, PzMatrix::identity(6))
        .pole_spectrum()
        .unwrap();
    assert_eq!(result.poles.len(), 6);
    assert_eq!(result.poles[..3], [Complex64::new(-1., 0.); 3]);
    for expected in [
        Complex64::new(0., 2.),
        Complex64::new(0., -2.),
        Complex64::new(-5., 0.),
    ] {
        assert!(result.poles.contains(&expected));
    }
}

#[test]
fn subnormal_direct_path_can_have_representable_finite_zeros() {
    // H(s) = 2^-1074 + 1/(s+1)^3. 1/d overflows, but each zero fits.
    let mut g = PzMatrix::identity(5);
    let mut c = PzMatrix::zeros(5, 5);
    for (i, source) in [3, 0, 1].into_iter().enumerate() {
        g.set(i, source, -1.0);
        c.set(i, i, 1.0);
    }
    g.set(4, 2, -1.0);
    g.set(4, 3, -f64::from_bits(1));
    let mut config = PoleZeroConfig::poles_and_zeros(3, 4);
    config.input_is_current = true;
    let result = PoleZeroAnalyzer::new(g, c).analyze(&config).unwrap();
    assert_eq!(result.zeros.len(), 3);
    let radius = 2_f64.powi(358);
    let pair = Complex64::new(0.5 * radius - 1.0, 0.75_f64.sqrt() * radius);
    for zero in [Complex64::new(-1.0 - radius, 0.0), pair, pair.conj()] {
        assert_root_present(&result.zeros, zero, 1e-12);
    }
}

fn companion_poles(coefficients: &[f64]) -> Vec<Complex64> {
    // Coefficients of a monic polynomial starting at the constant term.
    let n = coefficients.len();
    let mut g = PzMatrix::zeros(n, n);
    for (j, &coefficient) in coefficients.iter().enumerate() {
        g.set(n - 1, j, coefficient);
        if j != 0 {
            g.set(j - 1, j, -1.0);
        }
    }
    PoleZeroAnalyzer::new(g, PzMatrix::identity(n))
        .pole_spectrum()
        .unwrap()
        .poles
}

#[test]
fn three_repeated_poles_in_one_block_keep_their_multiplicities() {
    // [(s+1)(s+2)(s+3)]². The square-free factor is itself cubic.
    let roots = companion_poles(&[36., 132., 193., 144., 58., 12.]);
    assert_eq!(roots.len(), 6);
    for (i, pair) in roots.chunks_exact(2).enumerate() {
        assert_eq!(pair[0], pair[1]);
        assert_root_present(pair, Complex64::new(-((i + 1) as f64), 0.0), 1e-12);
    }
}

#[test]
fn near_double_poles_retain_the_sign_of_the_discriminant() {
    // [(s+1)² ± d²](s+2), with every coefficient exactly representable.
    let d = 2_f64.powi(-24);
    for (offset, shift) in [
        (-d * d, Complex64::new(d, 0.0)),
        (d * d, Complex64::new(0.0, d)),
    ] {
        let roots = companion_poles(&[2.0 + 2.0 * offset, 5.0 + offset, 4.0]);
        assert_eq!(roots.len(), 3);
        assert_root_present(&roots, Complex64::new(-2.0, 0.0), 1e-12);
        assert_root_present(&roots, shift - 1.0, 1e-14);
        assert_root_present(&roots, -shift - 1.0, 1e-14);
    }
}

#[test]
fn rounded_state_entries_do_not_split_cascaded_critical_sections() {
    // Each 2x2 block has det(G+sC) = (2+5s)^2. Rounding the
    // individual entries of C^-1 G first invents a complex pair.
    let mut g = PzMatrix::zeros(4, 4);
    let mut c = PzMatrix::zeros(4, 4);
    for i in [0, 2] {
        g.set(i, i, 1.0);
        g.set(i, i + 1, -1.0);
        g.set(i + 1, i, 1.0);
        g.set(i + 1, i + 1, 3.0);
        c.set(i, i, 5.0);
        c.set(i + 1, i + 1, 5.0);
    }
    g.set(2, 1, 4.0);
    let spectrum = PoleZeroAnalyzer::new(g, c).pole_spectrum().unwrap();
    assert_eq!(spectrum.poles, [Complex64::new(-0.4, 0.0); 4]);
}

#[test]
fn a_zero_only_request_does_not_have_to_represent_an_unrequested_pole() {
    let mut c = PzMatrix::zeros(3, 3);
    c.set(0, 0, f64::from_bits(1));
    let analyzer = PoleZeroAnalyzer::new(PzMatrix::identity(3), c);
    let mut config = PoleZeroConfig::poles_and_zeros(0, 0);
    config.compute_poles = false;
    let result = analyzer.analyze(&config).unwrap();
    assert!(result.zeros.is_empty());
    assert_eq!(result.dc_gain, Some(1.0));
    assert_eq!(result.hf_gain, Some(0.0));
    config.compute_poles = true;
    assert!(analyzer.analyze(&config).is_err());
}

#[test]
fn coupled_descriptor_preserves_complex_conjugate_poles() {
    // det(G + sC) = (s + 1)^2 + 4, hence s = -1 +/- j2.
    // A diagonal -Gii/Cii approximation would incorrectly return two copies
    // of -1 and therefore fail this regression.
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![1.0, -2.0], vec![2.0, 1.0]]),
        PzMatrix::identity(2),
    );

    let result = analyzer
        .analyze(&poles_only(0, 1))
        .expect("coupled descriptor is regular");

    assert_eq!(result.poles.len(), 2, "{:#?}", result.poles);
    assert_root_present(&result.poles, Complex64::new(-1.0, 2.0), 1.0e-10);
    assert_root_present(&result.poles, Complex64::new(-1.0, -2.0), 1.0e-10);
}

#[test]
fn genuine_low_frequency_complex_poles_are_not_rounded_to_real() {
    let imaginary_part = 1.0e-13;
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![1.0, -imaginary_part], vec![imaginary_part, 1.0]]),
        PzMatrix::identity(2),
    );

    let result = analyzer
        .analyze(&poles_only(0, 1))
        .expect("the near-real conjugate pair is a regular spectrum");

    assert_root_present(&result.poles, Complex64::new(-1.0, imaginary_part), 1.0e-15);
    assert_root_present(
        &result.poles,
        Complex64::new(-1.0, -imaginary_part),
        1.0e-15,
    );
}

#[test]
fn regular_singular_descriptor_eliminates_algebraic_variable() {
    // x0 is dynamic and x1 is algebraic:
    //   x0' + x0 - x1 = 0
    //          -x0 + 2*x1 = 0
    // Eliminating x1 gives x0' + 0.5*x0 = 0. The zero row/column in C
    // represents an infinite generalized eigenvalue and must not create or
    // erase the single finite pole.
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![1.0, -1.0], vec![-1.0, 2.0]]),
        PzMatrix::from_dense(vec![vec![1.0, 0.0], vec![0.0, 0.0]]),
    );

    let result = analyzer
        .analyze(&poles_only(0, 0))
        .expect("singular C with an invertible algebraic partition is regular");

    assert_eq!(result.poles.len(), 1, "{:#?}", result.poles);
    assert_root_present(&result.poles, Complex64::new(-0.5, 0.0), 1.0e-10);
    let certificate = result
        .pole_evidence
        .certificate()
        .expect("a computed descriptor spectrum carries a certificate");
    assert_eq!(certificate.problem_order, 2);
    assert_eq!(certificate.infinite_count, 1);
    assert_eq!(certificate.finite_count(), 1);
    assert!(result.pole_evidence.is_consistent_with(&result.poles));
}

#[test]
fn descriptor_roots_are_invariant_to_a_common_small_scale() {
    let scale = 1.0e-24;
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![2.0 * scale, -scale], vec![-scale, 2.0 * scale]]),
        PzMatrix::from_dense(vec![vec![scale, 0.0], vec![0.0, scale]]),
    );

    let result = analyzer
        .analyze(&poles_only(0, 0))
        .expect("common descriptor scaling must not change the spectrum");

    assert_eq!(result.poles.len(), 2, "{:#?}", result.poles);
    assert_root_present(&result.poles, Complex64::new(-1.0, 0.0), 1.0e-10);
    assert_root_present(&result.poles, Complex64::new(-3.0, 0.0), 1.0e-10);
}

#[test]
fn common_small_descriptor_scale_preserves_a_two_by_two_zero() {
    // H00(s) = (s + 2) / ((s + 1)(s + 3)). Scaling both G and C
    // multiplies the transfer by only a constant and cannot move its zero.
    let scale = 1.0e-24;
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![2.0 * scale, -scale], vec![-scale, 2.0 * scale]]),
        PzMatrix::from_dense(vec![vec![scale, 0.0], vec![0.0, scale]]),
    );

    let result = analyzer
        .analyze(&PoleZeroConfig::poles_and_zeros(0, 0))
        .expect("a common nonzero scale must preserve transfer zeros");

    assert_eq!(result.zeros.len(), 1, "{:#?}", result.zeros);
    assert_root_present(&result.zeros, Complex64::new(-2.0, 0.0), 1.0e-10);
}

#[test]
fn identically_zero_transfer_is_a_transfer_extraction_error() {
    // The two states are decoupled. Driving state 0 and observing state 1
    // makes H10(s) identically zero, so there is no finite numerator root set
    // to report as a successful transfer extraction.
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![1.0, 0.0], vec![0.0, 2.0]]),
        PzMatrix::identity(2),
    );

    let error = analyzer
        .analyze(&PoleZeroConfig::poles_and_zeros(0, 1))
        .expect_err("an identically-zero transfer must not look successful");

    assert!(
        matches!(error, PoleZeroAnalysisError::TransferExtraction(_)),
        "unexpected error: {error}"
    );
}

#[test]
fn close_but_distinct_pole_and_zero_are_both_retained() {
    // Choose trace(G)=6 and det(G)=8, so the poles are exactly -2 and -4,
    // while H00's numerator is s+2.000001. A proximity-only cancellation
    // heuristic would erase useful conditioning evidence here.
    let g22 = 2.000_001;
    let g11 = 6.0 - g22;
    let coupling_product = g11 * g22 - 8.0;
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![g11, 1.0], vec![coupling_product, g22]]),
        PzMatrix::identity(2),
    );

    let result = analyzer
        .analyze(&PoleZeroConfig::poles_and_zeros(0, 0))
        .expect("the regular near-cancellation transfer is extractable");

    assert_eq!(result.poles.len(), 2, "{:#?}", result.poles);
    assert_eq!(result.zeros.len(), 1, "{:#?}", result.zeros);
    assert_root_present(&result.poles, Complex64::new(-2.0, 0.0), 1.0e-10);
    assert_root_present(&result.zeros, Complex64::new(-2.000_001, 0.0), 1.0e-10);
    assert!(
        (result.poles[0].re - result.zeros[0].re).abs() > 5.0e-7,
        "distinct roots were numerically collapsed: poles={:#?}, zeros={:#?}",
        result.poles,
        result.zeros
    );
}

#[test]
fn requested_pole_and_zero_sets_are_independent() {
    // H00(s) = (s + 2) / ((s + 2)^2 - 1), which has one finite zero
    // at -2 and two finite poles at -1 and -3.
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![2.0, -1.0], vec![-1.0, 2.0]]),
        PzMatrix::identity(2),
    );

    let all = analyzer
        .analyze(&PoleZeroConfig::poles_and_zeros(0, 0))
        .expect("coupled descriptor has poles and zeros");
    assert_eq!(all.poles.len(), 2, "{:#?}", all.poles);
    assert_eq!(all.zeros.len(), 1, "{:#?}", all.zeros);
    assert_root_present(&all.poles, Complex64::new(-1.0, 0.0), 1.0e-10);
    assert_root_present(&all.poles, Complex64::new(-3.0, 0.0), 1.0e-10);
    assert_root_present(&all.zeros, Complex64::new(-2.0, 0.0), 1.0e-10);

    let mut poles_config = PoleZeroConfig::poles_and_zeros(0, 0);
    poles_config.compute_zeros = false;
    let poles = analyzer
        .analyze(&poles_config)
        .expect("pole-only extraction");
    assert_eq!(poles.poles.len(), 2, "{:#?}", poles.poles);
    assert!(poles.zeros.is_empty(), "{:#?}", poles.zeros);
    assert!(matches!(
        poles.pole_evidence,
        RootSetEvidence::Qualified { .. }
    ));
    assert_eq!(poles.zero_evidence, RootSetEvidence::NotRequested);

    let mut zeros_config = PoleZeroConfig::poles_and_zeros(0, 0);
    zeros_config.compute_poles = false;
    let zeros = analyzer
        .analyze(&zeros_config)
        .expect("zero-only extraction");
    assert!(zeros.poles.is_empty(), "{:#?}", zeros.poles);
    assert_eq!(zeros.zeros.len(), 1, "{:#?}", zeros.zeros);
    assert_eq!(zeros.pole_evidence, RootSetEvidence::NotRequested);
    assert!(matches!(
        zeros.zero_evidence,
        RootSetEvidence::Qualified { .. }
    ));
    assert_root_present(&zeros.zeros, Complex64::new(-2.0, 0.0), 1.0e-10);
}

#[test]
fn an_empty_pole_set_is_not_evidence_of_stability() {
    // An empty set can mean that poles were not requested, were filtered, or
    // could not be computed. None of those states proves asymptotic stability.
    let result = PoleZeroResult::new(
        "input",
        "output",
        rspice_core::execution::SignalUnit::Unspecified,
    );
    assert!(
        !result.is_stable(),
        "an absent pole set must be indeterminate rather than vacuously stable"
    );
    assert_eq!(result.stability_verdict(), StabilityVerdict::Indeterminate);
}

#[test]
fn a_regular_all_infinite_spectrum_is_qualified_empty() {
    // det(1 + s*0) never vanishes at finite s. The regular order-one pencil
    // therefore has exactly one infinite eigenvalue and no finite poles.
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![1.0]]),
        PzMatrix::from_dense(vec![vec![0.0]]),
    );

    let result = analyzer
        .analyze(&poles_only(0, 0))
        .expect("the constant scalar pencil is regular");

    assert!(result.poles.is_empty());
    let RootSetEvidence::QualifiedEmpty { certificate } = &result.pole_evidence else {
        panic!("expected qualified-empty evidence");
    };
    assert_eq!(certificate.problem_order, 1);
    assert_eq!(certificate.infinite_count, 1);
    assert_eq!(certificate.finite_count(), 0);
    assert_eq!(result.stability_verdict(), StabilityVerdict::Stable);
}

#[test]
fn scalar_rc_pole_and_zero_spectrum_is_qualified() {
    // H(s)=1/(1+s*1e-3) has one pole at -1000 rad/s and no finite zeros.
    // The zero calculation uses a Rosenbrock pencil with an infinite pair,
    // which must still admit a finite, normwise residual certificate.
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![1.0]]),
        PzMatrix::from_dense(vec![vec![1.0e-3]]),
    );

    let result = analyzer
        .analyze(&PoleZeroConfig::poles_and_zeros(0, 0))
        .expect("a scalar RC transfer has a regular pole-zero spectrum");

    assert_eq!(result.poles, vec![Complex64::new(-1000.0, 0.0)]);
    assert!(result.zeros.is_empty());
    assert!(matches!(
        result.pole_evidence,
        RootSetEvidence::Qualified { .. }
    ));
    assert!(matches!(
        result.zero_evidence,
        RootSetEvidence::QualifiedEmpty { .. }
    ));
    assert!(result.pole_evidence.is_consistent_with(&result.poles));
    assert!(result.zero_evidence.is_consistent_with(&result.zeros));
}

#[test]
fn ideal_voltage_source_rejects_a_parallel_current_input_transfer() {
    // The ideal source clamps node 0, so an additional current injected at
    // that same node is sunk by the source and has identically zero transfer
    // to node 1. This is not a qualified empty zero set.
    let conductance = 1.0e-3;
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![
            vec![conductance, -conductance, 1.0],
            vec![-conductance, conductance, 0.0],
            vec![1.0, 0.0, 0.0],
        ]),
        PzMatrix::from_dense(vec![
            vec![0.0, 0.0, 0.0],
            vec![0.0, 1.0e-6, 0.0],
            vec![0.0, 0.0, 0.0],
        ]),
    );

    let error = analyzer
        .analyze(&PoleZeroConfig::poles_and_zeros(0, 1))
        .expect_err("the clamped current-to-voltage transfer is identically zero");
    assert!(
        matches!(error, PoleZeroAnalysisError::TransferExtraction(_)),
        "unexpected error: {error}"
    );
}

#[test]
fn engine_rejects_current_input_at_an_ideal_voltage_source_node() {
    let netlist =
        Netlist::parse("* voltage-driven RC\nV1 in 0 AC 1\nR1 in out 1k\nC1 out 0 1u\n.end\n")
            .expect("RC deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let circuit = engine.build_circuit(&netlist).expect("RC circuit builds");
    let input = circuit.get_node_by_name("in").expect("input node");
    let output = circuit.get_node_by_name("out").expect("output node");

    let error = engine
        .run_pz(&netlist, input, output)
        .expect_err("a current input cannot parallel an ideal voltage source");
    assert!(
        error
            .to_string()
            .to_ascii_lowercase()
            .contains("transfer extraction"),
        "unexpected error: {error}"
    );
}

#[test]
fn current_driven_rc_engine_path_accepts_its_infinite_zero_chain() {
    let netlist = Netlist::parse(
        "* current-driven RC PZ\nI1 in 0 DC 0 AC 1\nR1 in out 1k\nC1 out 0 1u\n.end\n",
    )
    .expect("RC deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let circuit = engine.build_circuit(&netlist).expect("RC circuit builds");
    let input = circuit.get_node_by_name("in").expect("input node");
    let output = circuit.get_node_by_name("out").expect("output node");

    let result = engine
        .run_pz(&netlist, input, output)
        .expect("current-driven RC pole-zero solve succeeds");

    assert_eq!(result.poles.len(), 1, "{:#?}", result.poles);
    assert!(result.zeros.is_empty(), "{:#?}", result.zeros);
    assert!(matches!(
        result.zero_evidence,
        RootSetEvidence::QualifiedEmpty { .. }
    ));
    assert!(result.pole_evidence.is_consistent_with(&result.poles));
    assert!(result.zero_evidence.is_consistent_with(&result.zeros));
}

#[test]
fn root_evidence_invariants_reject_mismatched_vectors() {
    let finite = SpectrumCertificate::exact(1, 0).expect("valid exact certificate");
    let empty = SpectrumCertificate::exact(1, 1).expect("valid exact certificate");
    let qualified = RootSetEvidence::Qualified {
        certificate: finite,
    };
    let qualified_empty = RootSetEvidence::QualifiedEmpty { certificate: empty };

    assert!(qualified.is_consistent_with(&[Complex64::new(-1.0, 0.0)]));
    assert!(!qualified.is_consistent_with(&[]));
    assert!(qualified_empty.is_consistent_with(&[]));
    assert!(!qualified_empty.is_consistent_with(&[Complex64::new(-1.0, 0.0)]));
    assert!(RootSetEvidence::from_certificate(0, finite).is_none());
    assert!(RootSetEvidence::from_certificate(1, empty).is_none());
    assert!(SpectrumCertificate::new(1, 0, 0.0, 1.0).is_none());
}

#[test]
fn approximate_poles_have_indeterminate_stability() {
    let strict_tolerance = 128.0 * f64::EPSILON;
    let certificate = SpectrumCertificate::new(1, 0, 1.0e-9, strict_tolerance)
        .expect("a complete spectrum below the hard residual limit is valid");
    let mut result = PoleZeroResult::new(
        "input",
        "output",
        rspice_core::execution::SignalUnit::Unspecified,
    );
    result.poles = vec![Complex64::new(-1.0, 0.0)];
    result.pole_evidence = RootSetEvidence::from_certificate(1, certificate)
        .expect("the certificate count matches the root vector");

    assert!(matches!(
        result.pole_evidence,
        RootSetEvidence::Approximate { .. }
    ));
    assert_eq!(result.stability_verdict(), StabilityVerdict::Indeterminate);
}

#[test]
fn an_irregular_descriptor_is_an_error_not_a_diagonal_estimate() {
    // The second row is 0 + s*0, so det(G+sC) is identically zero. Returning
    // only the first diagonal root (-1) would misrepresent an irregular
    // pencil as a complete first-order system.
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![1.0, 0.0], vec![0.0, 0.0]]),
        PzMatrix::from_dense(vec![vec![1.0, 0.0], vec![0.0, 0.0]]),
    );

    let error = analyzer
        .analyze(&poles_only(0, 0))
        .expect_err("an irregular descriptor cannot produce qualified poles");

    assert!(
        matches!(error, PoleZeroAnalysisError::IrregularDescriptor { .. }),
        "unexpected error: {error}"
    );
}

#[test]
fn empty_descriptors_are_rejected() {
    let analyzer = PoleZeroAnalyzer::new(PzMatrix::zeros(0, 0), PzMatrix::zeros(0, 0));
    for config in [poles_only(0, 0), PoleZeroConfig::poles_and_zeros(0, 0)] {
        let error = analyzer
            .analyze(&config)
            .expect_err("an empty descriptor has no qualified transfer or spectrum");

        assert!(
            matches!(error, PoleZeroAnalysisError::InvalidSystem(_)),
            "unexpected error: {error}"
        );
    }
}

#[test]
fn a_frequency_limit_cannot_silently_hide_a_pole() {
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![1.0, 0.0], vec![0.0, 100.0]]),
        PzMatrix::identity(2),
    );
    let mut config = poles_only(0, 0);
    config.max_pole_freq = 1.0; // 2π rad/s, below the second pole magnitude.

    let error = analyzer
        .analyze(&config)
        .expect_err("a truncated spectrum must not look complete");

    assert!(
        matches!(
            error,
            PoleZeroAnalysisError::FrequencyLimitExceeded {
                quantity: "pole",
                omitted: 1,
                ..
            }
        ),
        "unexpected error: {error}"
    );
}

#[test]
fn zero_only_extraction_ignores_an_unrequested_pole_cutoff() {
    // trace(G)=101 and det(G)=100 give poles at -1 and -100, while H00 has
    // its only zero at -2. A 1 Hz reporting cutoff admits the zero but not the
    // fast pole. Since poles were not requested, that pole must not reject a
    // complete zero-only result.
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![99.0, 1.0], vec![98.0, 2.0]]),
        PzMatrix::identity(2),
    );
    let mut config = PoleZeroConfig::poles_and_zeros(0, 0);
    config.compute_poles = false;
    config.max_pole_freq = 1.0;

    let result = analyzer
        .analyze(&config)
        .expect("an unrequested pole cannot invalidate zero-only extraction");

    assert!(result.poles.is_empty(), "{:#?}", result.poles);
    assert_eq!(result.zeros.len(), 1, "{:#?}", result.zeros);
    assert_root_present(&result.zeros, Complex64::new(-2.0, 0.0), 1.0e-10);
}

#[test]
fn overflowing_frequency_limit_is_rejected_fail_closed() {
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![1.0]]),
        PzMatrix::from_dense(vec![vec![1.0]]),
    );
    let mut config = poles_only(0, 0);
    config.max_pole_freq = f64::MAX;

    let error = analyzer
        .analyze(&config)
        .expect_err("a Hz-to-rad/s overflow must not disable the cutoff");

    assert!(
        matches!(error, PoleZeroAnalysisError::InvalidSystem(_)),
        "unexpected error: {error}"
    );
}

#[test]
fn dc_observation_retains_small_conductances_and_differential_residuals() {
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![1e-15, 0.0], vec![0.0, 1.0]]),
        PzMatrix::identity(2),
    );
    assert_eq!(analyzer.dc_gain(0, 0), Some(1.0 / 1e-15));

    // H(s) = e(1+s) / (2(1+e+es)). One ulp of conductance separates
    // the observed nodes. It sets the numerator and its zero at -1.
    let e = f64::EPSILON;
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![2.0, 0.0], vec![-1.0, 1.0 + e]]),
        PzMatrix::from_dense(vec![vec![0.0; 2], vec![0.0, e]]),
    );
    let mut config = PoleZeroConfig::poles_and_zeros(0, 0);
    config.output_neg = Some(1);
    let result = analyzer.analyze(&config).unwrap();
    assert_eq!(result.dc_gain, Some(e / (2.0 * (1.0 + e))));
    assert_eq!(result.hf_gain, Some(0.5));
    assert_eq!(result.zeros, [Complex64::new(-1.0, 0.0)]);
}

#[test]
fn a_hidden_integrator_can_cancel_in_the_dc_limit() {
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![1.0, 0.0], vec![0.0, 0.0]]),
        PzMatrix::identity(2),
    );
    assert_eq!(
        analyzer.analyze(&poles_only(0, 0)).unwrap().dc_gain,
        Some(1.0)
    );
    assert_eq!(analyzer.dc_gain(1, 1), None);

    // sx + y = 1, sy = 0. Substituting s=0 first gives y=1, whereas
    // every nonzero frequency gives y=0.
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![0.0, 1.0], vec![0.0, 0.0]]),
        PzMatrix::identity(2),
    );
    assert_eq!(analyzer.dc_gain(0, 1), Some(0.0));
    assert_eq!(analyzer.dc_gain(0, 0), None);
}

#[test]
fn an_unavailable_dc_gain_is_not_replaced_with_unity() {
    // H(s)=1/s has no finite DC gain. The root set is still meaningful, but
    // callers must not receive a fabricated gain of one.
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![0.0]]),
        PzMatrix::from_dense(vec![vec![1.0]]),
    );

    let result = analyzer
        .analyze(&poles_only(0, 0))
        .expect("the integrator descriptor is regular");

    assert_eq!(result.poles, vec![Complex64::new(0.0, 0.0)]);
    assert_eq!(result.dc_gain, None);
    assert!(!result.is_stable());
}

#[test]
fn dc_gain_rejects_a_ragged_public_matrix_without_panicking() {
    // Matrix::from_dense is public and can represent ragged input. The direct
    // DC-gain helper must validate that boundary just like full PZ analysis.
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![1.0, 0.0], vec![0.0]]),
        PzMatrix::identity(2),
    );

    let call = std::panic::catch_unwind(|| analyzer.dc_gain(0, 1));
    let gain = call.expect("dc_gain must not panic on a ragged public matrix");
    assert_eq!(gain, None);
}

#[test]
fn generalized_solver_retains_a_large_finite_root() {
    // A rank-one C forces the generalized QZ path. Its one finite root is
    // -1e14 rad/s; a small-beta heuristic used to misclassify it as infinite.
    let analyzer = PoleZeroAnalyzer::new(
        PzMatrix::from_dense(vec![vec![2.0e14, 0.0], vec![0.0, 2.0e14]]),
        PzMatrix::from_dense(vec![vec![1.0, 1.0], vec![1.0, 1.0]]),
    );
    let mut config = poles_only(0, 0);
    config.max_pole_freq = 2.0e13;

    let result = analyzer
        .analyze(&config)
        .expect("large finite generalized root must remain finite");

    assert_eq!(result.poles.len(), 1, "{:#?}", result.poles);
    assert_root_present(&result.poles, Complex64::new(-1.0e14, 0.0), 1.0e-10);
}
