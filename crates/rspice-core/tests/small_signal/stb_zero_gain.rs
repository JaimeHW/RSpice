use rspice_core::analysis::stb::{StbAnalyzer, StbConfig, StbResult, StbSweepType};
use rspice_core::execution::{AnalysisInstanceId, AnalysisKind, AnalysisResultDocument};
use rspice_core::{Complex64, Engine, Netlist};

fn roundtrip(result: &StbResult) -> serde_json::Value {
    result
        .validate_with_abort(
            &rspice_core::ResourceLimits::default(),
            &rspice_core::NoAbort,
        )
        .unwrap();
    let document = AnalysisResultDocument::from_stability(
        AnalysisInstanceId::new(AnalysisKind::Stb, 0),
        result,
    )
    .unwrap()
    .build()
    .unwrap();
    let json = document.to_json().unwrap();
    assert_eq!(AnalysisResultDocument::from_json(&json).unwrap(), document);
    serde_json::from_str(&json).unwrap()
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn retained_stb_rejects_fabricated_ordinates_and_mismatched_evidence() {
    let result = StbAnalyzer::new(StbConfig::new())
        .analyze_with_abort(
            &[1.0, 100.0, 10000.0],
            &[
                Complex64::new(0.0, 2.0),
                Complex64::new(0.0, 0.0),
                Complex64::new(0.0, -2.0),
            ],
            &rspice_core::NoAbort,
        )
        .unwrap();
    for corrupt in 0..5 {
        let mut bad = result.clone();
        match corrupt {
            0 => bad.bode_points[1].phase_deg = Some(0.0),
            1 => bad.bode_points[1].magnitude_db = Some(-6000.0),
            2 => bad.bode_points[2].phase_deg = Some(270.0),
            3 => bad.nyquist_points[0].real = 1.0,
            _ => bad.margins.num_crossovers = 0,
        }
        assert!(
            bad.validate_with_abort(
                &rspice_core::ResourceLimits::default(),
                &rspice_core::NoAbort
            )
            .is_err()
        );
    }
    assert!(
        result
            .validate_with_abort(
                &rspice_core::ResourceLimits::default(),
                &rspice_core::abort_signal::ImmediateAbort
            )
            .is_err()
    );
    let mut limits = rspice_core::ResourceLimits::default();
    limits.max_result_values = 26;
    assert!(
        result
            .validate_with_abort(&limits, &rspice_core::NoAbort)
            .is_err()
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn zero_loop_gain_retains_raw_samples_and_explicit_derived_absence() {
    let netlist = Netlist::parse("* zero loop\nE1 eo 0 ctrl 0 0\nVP eo x 0\nR1 x ctrl 1k\nC1 ctrl 0 159.154943091895n\n.end\n").unwrap();
    for points in [1, 3] {
        let result = Engine::default()
            .run_stb(
                &netlist,
                StbConfig::new()
                    .with_probe("VP")
                    .with_sweep_type(StbSweepType::Linear)
                    .with_sweep(10.0, 1000.0, points),
            )
            .unwrap();
        assert!(result.result.success);
        assert_eq!(result.loop_gains, vec![Complex64::new(0.0, 0.0); points]);
        assert_eq!(result.result.nyquist_points.len(), points);
        for point in &result.result.bode_points {
            assert_eq!(point.magnitude, Some(0.0));
            assert_eq!(point.magnitude_db, None);
            assert_eq!(point.phase_deg, None);
        }
        assert_eq!(result.result.margins.gain_margin, None);
        assert_eq!(result.result.margins.phase_margin, None);
        let json = roundtrip(&result.result);
        for name in ["loop_gain_db", "loop_gain_phase"] {
            let signal = json["signals"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["descriptor"]["canonicalName"] == name)
                .unwrap();
            assert_eq!(
                signal["values"]["samples"],
                serde_json::json!(vec![None::<f64>; points])
            );
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn zero_endpoints_use_complex_interpolation_without_bridging_undefined_phase() {
    for gains in [
        [
            Complex64::new(-2.0, 0.0),
            Complex64::new(0.0, 0.0),
            Complex64::new(-2.0, 0.0),
        ],
        [
            Complex64::new(0.0, 2.0),
            Complex64::new(0.0, 0.0),
            Complex64::new(0.0, -2.0),
        ],
    ] {
        let result = StbAnalyzer::new(StbConfig::new())
            .analyze_with_abort(&[1.0, 100.0, 10_000.0], &gains, &rspice_core::NoAbort)
            .unwrap();
        assert_eq!(result.margins.num_crossovers, 2);
        let phase = result.margins.phase_margin.unwrap();
        assert!((phase.frequency - 10.0).abs() < 1e-12);
        assert_eq!(result.bode_points[1].phase_deg, None);
        if gains[0].im == 0.0 {
            assert_eq!(phase.value, 0.0);
            let gain = result.margins.gain_margin.unwrap();
            assert_eq!(gain.value, 0.0);
            assert!((gain.frequency - 10.0).abs() < 1e-12);
        } else {
            assert_eq!(result.margins.gain_margin, None);
            assert_eq!(phase.value, -90.0);
            assert_eq!(result.bode_points[0].phase_deg, Some(90.0));
            assert_eq!(result.bode_points[2].phase_deg, Some(-90.0));
        }
        roundtrip(&result);
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn finite_components_keep_log_magnitude_when_linear_magnitude_overflows() {
    let result = StbAnalyzer::new(StbConfig::new())
        .analyze_with_abort(
            &[1.0],
            &[Complex64::new(f64::MAX, f64::MAX)],
            &rspice_core::NoAbort,
        )
        .unwrap();
    let point = &result.bode_points[0];
    assert_eq!(point.magnitude, None);
    assert!(
        (point.magnitude_db.unwrap() - (20.0 * f64::MAX.log10() + 10.0 * 2f64.log10())).abs()
            < 1e-10
    );
    assert_eq!(point.phase_deg, Some(45.0));
    roundtrip(&result);
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn retained_validation_preserves_subnormal_gain_and_tiny_crossover_scales() {
    let analyzer = StbAnalyzer::new(StbConfig::new());
    let mut small_gain = analyzer
        .analyze_with_abort(
            &[1.0],
            &[Complex64::new(1e-310, 0.0)],
            &rspice_core::NoAbort,
        )
        .unwrap();
    roundtrip(&small_gain);
    small_gain.bode_points[0].magnitude = Some(0.0);
    assert!(
        small_gain
            .validate_with_abort(
                &rspice_core::ResourceLimits::default(),
                &rspice_core::NoAbort
            )
            .is_err()
    );
    let mut tiny_frequency = analyzer
        .analyze_with_abort(
            &[1e-200, 1e-198],
            &[Complex64::new(0.0, -2.0), Complex64::new(0.0, -0.5)],
            &rspice_core::NoAbort,
        )
        .unwrap();
    roundtrip(&tiny_frequency);
    tiny_frequency
        .margins
        .phase_margin
        .as_mut()
        .unwrap()
        .frequency = 1e-100;
    assert!(
        tiny_frequency
            .validate_with_abort(
                &rspice_core::ResourceLimits::default(),
                &rspice_core::NoAbort
            )
            .is_err()
    );
}

/// Probes in branches that close no loop: each sees two one-ports, so its
/// loop gain is exactly zero and the solves return only their rounding. The
/// transistor amplifier's dangling branch rounds the worst of those measured.
const OPEN_PROBES: [(&str, &str); 2] = [
    (
        "* a probe in an RC branch\nvin in 0 0\nr1 in a 1k\nvprobe a b 0\nr2 b 0 1k\nc2 b 0 1n\n",
        "vprobe",
    ),
    (
        "* a probe in a branch off a two-stage CMOS amplifier's output\n\
         vdd vdd 0 dc 3\nvin in 0 dc 1.5\nitail tail 0 dc 20u\n\
         m1 d1 fb tail 0 nm w=10u l=1u\nm2 n1 in tail 0 nm w=10u l=1u\n\
         m3 d1 d1 vdd vdd pm w=20u l=1u\nm4 n1 d1 vdd vdd pm w=20u l=1u\n\
         m5 out n1 vdd vdd pm w=40u l=1u\nrl out 0 20k\ncc n1 out 2p\ncl out 0 1p\n\
         vfb out fb 0\nrx out q 1k\nvprobe q z 0\nrz z 0 1meg\ncz z 0 1p\n\
         .model nm nmos level=1 vto=0.6 kp=100u lambda=0.05 cgso=1e-10 cgdo=1e-10 \
         cbd=10f cbs=10f\n\
         .model pm pmos level=1 vto=-0.6 kp=40u lambda=0.05 cgso=1e-10 cgdo=1e-10 \
         cbd=10f cbs=10f\n",
        "vprobe",
    ),
];

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn a_probe_that_closes_no_loop_reads_no_margin_off_rounding() {
    for (body, probe) in OPEN_PROBES {
        let netlist = Netlist::parse(&format!("{body}.end\n")).unwrap();
        let result = Engine::default()
            .run_stb(
                &netlist,
                StbConfig::new()
                    .with_probe(probe)
                    .with_sweep_type(StbSweepType::Decade)
                    .with_sweep(10.0, 1e9, 5),
            )
            .unwrap();
        let margins = &result.result.margins;
        assert!(
            result.loop_gains.iter().all(|gain| gain.norm() == 0.0),
            "{body}{:?}",
            result.loop_gains
        );
        assert_eq!(
            margins.dc_loop_gain,
            Some(Complex64::new(0.0, 0.0)),
            "{body}"
        );
        assert_eq!(margins.gain_margin, None, "{body}");
        assert_eq!(margins.phase_margin, None, "{body}");
        assert_eq!(margins.num_crossovers, 0, "{body}");
        roundtrip(&result.result);
    }
}

/// Buffered three-pole loop, `T = 1000/((1 + jf/1k)(1 + jf/1M)^2)`, swept
/// until its gain is fourteen decades below its peak. Every one of those
/// gains is summed without cancellation, so none is taken for rounding.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn a_loop_gain_far_below_its_peak_is_measured_not_floored() {
    let netlist = Netlist::parse(
        "* three-pole loop\ne1 eo 0 c3 0 -1000\nvprobe eo x 0\n\
         r1 x c1 1k\nc1 c1 0 159.154943091895n\n\
         e2 b1 0 c1 0 1\nr2 b1 c2 1k\nc2 c2 0 159.154943091895p\n\
         e3 b2 0 c2 0 1\nr3 b2 c3 1k\nc3 c3 0 159.154943091895p\n.end\n",
    )
    .unwrap();
    let result = Engine::default()
        .run_stb(
            &netlist,
            StbConfig::new()
                .with_probe("vprobe")
                .with_sweep_type(StbSweepType::Decade)
                .with_sweep(10.0, 1e12, 5),
        )
        .unwrap();
    let pole = |frequency: f64, corner: f64| Complex64::new(1.0, frequency / corner);
    let mut smallest = f64::INFINITY;
    for (&frequency, &gain) in result.frequencies.iter().zip(&result.loop_gains) {
        let expected =
            1000.0 / (pole(frequency, 1e3) * pole(frequency, 1e6) * pole(frequency, 1e6));
        let error = (gain - expected).norm() / expected.norm();
        assert!(error < 1e-9, "{frequency} Hz: {gain} against {expected}");
        smallest = smallest.min(gain.norm());
    }
    assert!(smallest < 1e-13, "the sweep reaches {smallest:e}");
    assert!(result.result.margins.gain_margin.is_some());
}
