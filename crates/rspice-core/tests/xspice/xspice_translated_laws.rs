//! The law of each code model that always becomes native elements, at points
//! worked out by hand from ngspice's equations and read off a solved deck: the
//! output from the operating point, each derivative from an AC solve.
use rspice_core::{Engine, Netlist};

fn parse(deck: &str) -> Netlist {
    Netlist::parse(deck).unwrap_or_else(|error| panic!("{error}\n{deck}"))
}

fn node(names: &[String], name: &str) -> usize {
    names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("node {name} in {names:?}"))
}

/// The operating point's `V(out)`.
fn op_out(deck: &str) -> f64 {
    let op = Engine::default()
        .run_dc_op(&parse(deck))
        .unwrap_or_else(|error| panic!("{error}\n{deck}"));
    op.node_voltages[node(&op.node_names, "out")]
}

/// The AC solve's `V(out)`, which a law with no memory leaves real.
fn ac_out(deck: &str) -> f64 {
    let points = Engine::default()
        .run_ac(&parse(deck), &[1.0])
        .unwrap_or_else(|error| panic!("{error}\n{deck}"));
    let out = points[0].voltages[node(&points[0].node_names, "out")];
    assert_eq!(out.im, 0.0, "{deck}");
    out.re
}

/// The output of a law at `inputs`, and its derivative by each: `ports` is the
/// card's connections with `IN` where the inputs `n0 n1 …` go.
fn law(ports: &str, model: &str, inputs: &[f64]) -> (f64, Vec<f64>) {
    let names: Vec<_> = (0..inputs.len()).map(|index| format!("n{index}")).collect();
    let ports = ports.replace("IN", &names.join(" "));
    let deck = |stimulated: Option<usize>| {
        let sources: String = inputs
            .iter()
            .enumerate()
            .map(|(index, input)| {
                let ac = u8::from(stimulated == Some(index));
                format!("v{index} n{index} 0 dc {input:e} ac {ac}\n")
            })
            .collect();
        format!("* law\n{sources}a1 {ports} out law\n.model law {model}\nrload out 0 1\n.end\n")
    };
    (
        op_out(&deck(None)),
        (0..inputs.len())
            .map(|index| ac_out(&deck(Some(index))))
            .collect(),
    )
}

/// The current a law draws from a source of `volts` on its port `p`, and its
/// derivative: `card` is the card's connections, beside any `others`.
fn drawn(card: &str, model: &str, others: &str, volts: f64) -> (f64, f64) {
    let deck = format!(
        "* law\nv1 p 0 dc {volts:e} ac 1\nhsense out 0 v1 -1\n{others}\na1 {card} law\n\
         .model law {model}\n.end\n"
    );
    (op_out(&deck), ac_out(&deck))
}

#[track_caller]
fn near(actual: f64, expected: f64, bound: f64) {
    assert!(
        (actual - expected).abs() <= bound,
        "{actual:e} is not {expected:e} within {bound:e}"
    );
}

/// `V(out)` at each time point of a transient to `stop`.
fn wave(deck: &str, stop: f64, step: f64) -> Vec<(f64, f64)> {
    let result = Engine::default()
        .run_tran(&parse(deck), stop, step)
        .unwrap_or_else(|error| panic!("{error}\n{deck}"));
    let out = &result.voltages[node(&result.node_names, "out")];
    result
        .time
        .iter()
        .copied()
        .zip(out.iter().copied())
        .collect()
}

/// Each input takes its own offset and gain before the product, and the
/// derivative by one input is the product of the others.
#[test]
fn mult_is_the_product_of_its_shifted_and_scaled_inputs() {
    let (output, partials) = law(
        "[IN]",
        "mult(in_gain=[2 3 4] in_offset=[0.5 -1 0] out_gain=2 out_offset=1)",
        &[1.0, 2.0, 3.0],
    );
    assert_eq!(output, 217.0);
    assert_eq!(partials, [144.0, 216.0, 72.0]);
}

