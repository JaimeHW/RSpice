//! Analytical high-frequency limits, including hidden improper coordinates.
use rspice_core::analysis::pole_zero::{
    Matrix, PoleZeroAnalysisError, PoleZeroAnalyzer, PoleZeroConfig,
};
use rspice_core::execution::{
    AnalysisInstanceId, AnalysisKind, AnalysisResultDocument, ResultPayload,
};
use rspice_core::{Engine, Netlist, NoAbort};

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn two_section_ladder_retains_its_modes_across_impedance_scales() {
    // With R/Z = d and LC = 1, the two modes solve
    // s² + d s + (3 ± sqrt(5))/2 = 0 at either impedance.
    for (z, d) in [(1e-7, 0.1), (1e10, 1e-5)] {
        let r = z * d;
        let c = 1. / z;
        let netlist = Netlist::parse(&format!(
            "RLC ladder\nV1 in 0 AC 1\nR1 in a {r:e}\nL1 a b {z:e}\nC1 b 0 {c:e}\n\
             R2 b c {r:e}\nL2 c out {z:e}\nC2 out 0 {c:e}\n.pz in 0 out 0 vol pz\n.end"
        ))
        .unwrap();
        let result = Engine::default()
            .run_pz_from_card_with_abort(&netlist, &netlist.analyses[0], &NoAbort)
            .unwrap();
        assert_eq!(result.poles.len(), 4);
        for (pair, sign) in result.poles.chunks_exact(2).zip([-1., 1.]) {
            let square = (3. + sign * 5_f64.sqrt()) * 0.5;
            assert_eq!(pair[0], pair[1].conj());
            assert!((pair[0].norm_sqr() - square).abs() < 1e-9, "{result:?}");
            assert!((pair[0].re + 0.5 * d).abs() < 1e-9, "{result:?}");
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn heavy_damping_does_not_collapse_the_two_slow_ladder_poles_to_dc() {
    let netlist = Netlist::parse(
        "slow ladder\nV1 in 0 AC 1\nR1 in a 1e10\nL1 a b 1\nC1 b 0 1\n\
         R2 b c 1e10\nL2 c out 1\nC2 out 0 1\n.pz in 0 out 0 vol pz\n.end",
    )
    .unwrap();
    let result = Engine::default()
        .run_pz_from_card_with_abort(&netlist, &netlist.analyses[0], &NoAbort)
        .unwrap();
    assert_eq!(result.poles.len(), 4);
    for (pole, sign) in result.poles.iter().zip([-1., 1.]) {
        let expected = (3. + sign * 5_f64.sqrt()) * 0.5;
        assert!((*pole * 1e10 + expected).norm() < 1e-10, "{result:?}");
    }
    for pole in &result.poles[2..] {
        assert!((*pole / 1e10 + 1.).norm() < 1e-10, "{result:?}");
    }
}

fn finite_limit(source: &str, expected: f64) {
    let netlist = Netlist::parse(source).unwrap();
    let result = Engine::default()
        .run_pz_from_card_with_abort(&netlist, &netlist.analyses[0], &NoAbort)
        .unwrap();
    let actual = result
        .hf_gain
        .expect("the analytical high-frequency limit is finite");
    assert!(
        (actual - expected).abs() <= 1e-12 * expected.abs().max(1.0),
        "{result:?}"
    );
    let document = AnalysisResultDocument::from_pole_zero(
        AnalysisInstanceId::new(AnalysisKind::PoleZero, 0),
        &result,
    )
    .unwrap()
    .build()
    .unwrap();
    let ResultPayload::PoleZero(payload) = document.payload() else {
        panic!("PZ");
    };
    assert_eq!(payload.high_frequency_gain, Some(actual));
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn series_rlc_keeps_the_slow_pole_and_both_transfer_limits_across_impedance_scales() {
    for (r, l, c) in [
        ("5Meg", "50m", "20u"),
        ("100Meg", "100k", "10p"),
        ("100k", "1m", "1m"),
    ] {
        for (port, dc, hf, zeros) in [
            ("out 0", 1.0, 0.0, 0),
            ("in i", 0.0, 0.0, 1),
            ("i out", 0.0, 1.0, 2),
        ] {
            let netlist = Netlist::parse(&format!(
                "RLC\nV1 in 0 AC 1\nR1 in i {r}\nL1 i out {l}\nC1 out 0 {c}\n.pz in 0 {port} vol pz\n.end\n"
            )).unwrap();
            let result = Engine::default()
                .run_pz_from_card_with_abort(&netlist, &netlist.analyses[0], &NoAbort)
                .unwrap();
            assert_eq!(result.dc_gain, Some(dc));
            assert_eq!(result.hf_gain, Some(hf));
            assert_eq!(result.zeros.len(), zeros);
            assert!(result.zeros.iter().all(|root| root.norm() < 1e-10));
            assert_eq!(result.poles.len(), 2);
            // Both denominators have constant coefficient 1/(LC) = 10^6.
            let product = result.poles[0] * result.poles[1];
            assert!((product - 1e6).norm() < 1e-6, "{result:?}");
            assert!(result.is_stable());
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn static_current_and_voltage_transfer_limits_retain_their_signed_gain() {
    finite_limit("R\nR1 out 0 1k\n.pz out 0 out 0 cur pz\n.end\n", 1000.0);
    for voltage in ["V1 in ref 1", "V1 ref in -1"] {
        finite_limit(
            &format!(
                "Divider\n{voltage}\nR1 in out 1k\nR2 out ref 2k\nRref ref 0 1k\n.pz in ref out ref vol pz\n.end\n"
            ),
            2.0 / 3.0,
        );
        finite_limit(
            &format!(
                "Reverse\n{voltage}\nR1 in out 1k\nR2 out ref 2k\nRref ref 0 1k\n.pz in ref ref out vol pz\n.end\n"
            ),
            -2.0 / 3.0,
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn floating_reference_lowpass_and_highpass_have_zero_and_unity_limits() {
    finite_limit(
        "LP\nV1 in ref 1\nR1 in out 1k\nC1 out ref 1u\nRref ref 0 1k\n.pz in ref out ref vol pz\n.end\n",
        0.0,
    );
    finite_limit(
        "HP\nV1 in ref 1\nC1 in out 1u\nR1 out ref 1k\nRref ref 0 1k\n.pz in ref out ref vol pz\n.end\n",
        1.0,
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn floating_capacitor_transimpedance_has_a_finite_nonzero_limit() {
    // Capacitor shorts the two equal resistors at infinity: 1k || 1k.
    finite_limit(
        "Floating C\nR1 a 0 1k\nR2 b 0 1k\nC1 a b 1u\n.pz a 0 a 0 cur pz\n.end\n",
        500.0,
    );
}

fn hidden_improper(delta: f64) -> (PoleZeroAnalyzer, PoleZeroConfig) {
    // x2=u, x0=-(1+s)*u, x1=-(1+delta)*s*u.
    // Therefore x0-x1=-1+delta*s, despite both internal signals growing.
    let analyzer = PoleZeroAnalyzer::new(
        Matrix::from_dense(vec![
            vec![1.0, 0.0, 1.0],
            vec![0.0, 1.0, 0.0],
            vec![0.0, 0.0, 1.0],
        ]),
        Matrix::from_dense(vec![
            vec![0.0, 0.0, 1.0],
            vec![0.0, 0.0, 1.0 + delta],
            vec![0.0; 3],
        ]),
    );
    let mut config = PoleZeroConfig::poles_and_zeros(2, 0);
    config.output_neg = Some(1);
    (analyzer, config)
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn observed_improper_terms_cancel_exactly_before_classifying_the_limit() {
    let (analyzer, config) = hidden_improper(0.0);
    let result = analyzer.analyze(&config).unwrap();
    assert_eq!(result.hf_gain, Some(-1.0), "{result:?}");
    assert!(result.poles.is_empty() && result.zeros.is_empty());
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn a_small_nonzero_improper_term_is_not_replaced_by_its_constant_part() {
    let (analyzer, config) = hidden_improper(f64::EPSILON);
    let result = analyzer.analyze(&config).unwrap();
    assert_eq!(
        result.hf_gain, None,
        "-1 + epsilon*s has no finite limit: {result:?}"
    );
    assert_eq!(result.zeros.len(), 1);
    assert!((result.zeros[0].re * f64::EPSILON - 1.0).abs() < 1e-12);
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn higher_order_improper_transfer_has_no_finite_limit() {
    let result = PoleZeroAnalyzer::new(
        Matrix::identity(3),
        Matrix::from_dense(vec![vec![0.0, 1.0, 0.0], vec![0.0, 0.0, 1.0], vec![0.0; 3]]),
    )
    .analyze(&PoleZeroConfig::poles_and_zeros(2, 0))
    .unwrap();
    // H02(s)=s^2: neither a finite approximation nor zero is its limit.
    assert_eq!(result.hf_gain, None);
    assert_eq!(result.zeros.len(), 2);
}

fn scaled_drive(gain: f64) -> PoleZeroConfig {
    let mut config = PoleZeroConfig::poles_and_zeros(1, 0);
    config.input_is_current = false;
    config.input_voltage_branch = Some(1);
    config.input_voltage_gain = gain;
    // These range tests concern the observation, not numerator eigenvalues.
    config.compute_zeros = false;
    config
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn an_underflowing_improper_coefficient_still_proves_an_unbounded_limit() {
    let result = PoleZeroAnalyzer::new(
        Matrix::identity(2),
        Matrix::from_dense(vec![vec![0.0, 1e-300], vec![0.0; 2]]),
    )
    .analyze(&scaled_drive(1e-300))
    .unwrap();
    // H(s)=-1e-600*s. Projecting its slope to f64 first would fabricate zero.
    assert_eq!(result.hf_gain, None);
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn smallest_subnormal_limit_is_retained_and_finite_underflow_is_explicit() {
    let analyzer = PoleZeroAnalyzer::new(
        Matrix::from_dense(vec![vec![2.0_f64.powi(1023), -1.0], vec![0.0, 1.0]]),
        Matrix::zeros(2, 2),
    );
    // x1=2^-51*u, x0=2^-1023*x1: H=2^-1074, the smallest subnormal.
    let result = analyzer.analyze(&scaled_drive(2.0_f64.powi(-51))).unwrap();
    assert_eq!(result.hf_gain.unwrap().to_bits(), 1);
    // Half of that value is nonzero in the exact equations but rounds to zero.
    let error = analyzer
        .analyze(&scaled_drive(2.0_f64.powi(-52)))
        .unwrap_err();
    assert!(
        matches!(
            error,
            PoleZeroAnalysisError::UnrepresentableGain {
                quantity: "high-frequency"
            }
        ),
        "{error:?}"
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn finite_limit_overflow_is_distinct_from_an_improper_transfer() {
    let mut config = PoleZeroConfig::poles_and_zeros(0, 0);
    config.compute_zeros = false;
    // Exact constant H=2^1024 is finite, but no finite binary64 represents it.
    let error = PoleZeroAnalyzer::new(
        Matrix::from_dense(vec![vec![f64::from_bits(1_u64 << 50)]]),
        Matrix::zeros(1, 1),
    )
    .analyze(&config)
    .unwrap_err();
    assert!(
        matches!(
            error,
            PoleZeroAnalysisError::UnrepresentableGain {
                quantity: "high-frequency"
            }
        ),
        "{error:?}"
    );
}
