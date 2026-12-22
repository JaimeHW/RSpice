//! The arithmetic of the code models that become native elements holds far from
//! one: a deck gives what the law gives wherever the factors, the coefficients
//! and the answer are each in range, though a product of some of them is not.
use rspice_core::{Complex64, Engine, Netlist};

fn parse(deck: &str) -> Netlist {
    Netlist::parse(deck).unwrap_or_else(|error| panic!("{error}\n{deck}"))
}

fn output_index(names: &[String]) -> usize {
    names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("the output node")
}

/// The operating point's `V(out)`.
fn op_out(netlist: &Netlist) -> f64 {
    let op = Engine::default().run_dc_op(netlist).unwrap();
    op.node_voltages[output_index(&op.node_names)]
}

/// The AC solve's `V(out)` at `frequency`.
fn ac_out(netlist: &Netlist, frequency: f64) -> Complex64 {
    let points = Engine::default().run_ac(netlist, &[frequency]).unwrap();
    points[0].voltages[output_index(&points[0].node_names)]
}

fn coefficient_list(values: &[f64]) -> String {
    values
        .iter()
        .map(|value| format!("{value:e}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// `s_xfer` with `parameters` beside its coefficients, driven by `input` at DC
/// and by one volt in AC.
fn rational(parameters: &str, numerator: &[f64], denominator: &[f64], input: f64) -> Netlist {
    parse(&format!(
        "* rational\nV1 in 0 dc {input:e} ac 1\nA1 in out filt\n\
         .model filt s_xfer({parameters} num_coeff=[{}] den_coeff=[{}])\nRload out 0 1\n.end\n",
        coefficient_list(numerator),
        coefficient_list(denominator)
    ))
}

fn relative_component(actual: f64, expected: f64) {
    // A complex norm would itself underflow for some of these finite gains.
    assert!(
        actual.is_finite() && (actual - expected).abs() <= 5e-14 * expected.abs(),
        "{actual:e} != {expected:e}"
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn constant_rational_transfer_retains_common_coefficient_scales() {
    for scale in [1e-100, 1e-310, f64::from_bits(1), 1e300] {
        for sign in [-1.0, 1.0] {
            let netlist = Netlist::parse(&format!(
                "Constant rational scale\nV1 in 0 dc 10 ac 1\nA1 in out filt\n.model filt s_xfer(num_coeff=[{:e}] den_coeff=[{:e}])\nRload out 0 1\nRpole out rc 1\nCpole rc 0 1\n.end\n",
                2.0 * scale, sign * scale
            )).unwrap();
            let engine = Engine::default();
            let op = engine.run_dc_op(&netlist).unwrap();
            let output = op
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("out"))
                .unwrap();
            relative_component(op.node_voltages[output], sign * 20.0);
            for point in engine.run_ac(&netlist, &[0.0, 1.0, 1e200]).unwrap() {
                let output = point
                    .node_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("out"))
                    .unwrap();
                relative_component(point.voltages[output].re, sign * 2.0);
                assert!(point.voltages[output].im.abs() < 1e-12);
            }
            let spectrum = engine.run_pole_spectrum(&netlist).unwrap();
            assert!(spectrum.evidence.is_qualified());
            assert_eq!(spectrum.poles.len(), 1);
            relative_component(spectrum.poles[0].re, -1.0);
            relative_component(spectrum.poles[0].im, 0.0);
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn constant_rational_output_rounds_after_all_factors_and_the_input_offset() {
    let huge = 2.0f64.powi(1023);
    for (gain, numerator, denominator, input, offset, output, partial) in [
        (1e308, 1e-308, 1.0, 10.0, 0.0, 10.0, 1.0),
        (1e-300, 1e300, 1.0, 1e-100, 0.0, 1e-100, 1.0),
        (0.5, 1.0, 1.0, huge, huge, huge, 0.5),
        (1.0, 1.0, 2.0, huge, huge, huge, 0.5),
    ] {
        let netlist = rational(
            &format!("gain={gain:e} in_offset={offset:e}"),
            &[numerator],
            &[denominator],
            input,
        );
        relative_component(op_out(&netlist), output);
        relative_component(ac_out(&netlist, 1.0).re, partial);
    }
}

/// A constant below the double range has no element to hold it, and is refused
/// by the instance and the factors that make it.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn a_constant_transfer_below_the_double_range_is_refused() {
    let tiny = 2.0f64.powi(-600);
    let error = Engine::default()
        .run_dc_op(&rational(
            &format!("gain={tiny:e}"),
            &[tiny],
            &[1.0],
            1.0 / tiny,
        ))
        .expect_err("the transfer is 2^-1200")
        .to_string();
    for expected in [
        "A1",
        "s_xfer",
        "gain",
        "num_coeff",
        "double-precision range",
    ] {
        assert!(error.contains(expected), "{error}");
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn rational_denormalization_preserves_finite_canonical_coefficients() {
    let tiny = f64::from_bits(1);
    for (frequency, leading, linear, constant, gain) in [
        (
            2.0f64.powi(600),
            2.0f64.powi(1000),
            2.0f64.powi(400),
            2.0f64.powi(-200),
            2.0f64.powi(-200),
        ),
        (
            2.0f64.powi(-600),
            2.0f64.powi(-1000),
            2.0f64.powi(-400),
            2.0f64.powi(200),
            2.0f64.powi(200),
        ),
        (1.0, tiny, tiny, tiny, tiny),
        (1.0, -tiny, -tiny, -tiny, -tiny),
    ] {
        for sign in [-1.0, 1.0] {
            let denominator = [leading, sign * linear, constant];
            let netlist = Netlist::parse(&format!(
                "Normalized rational states\nV1 in 0 dc 0 ac 1\nA1 in out filt\n.model filt s_xfer(gain={gain:e} denormalized_freq={:e} num_coeff=[1] den_coeff=[{}])\nRload out 0 1\n.end\n",
                sign * frequency, coefficient_list(&denominator)
            )).unwrap();
            let engine = Engine::default();
            for point in engine
                .run_ac(&netlist, &[0.0, 1.0 / std::f64::consts::TAU])
                .unwrap()
            {
                let output = point
                    .node_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("out"))
                    .unwrap();
                let expected = if point.frequency == 0.0 {
                    (1.0, 0.0)
                } else {
                    (0.0, -1.0)
                };
                assert!((point.voltages[output].re - expected.0).abs() < 1e-12);
                assert!((point.voltages[output].im - expected.1).abs() < 1e-12);
            }
            let spectrum = engine.run_pole_spectrum(&netlist).unwrap();
            assert!(spectrum.evidence.is_qualified());
            assert_eq!(spectrum.poles.len(), 2);
            for pole in spectrum.poles {
                assert!((pole.re + 0.5).abs() < 1e-10);
                assert!((pole.im.abs() - 3.0f64.sqrt() / 2.0).abs() < 1e-10);
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn rational_denormalization_retains_numerator_terms_across_frequency_power_range() {
    for exponent in [-1, 1] {
        let frequency = 2.0f64.powi(600 * exponent);
        let authored = [
            2.0f64.powi(1000 * exponent),
            2.0f64.powi(400 * exponent),
            2.0f64.powi(-200 * exponent),
        ];
        let netlist = rational(
            &format!("gain=1 denormalized_freq={frequency:e}"),
            &authored,
            &authored,
            0.0,
        );
        for frequency in [0.0, 1.0 / std::f64::consts::TAU] {
            let gain = ac_out(&netlist, frequency);
            relative_component(gain.re, 1.0);
            relative_component(gain.im, 0.0);
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn rational_denormalization_reports_coefficients_lost_by_the_realization() {
    for (gain, numerator, denominator, frequency, parameter, element) in [
        (
            1.0,
            vec![1.0],
            vec![1e300, 1e-300],
            1.0,
            "den_coeff",
            Some(1),
        ),
        (
            1.0,
            vec![1e-300, 0.0],
            vec![1.0, 1.0],
            1e100,
            "num_coeff",
            Some(0),
        ),
        (1e-300, vec![1.0], vec![1e300, 1e300], 1.0, "gain", None),
    ] {
        let netlist = rational(
            &format!("gain={gain:e} denormalized_freq={frequency:e}"),
            &numerator,
            &denominator,
            0.0,
        );
        let error = Engine::default()
            .run_dc_op(&netlist)
            .expect_err("normalization must not erase a nonzero coefficient")
            .to_string();
        for expected in [parameter, "underflow", "realization"] {
            assert!(error.contains(expected), "{error}");
        }
        if let Some(index) = element {
            assert!(error.contains(&format!("element {index}")), "{error}");
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn rational_transient_feedback_has_no_spurious_dc_algebraic_loop() {
    let netlist = Netlist::parse(
        "Rational feedback derivative\nVdrive drive 0 pulse(-1 1 0.01 1n 1n 1 2)\nEfeedback in drive out 0 0.5\nA1 in out filt\n.model filt s_xfer(num_coeff=[1] den_coeff=[1 1] int_ic=[-2])\nRload out 0 1\n.end\n"
    ).unwrap();
    let engine = Engine::default();
    let op = engine.run_dc_op(&netlist).unwrap();
    for name in ["in", "out"] {
        let node = op
            .node_names
            .iter()
            .position(|node| node.eq_ignore_ascii_case(name))
            .unwrap();
        assert!((op.node_voltages[node] + 2.0).abs() < 1e-10);
    }
    // dx/dt = drive - 0.5*x. Start at equilibrium x=-2, then drive steps
    // from -1 to +1 at 10 ms. The 1 ns rise is negligible at this tolerance.
    let result = engine.run_tran(&netlist, 0.2, 0.001).unwrap();
    let output = result
        .node_names
        .iter()
        .position(|node| node.eq_ignore_ascii_case("out"))
        .unwrap();
    for (&time, &value) in result.time.iter().zip(&result.voltages[output]) {
        let expected = 2.0 - 4.0 * (-0.5 * (time - 0.01).max(0.0)).exp();
        assert!(
            (value - expected).abs() < 0.002,
            "time={time}, output={value}, expected={expected}"
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn rational_ac_retains_finite_quotients_beyond_intermediate_float_range() {
    let large_frequency = 1e200;
    let inverse_omega = 1.0 / (std::f64::consts::TAU * large_frequency);
    let corner_ratio = std::f64::consts::TAU * 0.1;
    let lowpass = Complex64::new(1.0, -corner_ratio) / (1.0 + corner_ratio * corner_ratio);
    let highpass = Complex64::new(corner_ratio * corner_ratio, corner_ratio)
        / (1.0 + corner_ratio * corner_ratio);
    for (gain, numerator, denominator, frequency, expected) in [
        (
            1.0,
            vec![1.0],
            vec![1.0, 1.0],
            large_frequency,
            Complex64::new(0.0, -inverse_omega),
        ),
        (
            1.0,
            vec![1e-300],
            vec![1.0, 1e-300],
            0.0,
            Complex64::new(1.0, 0.0),
        ),
        (1.0, vec![1e-300], vec![1.0, 1e-300], 1e-301, lowpass),
        (
            1e-308,
            vec![1e308, 0.0],
            vec![1.0, 1.0],
            large_frequency,
            Complex64::new(1.0, inverse_omega),
        ),
        (
            1e308,
            vec![1e-308, 0.0],
            vec![1.0, 1e-300],
            1e-301,
            highpass,
        ),
        (
            1e-300,
            vec![1e-300],
            vec![1.0, 1e-300],
            0.0,
            Complex64::new(1e-300, 0.0),
        ),
        (
            1e300,
            vec![1e300],
            vec![1.0, 1e300],
            0.0,
            Complex64::new(1e300, 0.0),
        ),
        (
            1.0,
            vec![f64::from_bits(2)],
            vec![1.0, f64::from_bits(1)],
            0.0,
            Complex64::new(2.0, 0.0),
        ),
        (
            1.0,
            vec![f64::MAX],
            vec![1.0, f64::MAX],
            0.0,
            Complex64::new(1.0, 0.0),
        ),
        (
            f64::MAX,
            vec![1e300],
            vec![1.0, 1e300],
            0.0,
            Complex64::new(f64::MAX, 0.0),
        ),
    ] {
        for sign in [-1.0, 1.0] {
            let gain = format!("gain={:e}", sign * gain);
            let actual = ac_out(&rational(&gain, &numerator, &denominator, 0.0), frequency);
            relative_component(actual.re, sign * expected.re);
            relative_component(actual.im, sign * expected.im);
        }
    }
}

/// Two poles beside two zeros put a state between them that falls with the
/// square of the frequency. Where no double holds it, the point is refused.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn an_internal_state_below_the_double_range_is_refused_by_name() {
    for (numerator, denominator) in [
        ([1.0, 0.0, 0.0], [1.0, 0.0, 1.0]),
        ([1.0, 1.0, 1.0], [1.0, 1.0, 1.0]),
    ] {
        let error = Engine::default()
            .run_ac(&rational("gain=1", &numerator, &denominator, 0.0), &[1e200])
            .expect_err("the state is 1e-401")
            .to_string();
        assert!(
            error.contains("A1's s_xfer internal state is too small"),
            "{error}"
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn rational_dc_gain_preserves_tiny_denominators_and_compensating_factors() {
    for (gain, numerator, denominator, expected) in [
        (1.0, 1e-300, 1e-300, 1.0),
        (1e-300, 1e-300, 1e-300, 1e-300),
        (1e300, 1e300, 1e300, 1e300),
        (1.0, f64::from_bits(2), f64::from_bits(1), 2.0),
        (f64::MAX, 1e300, 1e300, f64::MAX),
    ] {
        let gain = format!("gain={gain:e}");
        let netlist = rational(&gain, &[numerator], &[1.0, denominator], 0.0);
        relative_component(ac_out(&netlist, 0.0).re, expected);
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn rational_origin_cancellation_and_zero_gain_keep_their_dc_gain() {
    for (gain, numerator, denominator, dc) in [
        (1.0, vec![1.0, 0.0], vec![1.0, 0.0], 1.0),
        (2.0, vec![3.0, 0.0, 0.0], vec![1.0, 2.0, 0.0, 0.0], 3.0),
        (0.0, vec![1.0], vec![1.0, 0.0], 0.0),
        (1.0, vec![0.0], vec![1.0, 0.0, 1.0], 0.0),
    ] {
        let gain = format!("gain={gain:e}");
        let netlist = rational(&gain, &numerator, &denominator, 0.0);
        relative_component(ac_out(&netlist, 0.0).re, dc);
    }
}

/// The output of the law `model` at `inputs`, and its derivative by each:
/// `ports` is the card's connections with `IN` where the inputs go.
fn law(ports: &str, model: &str, inputs: &[f64]) -> (f64, Vec<f64>) {
    let names: Vec<_> = (0..inputs.len()).map(|index| format!("n{index}")).collect();
    let ports = ports.replace("IN", &names.join(" "));
    let netlist = |stimulated: usize| {
        let sources: String = inputs
            .iter()
            .enumerate()
            .map(|(index, input)| {
                let ac = u8::from(index == stimulated);
                format!("V{index} n{index} 0 dc {input:e} ac {ac}\n")
            })
            .collect();
        parse(&format!(
            "* law\n{sources}A1 {ports} out law\n.model law {model}\nRload out 0 1\n.end\n"
        ))
    };
    (
        op_out(&netlist(0)),
        (0..inputs.len())
            .map(|index| ac_out(&netlist(index), 1.0).re)
            .collect(),
    )
}

fn multiplier(inputs: &[f64], gains: &[f64], offset: f64) -> (f64, Vec<f64>) {
    let gains = coefficient_list(gains);
    law(
        "[IN]",
        &format!("mult(in_gain=[{gains}] out_gain=1 out_offset={offset:e})"),
        inputs,
    )
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn multiplier_retains_derivatives_when_its_output_underflows() {
    let tiny = 2.0f64.powi(-600);
    let (output, partials) = multiplier(&[tiny, tiny], &[1.0, 1.0], 0.0);
    assert_eq!(output, 0.0);
    assert_eq!(partials, [tiny, tiny]);
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn multiplier_holds_products_whose_factors_cross_the_range() {
    let tiny = 2.0f64.powi(-600);
    let huge = 2.0f64.powi(600);
    for inputs in [[tiny, huge, tiny], [huge, tiny, tiny]] {
        let (output, partials) = multiplier(&inputs, &[1.0; 3], 0.0);
        assert_eq!(output, tiny);
        for (partial, input) in partials.iter().zip(inputs) {
            assert_eq!(*partial, if input == huge { 0.0 } else { 1.0 });
        }
    }
    let (output, partials) = multiplier(&[1.0, 2.0, 3.0, 4.0], &[huge, tiny, huge, tiny], 0.0);
    assert_eq!(output, 24.0);
    assert_eq!(partials, [24.0, 12.0, 8.0, 6.0]);
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn multiplier_retains_zero_input_derivatives_signs_and_offsets() {
    let tiny = 2.0f64.powi(-600);
    let huge = 2.0f64.powi(600);
    let (output, partials) = multiplier(&[0.0, huge, huge], &[tiny, 1.0, 1.0], 0.0);
    assert_eq!(output, 0.0);
    assert_eq!(partials, [huge, 0.0, 0.0]);
    let largest_power = 2.0f64.powi(1023);
    let (output, partials) = multiplier(&[-f64::from_bits(1), largest_power], &[1.0, 1.0], 0.0);
    assert_eq!(output, -2.0f64.powi(-51));
    assert_eq!(partials[0], largest_power);
    let (output, partials) = multiplier(&[0.0, 0.0, largest_power], &[1.0; 3], 3.0);
    assert_eq!(output, 3.0);
    assert_eq!(partials, [0.0; 3]);
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn multiplier_ac_retains_a_derivative_below_the_dc_output_range() {
    let tiny = 2.0f64.powi(-600);
    let netlist = rspice_core::Netlist::parse(&format!(
        "Tiny multiplier\nV1 in 0 dc {tiny:e} ac 1\nV2 bias 0 dc {tiny:e}\nA1 [in bias] out mult\n.model mult mult\nR1 out 0 1\n.end\n"
    )).unwrap();
    let points = rspice_core::Engine::default()
        .run_ac(&netlist, &[1.0])
        .unwrap();
    let out = points[0]
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .unwrap();
    assert_eq!(points[0].voltages[out].re, tiny);
    assert_eq!(points[0].voltages[out].im, 0.0);
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn divider_preserves_scaled_quotients_and_both_partials() {
    let huge = 2.0f64.powi(600);
    let tiny = 2.0f64.powi(-600);
    let divider = |num: f64, den: f64, num_gain: f64, out_gain: f64| {
        let model = format!(
            "divide(num_gain={num_gain:e} den_gain=1 out_gain={out_gain:e} den_lower_limit=1e-10)"
        );
        law("IN", &model, &[num, den])
    };
    let (output, partials) = divider(huge, huge, 1.0, 1.0);
    assert_eq!(output, 1.0);
    assert_eq!(partials, [tiny, -tiny]);
    let (_, partials) = divider(tiny, 2.0, tiny, huge);
    assert_eq!(partials[0], 0.5);
}

fn polynomial(inputs: &[f64], coefficients: &[f64]) -> (f64, Vec<f64>) {
    let coefficients = coefficient_list(coefficients);
    law(
        "[IN]",
        &format!("spice2poly(coef=[{coefficients}] m=1)"),
        inputs,
    )
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn polynomial_retains_derivatives_and_coefficient_scale_before_rounding() {
    let tiny = 2.0f64.powi(-600);
    let huge = 2.0f64.powi(600);
    assert_eq!(
        polynomial(&[tiny], &[0.0, 0.0, 1.0]),
        (0.0, vec![2.0 * tiny])
    );
    assert_eq!(
        polynomial(&[tiny], &[0.0, 0.0, 2.0f64.powi(1000)]),
        (2.0f64.powi(-200), vec![2.0f64.powi(401)])
    );
    assert_eq!(
        polynomial(&[huge, huge], &[0.0, 0.0, 0.0, 0.0, tiny]),
        (huge, vec![1.0, 1.0])
    );
}