/// SPICE2's order of terms, read one coefficient at a time: at (2, 3) and at
/// (2, 3, 5) no two of these terms have the same value.
#[test]
fn spice2poly_takes_its_coefficients_in_spice2s_order() {
    for (inputs, terms) in [
        (
            &[2.0, 3.0][..],
            &[1.0, 2.0, 3.0, 4.0, 6.0, 9.0, 8.0, 12.0, 18.0, 27.0][..],
        ),
        (
            &[2.0, 3.0, 5.0],
            &[1.0, 2.0, 3.0, 5.0, 4.0, 6.0, 10.0, 9.0, 15.0, 25.0, 8.0],
        ),
    ] {
        for (index, &term) in terms.iter().enumerate() {
            // The model wants two coefficients at least.
            let mut coefficients = vec!["0"; (index + 1).max(2)];
            coefficients[index] = "1";
            let model = format!("spice2poly(coef=[{}])", coefficients.join(" "));
            assert_eq!(law("[IN]", &model, inputs).0, term, "coefficient {index}");
        }
    }
}

#[test]
fn spice2poly_scales_its_value_and_its_derivatives_by_m() {
    for (coefficients, m, inputs, value, partials) in [
        ("1 2 3 4 5 6", 2.0, [2.0, 3.0], 228.0, [66.0, 98.0]),
        (
            "1 0 3 0 5 0 7 0 0 10",
            1.0,
            [2.0, 3.0],
            366.0,
            [99.0, 283.0],
        ),
        // A term whose input is zero still has a derivative by it.
        ("0 0 0 0 1", 1.0, [0.0, 3.0], 0.0, [3.0, 0.0]),
    ] {
        let model = format!("spice2poly(coef=[{coefficients}] m={m})");
        let (output, slopes) = law("[IN]", &model, &inputs);
        near(output, value, 1.0e-12);
        near(slopes[0], partials[0], 1.0e-12);
        near(slopes[1], partials[1], 1.0e-12);
    }
}

/// `limit` holds the table's end values beyond its ends, and the corner each
/// end becomes is smoothed as the table's own corners are.
#[test]
fn a_limited_pwl_smooths_the_corners_at_the_ends_of_its_table() {
    let model =
        "pwl(x_array=[0 1 2] y_array=[0 10 30] input_domain=0.01 fraction=false limit=true)";
    for (input, value, slope) in [(-0.005, 0.00625, 2.5), (2.005, 29.9875, 5.0)] {
        let (output, slopes) = law("IN", model, &[input]);
        near(output, value, 1.0e-12);
        near(slopes[0], slope, 1.0e-12);
    }
}

/// Between its ends a logarithmic potentiometer of 100k at half way, with two
/// decades, puts 10k below its wiper and 90k above it.
#[test]
fn a_logarithmic_potentiometer_splits_its_resistance() {
    let model = "potentiometer(position=0.5 r=1e5 log=true log_multiplier=2)";
    let lower = drawn("0 p top", model, "", 1.0);
    let upper = drawn("bottom p 0", model, "", 1.0);
    for (current, slope) in [lower, upper] {
        assert!(current > 0.0 && slope > 0.0);
    }
    near(1.0 / lower.0, 1.0e4, 1.0e-9);
    near(1.0 / lower.1, 1.0e4, 1.0e-9);
    near(1.0 / upper.0, 9.0e4, 1.0e-9);
    near(1.0 / upper.1, 9.0e4, 1.0e-9);
}

/// Half way between its control levels a switch from 9k to 1k is 5k by the
/// linear law and 3k by the logarithmic one.
#[test]
fn pswitch_is_half_way_between_its_resistances_at_half_its_control() {
    let control = "vc c 0 dc 0.5";
    let model = |log: bool| {
        format!("pswitch(log={log} cntl_off=0 cntl_on=1 r_on=1000 r_off=9000 r_cntl_in=1e12)")
    };
    let (current, conductance) = drawn("c 0 p 0", &model(false), control, 0.5);
    near(current, 1.0e-4, 1.0e-15);
    near(conductance, 2.0e-4, 1.0e-15);
    let (current, conductance) = drawn("c 0 p 0", &model(true), control, 0.5);
    near(0.5 / current, 3000.0, 1.0e-9);
    near(1.0 / conductance, 3000.0, 1.0e-9);

    // The control's own derivative, with the source on the control and the
    // switch's current sensed.
    let deck = format!(
        "* control\nv1 c 0 dc 0.5 ac 1\nvs p 0 dc 0.5\nhsense out 0 vs -1\na1 c 0 p 0 law\n\
         .model law {}\n.end\n",
        model(false)
    );
    near(ac_out(&deck), 1.6e-4, 1.0e-15);
}

/// A control resistance whose conductance no double holds is refused by name.
#[test]
fn pswitch_refuses_a_control_resistance_with_no_finite_conductance() {
    let deck = format!(
        "* control\nvc c 0 dc 0.5\nvs p 0 dc 0.5\na1 c 0 p 0 law\n\
         .model law pswitch(r_cntl_in={:e})\n.end\n",
        f64::MIN_POSITIVE / 4.0
    );
    let error = Engine::default()
        .run_dc_op(&parse(&deck))
        .expect_err("1/r_cntl_in is infinite")
        .to_string();
    assert!(error.contains("r_cntl_in"), "{error}");
}

/// A meter puts out its gain times the capacitance or inductance at its input
/// node, and a product past the double range is refused by the instance.
/// `lmeter` reads the inductors there in parallel with the 1e12 H that
/// ngspice's `cm_netlist_get_l` starts its sum from.
#[test]
fn a_meter_reads_its_gain_times_the_element_at_its_input() {
    let deck = |meter: &str, element: &str, gain: &str| {
        format!(
            "* meter\n{element}\nrin in 0 1\na1 in out law\nrload out 0 1k\n\
             .model law {meter}(gain={gain})\n.end\n"
        )
    };
    for (meter, element, reading) in [
        ("cmeter", "c1 in 0 3", 3.0),
        ("lmeter", "l1 in 0 3", 1.0 / (1.0 / 1.0e12 + 1.0 / 3.0)),
    ] {
        near(op_out(&deck(meter, element, "2")), 2.0 * reading, 1.0e-12);
        let error = Engine::default()
            .run_dc_op(&parse(&deck(meter, element, "1e308")))
            .expect_err("the product overflows")
            .to_string();
        assert!(
            error.to_ascii_lowercase().contains("'a1'") && error.contains("not a finite number"),
            "{error}"
        );
    }
}

#[test]
fn sidiode_conducts_through_its_on_resistance() {
    let (current, conductance) = drawn(
        "p 0",
        "sidiode(ron=1000 roff=1e12 vfwd=0 vrev=1e30 ilimit=1e30 revilimit=1e30 epsilon=0 \
         revepsilon=0 rrev=0)",
        "",
        5.0,
    );
    near(current, 5.0e-3, 1.0e-15);
    near(conductance, 1.0e-3, 1.0e-15);
}

/// Forward of zero a zener is a diode of its saturation current beside the
/// leakage it has at its breakdown voltage.
#[test]
fn a_forward_zener_is_a_diode_beside_its_leakage() {
    let (current, conductance) = drawn("p 0", "zener(v_breakdown=5)", "", 0.1);
    let forward = 1.0e-12 * (0.1 / 0.026_f64).exp();
    near(current, forward - 1.0e-12 + 1.0e-6 / 5.0 * 0.1, 1.0e-18);
    near(conductance, forward / 0.026 + 1.0e-6 / 5.0, 1.0e-18);
}

/// `core` in its table mode: at `H = 6.4/4` the flux rises by the table's
/// second slope, 3, times the area over the length.
#[test]
fn a_tabled_core_passes_its_flux_at_the_slope_of_its_table() {
    let (flux, slope) = drawn(
        "p 0",
        "core(h_array=[0 1 2] b_array=[0 2 5] area=2 length=4 mode=1 input_domain=0.1 \
         fraction=false)",
        "",
        6.4,
    );
    near(flux, 7.6, 1.0e-14);
    near(slope, 1.5, 1.0e-15);
}

/// `lcouple` turns a core into an inductor: two turns on the core above, whose
/// flux rises by 1.5 for each ampere-turn there, are `2^2 * 1.5` H. The bias
/// puts 6.4 ampere-turns on it, and at 1 rad/s an ampere takes 6 V.
#[test]
fn a_winding_on_a_tabled_core_is_an_inductor_of_its_turns_squared() {
    let netlist = parse(
        "* winding\ni1 0 out dc 3.2 ac 1\na1 (out 0) (mm 0) wind\n\
         .model wind lcouple(num_turns=2)\na2 (mm 0) iron\n\
         .model iron core(h_array=[0 1 2] b_array=[0 2 5] area=2 length=4 mode=1 \
         input_domain=0.1 fraction=false)\n.end\n",
    );
    let points = Engine::default()
        .run_ac(&netlist, &[1.0 / std::f64::consts::TAU])
        .expect("the winding solves in AC");
    let out = points[0].voltages[node(&points[0].node_names, "out")];
    near(out.re, 0.0, 1.0e-14);
    near(out.im, 6.0, 1.0e-14);
}

/// Under a constant voltage a memristor's resistance climbs at `beta` times
/// it: from 100 ohm by 8 ohm a second at 4 V. The resistance is a straight
/// line in time, which every integration method follows exactly, so what is
/// left is Newton's tolerance on the state, a part in a thousand of the
/// 4 ohm it moves.
#[test]
fn a_memristors_resistance_climbs_with_the_voltage_across_it() {
    let deck = "* memristor\nv1 p 0 dc 4\nhsense out 0 v1 -1\na1 p 0 law\n\
                .model law memristor(rmin=10 rmax=1000 rinit=100 alpha=0 beta=2 vt=0)\n.end\n";
    let wave = wave(deck, 0.5, 0.01);
    let (last, _) = *wave.last().expect("a point");
    near(last, 0.5, 1.0e-12);
    for (time, current) in wave {
        near(4.0 / current, 100.0 + 8.0 * time, 4.0e-3);
    }
}

/// How far a run may start from the closed form of a state whose second
/// derivative is at most `curvature`, when its first step is `first`.
///
/// A backward Euler step is out by half its length squared times the
/// curvature. The trapezoidal rule takes the first two steps so.
///
/// Gear takes the first alone. Every later step, `r` times as long as the one
/// before it, passes on `r^2 / (1 + 2 r)` of the miss before it, at most 4/5
/// where a step is twice the last, so the misses add up to at most five times
/// the first.
fn start_error(method: &str, first: f64, curvature: f64) -> f64 {
    let backward_euler = 0.5 * first * first * curvature;
    match method {
        "trap" => 2.0 * backward_euler,
        _ => 5.0 * backward_euler,
    }
}

/// `int` starts from its initial output and adds the integral of its input: a
/// ramp from 2 to 4 over a quarter of a second adds 0.75, along
/// `1 + 2 t + 4 t^2`. Both methods are exact for a parabola, so all that is
/// left is what the start of the run is out by, and rounding.
#[test]
fn int_adds_the_integral_of_its_input_to_its_initial_output() {
    let step = 1.0e-3;
    for method in ["trap", "gear"] {
        let deck = format!(
            "* int\n.options method={method}\nv1 n 0 pwl(0 2 0.25 4)\na1 n out law\n\
             .model law int(gain=1 out_ic=1 out_lower_limit=-10 out_upper_limit=10 \
             limit_range=1e-6)\nrload out 0 1\n.end\n"
        );
        let wave = wave(&deck, 0.25, step);
        assert_eq!(wave[0], (0.0, 1.0));
        let bound = start_error(method, wave[1].0, 8.0) + 1.0e-14;
        for (time, value) in wave {
            near(value, 1.0 + 2.0 * time + 4.0 * time * time, bound);
        }
    }
}

/// `d_dt` of a ramp of 2 V in 1 ns, times 1 ns, is 2 V over its offset. Both
/// methods differentiate a straight line exactly, so what is left is rounding:
/// the last bit of 3 V over the shortest step, twice for each of the two
/// voltages the trapezoidal rule takes its slope from.
#[test]
fn d_dt_is_its_gain_times_the_slope_of_its_input() {
    for method in ["trap", "gear"] {
        let deck = format!(
            "* d_dt\n.options method={method}\nv1 n 0 pwl(0 1 1n 1 2n 3 3n 3)\na1 n out law\n\
             .model law d_dt(gain=1e-9 out_offset=0.5 out_lower_limit=-10 out_upper_limit=10 \
             limit_range=1e-6)\nrload out 0 1\n.end\n"
        );
        let wave = wave(&deck, 3.0e-9, 2.0e-11);
        assert_eq!(
            wave[0].1, 0.0,
            "no slope and no offset at the initial point"
        );
        let inside: Vec<_> = wave
            .windows(2)
            .filter(|pair| pair[0].0 >= 1.0e-9 && pair[1].0 < 2.0e-9)
            .collect();
        assert!(inside.len() > 40, "{wave:?}");
        let shortest = inside
            .iter()
            .map(|pair| pair[1].0 - pair[0].0)
            .fold(f64::INFINITY, f64::min);
        for pair in inside {
            near(pair[1].1, 2.5, 4.0 * 3.0 * f64::EPSILON * 1.0e-9 / shortest);
        }
    }
}

/// The step response of `s / (s^2 + s + 1)` from the integrator states
/// `int_ic`: with `x'' + x' + x = 1`, the output is `x'`, from `x' = 0.2` and
/// `x = 0.4`. Neither the states' second nor their third derivatives pass 1
/// here. Over a run of
/// length `T` in steps of `h` the trapezoidal rule is out by up to
/// `h^2 T / 12` times the third derivative and the two-step Gear formula by
/// `h^2 T / 3` times it, beside what the start of the run is out by.
#[test]
fn s_xfer_runs_a_second_order_response_from_its_integrator_states() {
    let step = 1.0e-3;
    let stop = 3.0;
    let omega = 0.75_f64.sqrt();
    let (a, b) = (0.4 - 1.0, (0.2 + 0.5 * (0.4 - 1.0)) / omega);
    for (method, share) in [("trap", 12.0), ("gear", 3.0)] {
        let deck = format!(
            "* s_xfer\n.options method={method}\nv1 n 0 dc 1\na1 n out law\n\
             .model law s_xfer(gain=1 num_coeff=[1 0] den_coeff=[1 1 1] int_ic=[0.2 0.4])\n\
             rload out 0 1\n.end\n"
        );
        let wave = wave(&deck, stop, step);
        let bound = step * step * stop / share + start_error(method, wave[1].0, 1.0);
        for (time, value) in wave {
            let (sin, cos) = (omega * time).sin_cos();
            let decay = (-0.5 * time).exp();
            let expected = decay * ((omega * b - 0.5 * a) * cos - (omega * a + 0.5 * b) * sin);
            near(value, expected, bound);
        }
    }
}

/// A linear deck is solved at each step in one solve, whatever the guess it
/// starts from, and in a second only to find that a guess which was out has
/// nothing left to move. A law whose derivative is out leaves part of the miss
/// at each solve and takes a third. The input is a sine of some 40 steps a
/// cycle, so the guess for most steps is out by more than Newton's tolerance.
/// `s_xfer` is built of linear elements alone and never needs the second.
#[test]
fn the_linear_laws_solve_each_step_as_a_linear_deck_does() {
    for (law, most) in [
        (
            "int(gain=1e3 out_ic=1 out_lower_limit=-1e3 out_upper_limit=1e3 limit_range=1e-6)",
            2,
        ),
        (
            "d_dt(gain=1 out_offset=0 out_lower_limit=-1e3 out_upper_limit=1e3 limit_range=1e-6)",
            2,
        ),
        (
            "s_xfer(gain=1 num_coeff=[1 0] den_coeff=[1 1 1] int_ic=[0.2 0.4])",
            1,
        ),
    ] {
        for method in ["trap", "gear"] {
            let netlist = parse(&format!(
                "* law\n.options method={method}\nv1 n 0 sin(0 0.7 100)\na1 n out law\n\
                 .model law {law}\nrload out 0 1\n.end\n"
            ));
            let engine = Engine::default();
            engine.run_dc_op(&netlist).expect("the operating point");
            let before = engine.convergence_quality().total_iterations;
            let run = engine
                .run_tran(&netlist, 0.25, 1.0e-3)
                .expect("the transient runs");
            let quality = engine.convergence_quality();
            let tries = run.time.len() - 1 + quality.lte_rejections + quality.timestep_reductions;
            let solves = quality.total_iterations - before;
            assert!(tries >= 250, "{law}: {tries} steps");
            assert!(
                (tries..=most * tries).contains(&solves),
                "{law} by {method}: {solves} solves for {tries} steps"
            );
        }
    }
}
