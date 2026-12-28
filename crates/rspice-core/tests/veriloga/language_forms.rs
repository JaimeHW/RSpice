//! Verilog-A as the books and older libraries write it, against closed forms:
//! analog operators inside a genvar loop, contributions inside a loop bounded
//! by a parameter, brace lists as filter vectors, filter coefficients worked
//! out of parameters in a variable, integer constants times real operators,
//! a transport delay that lands a time point on each delayed corner, an
//! integrator reset by an assert, and a module's own AC stimulus.

use num_complex::Complex64;
use rspice_core::{Engine, Netlist};
use std::f64::consts::PI;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A module source on disk for one test, removed when the test ends.
struct Model(PathBuf);

impl Model {
    fn new(source: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "rspice_language_forms_{}_{}.va",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, source).expect("write the module");
        Self(path)
    }

    fn deck_path(&self) -> String {
        self.0.display().to_string().replace('\\', "/")
    }
}

impl Drop for Model {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn netlist(model: &Model, body: &str) -> Netlist {
    let deck = format!(
        "* language forms\n.va \"{}\"\n{body}.end\n",
        model.deck_path()
    );
    Netlist::parse(&deck).unwrap_or_else(|error| panic!("deck parses: {error}\n{deck}"))
}

/// The phasor of `node` at each frequency.
fn ac(netlist: &Netlist, frequencies: &[f64], node: &str) -> Vec<Complex64> {
    let results = Engine::default()
        .run_ac(netlist, frequencies)
        .unwrap_or_else(|error| panic!("the AC sweep solves: {error}"));
    results
        .iter()
        .map(|result| {
            let index = result
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case(node))
                .unwrap_or_else(|| panic!("node {node} in {:?}", result.node_names));
            result.voltages[index]
        })
        .collect()
}

fn assert_close(found: f64, expected: f64, tolerance: f64, what: &str) {
    assert!(
        (found - expected).abs() <= tolerance * expected.abs().max(1.0),
        "{what}: found {found}, expected {expected}"
    );
}

#[test]
fn function_array_identity_has_unity_dc_and_ac_gain() {
    let model = Model::new(
        r#"`include "disciplines.vams"
module identity(a,y); inout a,y; electrical a,y;
    analog function real f; input i; real i; real b[0:2];
        begin b[0]=i; f=b[0]; end
    endfunction
    analog V(y)<+f(V(a));
endmodule"#,
    );
    let deck = netlist(
        &model,
        "V1 a 0 dc 2 ac 1\nX1 a y identity\nRy y 0 1k\n.op\n",
    );
    let point = Engine::default().run_dc_op(&deck).unwrap();
    assert_close(point.try_voltage_named("y").unwrap(), 2., 1e-10, "DC");
    for gain in ac(&deck, &[1., 1e6], "y") {
        assert_close(gain.re, 1., 1e-10, "real gain");
        assert_close(gain.im, 0., 1e-10, "imaginary gain");
    }
}

/// A polynomial that takes its coefficients as an array: with 1k in series,
/// 1 - v = v + 2 v^2 gives v = (sqrt(3) - 1) / 2 and a total conductance of
/// 2 sqrt(3) mS. Its charge and its noise pass arrays too, one of them set by
/// digital code.
#[test]
fn array_arguments_match_hand_analysis_in_dc_ac_and_noise() {
    let model = Model::new(
        r#"`include "disciplines.vams"
module poly_load(p, n); inout p, n; electrical p, n;
    real c[0:2], q[0:2]; parameter real s[0:2] = '{1e-20, 0, 1e-20};
    analog function real poly; input a, x; real a[0:2], x; integer i;
        for (i = 2; i >= 0; i = i - 1) poly = poly * x + a[i];
    endfunction
    initial begin q[0] = 0; q[1] = 1e-9; q[2] = 2e-9; end
    analog begin
        c[0] = 0; c[1] = 1m; c[2] = 2m;
        I(p, n) <+ poly(c, V(p, n)) + ddt(poly(q, V(p, n)));
        I(p, n) <+ white_noise(poly(s, V(p, n)), "poly");
    end
endmodule"#,
    );
    let deck = netlist(
        &model,
        "V1 in 0 dc 1 ac 1\nR1 in a 1k\nX1 a 0 poly_load\n.op\n",
    );
    let voltage = (3_f64.sqrt() - 1.0) / 2.0;
    let conductance = 2e-3 * 3_f64.sqrt();
    let capacitance = 1e-9 * (1.0 + 4.0 * voltage);
    let engine = Engine::default();
    let point = engine.run_dc_op(&deck).unwrap();
    let found = point.try_voltage_named("a").unwrap();
    assert!((found - voltage).abs() < 1e-9, "DC: {found} for {voltage}");
    let frequencies = [1.0, 1e6];
    for (gain, frequency) in ac(&deck, &frequencies, "a").iter().zip(frequencies) {
        let expected = 1e-3 / Complex64::new(conductance, 2.0 * PI * frequency * capacitance);
        assert!(
            (gain - expected).norm() < 1e-8,
            "at {frequency} Hz: {gain} for {expected}"
        );
    }
    let node = engine
        .build_circuit(&deck)
        .unwrap()
        .get_node_by_name("a")
        .unwrap();
    let noise = engine.run_noise(&deck, node, &[1.0], 300.15).unwrap();
    let thermal = 4.0 * rspice_core::constants::K_BOLTZMANN * 300.15 * 1e-3;
    let expected = (thermal + 1e-20 * (1.0 + voltage * voltage)) / conductance.powi(2);
    let found = noise[0].output_noise_density;
    assert!(
        (found / expected - 1.0).abs() < 1e-6,
        "output noise: {found} for {expected}"
    );
}

/// The textbook RC ladder, one section per pass of a genvar loop with `ddt`
/// in its body, against the same ladder in R and C and against its ABCD
/// closed form.
#[test]
fn an_rc_ladder_in_a_genvar_loop_matches_the_ladder_in_r_and_c() {
    let model = Model::new(
        r#"`include "disciplines.vams"
module genvar_ladder(in, out);
  inout in, out; electrical in, out;
  parameter integer n = 4 from [1:64];
  parameter real r = 1k, c = 1p;
  electrical [0:n] w;
  genvar i;
  analog begin
    V(in, w[0]) <+ 0;
    for (i = 0; i < n; i = i + 1) begin
      I(w[i], w[i+1]) <+ V(w[i], w[i+1]) / r;
      I(w[i+1]) <+ ddt(c * V(w[i+1]));
    end
    V(w[n], out) <+ 0;
  end
endmodule
"#,
    );
    let deck = netlist(
        &model,
        "V1 in 0 dc 0 ac 1\nX1 in out genvar_ladder n=4 r=1k c=1p\n\
         R1 in a1 1k\nC1 a1 0 1p\nR2 a1 a2 1k\nC2 a2 0 1p\n\
         R3 a2 a3 1k\nC3 a3 0 1p\nR4 a3 a4 1k\nC4 a4 0 1p\n",
    );
    let frequencies = [1.0e7, 1.0e8];
    let module = ac(&deck, &frequencies, "out");
    let built_in = ac(&deck, &frequencies, "a4");
    for (index, frequency) in frequencies.iter().enumerate() {
        // Series R then shunt C, four times, open at the far end.
        let s = Complex64::new(0.0, 2.0 * PI * frequency);
        let (mut a, mut b, mut c, mut d) = (
            Complex64::new(1.0, 0.0),
            Complex64::new(0.0, 0.0),
            Complex64::new(0.0, 0.0),
            Complex64::new(1.0, 0.0),
        );
        for _ in 0..4 {
            (b, d) = (a * 1.0e3 + b, c * 1.0e3 + d);
            let y = s * 1.0e-12;
            (a, c) = (a + b * y, c + d * y);
        }
        let closed = 1.0 / a;
        for (found, what) in [(module[index], "module"), (built_in[index], "R and C")] {
            assert_close(
                found.re,
                closed.re,
                1e-9,
                &format!("{what} real part at {frequency}"),
            );
            assert_close(
                found.im,
                closed.im,
                1e-9,
                &format!("{what} imaginary part at {frequency}"),
            );
        }
    }
}

/// A Fourier-series square wave whose terms a loop bounded by a parameter
/// contributes to one branch; the source equals its series at every point.
#[test]
fn a_fourier_source_summed_in_a_parameter_bounded_loop_equals_its_series() {
    let model = Model::new(
        r#"`include "disciplines.vams"
`include "constants.vams"
module fourier_loop(out);
  inout out; electrical out;
  parameter integer nharm = 5 from [1:inf);
  parameter real f0 = 1e6;
  integer k;
  analog begin
    for (k = 1; k <= nharm; k = k + 2)
      V(out) <+ (4 / `M_PI) / k * sin(`M_TWO_PI * k * f0 * $abstime);
  end
endmodule
"#,
    );
    let deck = netlist(&model, "X1 out fourier_loop nharm=5\nR1 out 0 1k\n");
    let result = Engine::default()
        .run_tran(&deck, 1.0e-6, 5.0e-9)
        .expect("the transient solves");
    let index = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("node out");
    for (time, voltage) in result.time.iter().zip(&result.voltages[index]) {
        let series: f64 = [1.0, 3.0, 5.0]
            .iter()
            .map(|k| 4.0 / PI / k * (2.0 * PI * k * 1.0e6 * time).sin())
            .sum();
        assert_close(*voltage, series, 1e-9, &format!("V(out) at {time}"));
    }
}

#[test]
fn internal_integrators_refine_the_rc_step_without_a_charge_stamp() {
    for expression in [
        "idt(1e9*V(a,y), 0.0)",
        "1e9*idt(V(a,y), 0.0)",
        "idtmod(1e9*V(a,y), 0.0, 2.0)",
        "laplace_nd(V(a), '{1}, '{1,1n})",
    ] {
        let model = Model::new(&format!(
            "module lp(a,y); inout a,y; electrical a,y;\n\
             analog V(y) <+ {expression};\nendmodule"
        ));
        let run = |tol: f64| {
            let deck = netlist(
                &model,
                &format!(
                    "V1 a 0 1\nX1 a y lp\n.options method=trap reltol={tol}\n.tran 0.5n 5n 0 0.5n UIC\n"
                ),
            );
            let result = Engine::default().run_tran(&deck, 5e-9, 0.5e-9).unwrap();
            let y = result.try_voltage_waveform_named("y").unwrap();
            let error = result
                .time
                .iter()
                .zip(y.iter())
                .map(|(&t, &v)| (v + (-t * 1e9).exp_m1()).abs())
                .fold(0., f64::max);
            (result.time.len(), error)
        };
        let loose = run(1e-3);
        let tight = run(1e-6);
        assert!(
            tight.0 > loose.0 && tight.1 < 1e-4 && tight.1 < loose.1,
            "{expression}: loose {loose:?}, tight {tight:?}"
        );
    }
}

/// A 1 us low-pass driven by a unit step. A TRTOL of 7 leaves room for
/// epsilon to refine both the voltage LTE grid and the implicit ddt charge
/// grid.
#[test]
fn laplace_tolerance_controls_transient_accuracy_and_preserves_ac_gain() {
    use rspice_core::engine::SimulationConfig;
    use rspice_core::numerics::integration::IntegrationMethod;

    let run = |transfer: &str, operand: &str, settings: &str| {
        let model = Model::new(&format!(
            r#"nature FineOutput; units="V"; access=VF; abstol=1e-6; endnature
module lp(a,y); inout a,y; electrical a,y;
    parameter real eps = 1e-2;
    analog V(y) <+ laplace_nd({transfer}{operand});
endmodule"#
        ));
        let deck = netlist(
            &model,
            &format!(
                "V1 a 0 dc 0 ac 1 pulse(0 1 100n 1p 1p 10u 20u)\nX1 a y lp {settings}\nRy y 0 1k\n\
                 .options trtol=7\n"
            ),
        );
        let frequencies = [1e3, 1e6 / (2.0 * PI), 1e7];
        let gain = ac(&deck, &frequencies, "y");
        for (frequency, value) in frequencies.into_iter().zip(&gain) {
            let expected = Complex64::new(1.0, 2.0 * PI * frequency * 1e-6).inv();
            assert!((*value - expected).norm() < 1e-9, "{frequency}: {value}");
        }
        let result = Engine::new(SimulationConfig {
            integration_method: IntegrationMethod::BackwardEuler,
            transient_lte_abstol: Some(1e-3),
            transient_lte_reltol: Some(1e-4),
            ..Default::default()
        })
        .run_tran(&deck, 4.1e-6, 0.2e-6)
        .expect("step response");
        let y = result
            .node_names
            .iter()
            .position(|n| n.eq_ignore_ascii_case("y"))
            .unwrap();
        let mut max_error = 0.0_f64;
        for (&t, &actual) in result.time.iter().zip(&result.voltages[y]) {
            // The finite rise adds at most 1 ps / 1 us to the step error.
            let expected = 1.0 - (-(t - 100e-9).max(0.0) / 1e-6).exp();
            max_error = max_error.max((actual - expected).abs());
        }
        (result.time, max_error, gain)
    };
    // The second form has its integration constant and dynamic output
    // determined by feedback through the circuit equations.
    for transfer in ["V(a), '{1}, '{1,1u}", "V(a,y), '{1}, '{0,1u}"] {
        let (default_times, _, reference) = run(transfer, "", "");
        let (loose, loose_error, loose_gain) = run(transfer, ", eps", "");
        let (tight, tight_error, tight_gain) = run(transfer, ", eps", "eps=1e-6");
        let (nature, nature_error, nature_gain) = run(transfer, ", FineOutput", "");
        assert_eq!(nature, tight);
        assert_eq!(nature_error, tight_error);
        for gains in [loose_gain, tight_gain, nature_gain] {
            assert_eq!(gains, reference);
        }
        assert!(
            tight.len() > loose.len() && tight.len() > default_times.len(),
            "{transfer}: default {}, loose {}, tight {}",
            default_times.len(),
            loose.len(),
            tight.len()
        );
        assert!(
            tight_error < 0.003 && tight_error < loose_error * 0.5,
            "{transfer}: loose {loose_error:e}, tight {tight_error:e}"
        );
    }
}

/// Filter coefficients written the way pre-2.3 libraries write them: brace
/// lists, with the pole worked out of the parameters in a variable first. A
/// first-order low-pass is down 3 dB at its pole; a second-order one has
/// gain Q at its natural frequency.
#[test]
fn filter_coefficients_from_brace_lists_and_parameter_variables_set_the_poles() {
    let model = Model::new(
        r#"`include "disciplines.vams"
`include "constants.vams"
module legacy_filters(in, lp1, lp2);
  inout in, lp1, lp2; electrical in, lp1, lp2;
  parameter real gain = 1e5, gbw = 1e6;
  parameter real f0 = 1e6, q = 0.707;
  real fp, w0;
  analog begin
    fp = gbw / gain;
    w0 = `M_TWO_PI * f0;
    V(lp1) <+ laplace_nd(V(in), '{1.0}, '{1.0, 1.0 / (`M_TWO_PI * fp)});
    V(lp2) <+ laplace_nd(V(in), {1}, {1, 1 / (q * w0), 1 / (w0 * w0)});
  end
endmodule
"#,
    );
    let deck = netlist(
        &model,
        "V1 in 0 dc 1 ac 1\nX1 in lp1 lp2 legacy_filters\nR1 lp1 0 1k\nR2 lp2 0 1k\n",
    );
    // fp = gbw / gain = 10 Hz.
    let first = ac(&deck, &[10.0, 1.0e3], "lp1");
    assert_close(
        first[0].norm(),
        std::f64::consts::FRAC_1_SQRT_2,
        1e-9,
        "|H1| at fp",
    );
    assert_close(
        first[0].arg().to_degrees(),
        -45.0,
        1e-9,
        "phase of H1 at fp",
    );
    assert_close(
        first[1].norm(),
        1.0 / (1.0f64 + 1e4).sqrt(),
        1e-9,
        "|H1| at 100 fp",
    );
    let second = ac(&deck, &[1.0e6], "lp2");
    assert_close(second[0].norm(), 0.707, 1e-9, "|H2| at f0");
    assert_close(
        second[0].arg().to_degrees(),
        -90.0,
        1e-9,
        "phase of H2 at f0",
    );
}

/// `3*transition(...)` multiplies a real: the small-signal gain of
/// `3*transition(V(in)) + V(in)` is four on every route.
#[test]
fn an_integer_times_a_transition_is_real_in_small_signal() {
    let model = Model::new(
        r#"`include "disciplines.vams"
module integer_times_transition(in, out);
  inout in, out; electrical in, out;
  analog V(out) <+ 3 * transition(V(in), 0, 1n) + V(in);
endmodule
"#,
    );
    let deck = netlist(
        &model,
        "V1 in 0 dc 0 ac 1\nX1 in out integer_times_transition\nR1 out 0 1k\n",
    );
    let gain = ac(&deck, &[1.0e3], "out");
    assert_close(gain[0].re, 4.0, 1e-12, "small-signal gain");
    assert_close(gain[0].im, 0.0, 1e-12, "small-signal phase");
}

/// The value at `time` by straight lines between solved points, as `.meas`
/// reads it: where V(out) first rises through `level`.
fn rising_crossing(times: &[f64], values: &[f64], level: f64) -> f64 {
    times
        .windows(2)
        .zip(values.windows(2))
        .find(|(_, v)| v[0] < level && v[1] >= level)
        .map(|(t, v)| t[0] + (level - v[0]) * (t[1] - t[0]) / (v[1] - v[0]))
        .expect("the output rises through the level")
}

/// `absdelay` puts a time point on each corner of its delayed input: the
/// ramp of a pulse that starts at 100 ns and rises in 1 ns comes out between
/// time points at 200 ns and 201 ns, so its 50 % crossing reads 200.5 ns
/// whatever step the solver takes around it.
#[test]
fn an_absdelay_output_crosses_half_way_where_its_delayed_ramp_does() {
    let model = Model::new(
        r#"`include "disciplines.vams"
module transport(in, out);
  inout in, out; electrical in, out;
  parameter real td = 100n;
  analog V(out) <+ absdelay(V(in), td);
endmodule
"#,
    );
    let deck = netlist(
        &model,
        "V1 in 0 pulse(0 1 100n 1n 1n 300n 10u)
X1 in out transport td=100n
R1 out 0 1k
",
    );
    let result = Engine::default()
        .run_tran(&deck, 1.0e-6, 0.7e-9)
        .expect("the transient solves");
    let node = |name: &str| {
        result
            .node_names
            .iter()
            .position(|candidate| candidate.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("node {name}"))
    };
    let input = rising_crossing(&result.time, &result.voltages[node("in")], 0.5);
    let output = rising_crossing(&result.time, &result.voltages[node("out")], 0.5);
    for (found, expected, what) in [(input, 100.5e-9, "input"), (output, 200.5e-9, "output")] {
        assert!(
            (found / expected - 1.0).abs() < 1e-6,
            "{what} crosses 0.5 at {found}, expected {expected}"
        );
    }
    for corner in [200.0e-9, 201.0e-9] {
        assert!(
            result
                .time
                .iter()
                .any(|time| (time - corner).abs() <= 1e-9 * corner),
            "a time point at {corner}"
        );
    }
}

/// The value of `values` at `at`, by straight lines between solved points.
fn value_at(times: &[f64], values: &[f64], at: f64) -> f64 {
    let after = times
        .partition_point(|&time| time < at)
        .min(times.len() - 1);
    let before = after.saturating_sub(1);
    if after == before || times[after] == times[before] {
        return values[after];
    }
    values[before]
        + (values[after] - values[before]) * (at - times[before]) / (times[after] - times[before])
}

/// `idt(x, ic, assert)` with an assert that changes during the run: the
/// integral of a constant 1e6 V/s from 0.25 V, held at 0.25 V while a reset
/// pulse is high (401 ns to 601 ns, through 0.5 V at 400.5 ns and 601.5 ns)
/// and restarted from 0.25 V when it falls.
#[test]
fn an_idt_reset_by_a_changing_assert_restarts_from_its_initial_condition() {
    let model = Model::new(
        r#"`include "disciplines.vams"
module reset_integrator(in, rst, out);
  inout in, rst, out; electrical in, rst, out;
  analog V(out) <+ idt(1e6 * V(in), 0.25, V(rst) > 0.5);
endmodule
"#,
    );
    let deck = netlist(
        &model,
        "V1 in 0 dc 1\nV2 rst 0 pulse(0 1 0.4u 1n 1n 0.2u 10u)\n\
         X1 in rst out reset_integrator\nR1 out 0 1k\n",
    );
    let result = Engine::default()
        .run_tran(&deck, 1.0e-6, 5.0e-9)
        .expect("the transient solves");
    let out = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("node out");
    let at = |time: f64| value_at(&result.time, &result.voltages[out], time);
    // Before the reset, while it holds, and after it: the release is resolved
    // to the step taken through the falling edge, well under a nanosecond of
    // integral here.
    assert_close(at(0.39e-6), 0.64, 1e-9, "before the reset");
    assert_close(at(0.5e-6), 0.25, 1e-9, "while the reset holds");
    assert!(
        (at(1.0e-6) - (0.25 + 1.0e6 * (1.0e-6 - 601.5e-9))).abs() < 2e-3,
        "after the reset: {}",
        at(1.0e-6)
    );
}

/// Both timers fire at 400 ns. The second sees the new level and the
/// operator state reached by integrating the old level up to that instant.
/// Only the direct term of the high-pass filter sees the input jump.
#[test]
fn timer_sampling_keeps_the_incoming_operator_state() {
    let model = Model::new(
        r#"module sampling(sum,phase,diff,low,high,ramp,lag,held,now);
    inout sum,phase,diff,low,high,ramp,lag,held,now;
    electrical sum,phase,diff,low,high,ramp,lag,held,now;
    integer level;
    real a,b,c,d,e,f,g,h,va,vb,vc,vd,ve,vf,vg,vh,seen;
    analog begin
        @(initial_step) level=0;
        @(timer(400n)) level=1;
        a=idt(1e6*(1-level),0);
        b=idtmod(1e6*level,0,1);
        c=ddt(level)*1e-6;
        d=laplace_nd(level,{1},{1,1e-6});
        e=laplace_nd(level,{0,1e-6},{1,1e-6});
        f=slew(level,1e6);
        g=absdelay(level,100p);
        h=zi_nd(level,{1},{1},400n,0);
        @(timer(400n)) begin
            va=a; vb=b; vc=c; vd=d; ve=e; vf=f; vg=g; vh=h; seen=level;
            $discontinuity(-1);
        end
        V(sum)<+va; V(phase)<+vb; V(diff)<+vc; V(low)<+vd; V(high)<+ve;
        V(ramp)<+vf; V(lag)<+vg; V(held)<+vh; V(now)<+seen;
    end
endmodule"#,
    );
    let deck = netlist(
        &model,
        "X1 sum phase diff low high ramp lag held now sampling\n",
    );
    let result = Engine::default().run_tran(&deck, 2e-6, 100e-9).unwrap();
    for (node, expected) in [
        ("sum", 0.4),
        ("phase", 0.0),
        ("diff", 0.0),
        ("low", 0.0),
        ("high", 1.0),
        ("ramp", 0.0),
        ("lag", 0.0),
        ("held", 0.0),
        ("now", 1.0),
    ] {
        let index = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(node))
            .unwrap();
        assert_close(
            *result.voltages[index].last().unwrap(),
            expected,
            1e-9,
            node,
        );
    }
}

/// One integrator runs exactly while the other is held. Releasing either
/// must include none of the incoming interval, even in a same-time sample.
#[test]
fn timer_release_starts_the_integral_at_the_release_edge() {
    let model = Model::new(
        r#"module resetting(p,q,s);
    inout p,q,s; electrical p,q,s;
    integer reset;
    real up,down,held;
    analog begin
        @(initial_step) reset=0;
        @(timer(400n)) reset=1;
        @(timer(800n)) reset=0;
        up=idt(1e6,2.0,reset);
        down=idt(-1e6,0.5,!reset);
        @(timer(800n)) held=up;
        V(p)<+up; V(q)<+down; V(s)<+held;
    end
endmodule"#,
    );
    let deck = netlist(&model, "X1 p q s resetting\n");
    let result = Engine::default().run_tran(&deck, 2e-6, 100e-9).unwrap();
    let at = |node: &str, time: f64| {
        let index = result
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(node))
            .unwrap();
        value_at(&result.time, &result.voltages[index], time)
    };
    assert_close(at("p", 400e-9), 2.4, 1e-9, "first ramp");
    assert_close(at("p", 800e-9), 2.0, 1e-9, "held");
    assert_close(at("q", 800e-9), 0.1, 1e-9, "falling ramp");
    assert_close(at("p", 2e-6), 3.2, 1e-9, "restarted ramp");
    assert_close(at("s", 2e-6), 2.0, 1e-9, "sampled release");
}

#[test]
fn inverse_hyperbolic_gain_matches_dc_slope() {
    for (op, sign) in [("asinh", 1.0), ("acosh", -1.0)] {
        for scale in [10_f64, 1e200] {
            let model = Model::new(&format!(
                "module dut(a,p); inout a,p; electrical a,p;
                 analog V(p)<+{op}(V(a)*{scale:e}); endmodule"
            ));
            let deck = netlist(&model, "X1 a p dut\nVa a 0 DC 1.25 AC 1\nRp p 0 1k\n");
            let expected = (1.25_f64.powi(2) + sign * scale.recip().powi(2))
                .sqrt()
                .recip();
            let gains = ac(&deck, &[1.0, 10.0], "p");
            assert_eq!(gains.len(), 2);
            for gain in gains {
                assert!(
                    (gain - expected).norm() < 1e-8,
                    "{op} at {scale:e} returned {gain}"
                );
            }
        }
    }
}

#[test]
fn inline_ac_table_matches_temporary() {
    for (arg, pre) in [(r#"2+ac_stim("ac")"#, ""), ("t", r#"t=2+ac_stim("ac");"#)] {
        let model = Model::new(&format!(
            r#"module dut(p); inout p; electrical p; real t;
               analog begin {pre} V(p)<+$table_model({arg},"0 0;3 6"); end endmodule"#
        ));
        let deck = netlist(&model, "X1 p dut\nRp p 0 1k\n");
        let gains = ac(&deck, &[1.0, 10.0], "p");
        assert_eq!(gains.len(), 2);
        for gain in gains {
            assert!((gain - 2.0).norm() < 1e-8, "{arg} returned {gain}");
        }
        let dc = Engine::default().run_dc_op(&deck).unwrap();
        assert_close(dc.try_voltage_named("p").unwrap(), 4.0, 1e-10, "table bias");
        let tran = Engine::default().run_tran(&deck, 1e-6, 1e-7).unwrap();
        let p = tran
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("p"))
            .unwrap();
        assert!(!tran.voltages[p].is_empty());
        for &sample in &tran.voltages[p] {
            assert_close(sample, 4.0, 1e-10, "table in transient");
        }
    }
}

/// Cover all 144 compositions from the AC audit with independent analytic
/// transfers evaluated at both frequencies, including the imaginary parts.
#[test]
fn inline_ac_transfer_matches_closed_form() {
    const FREQ: [f64; 2] = [1.0, 10.0];
    let s = FREQ.map(|f| Complex64::new(0.0, 2.0 * PI * f));
    let unit = [Complex64::new(1.0, 0.0); 2];
    let mut cases = std::collections::HashSet::new();
    for (name, inner, bias, transfer) in [
        ("direct", "@", 2.0, unit),
        ("ddt", "ddt(@)", 0.0, s),
        ("idt", "idt(@,3)", 3.0, s.map(|s| 1.0 / s)),
        (
            "delay",
            "absdelay(@,0.025)",
            2.0,
            s.map(|s| (-0.025 * s).exp()),
        ),
        (
            "laplace",
            "laplace_nd(@,{1},{1,0.2})",
            2.0,
            s.map(|s| 1.0 / (1.0 + 0.2 * s)),
        ),
        (
            "delayderiv",
            "ddt(absdelay(@,0.025))",
            0.0,
            s.map(|s| s * (-0.025 * s).exp()),
        ),
        (
            "table",
            r#"$table_model(@,"0 0;3 6")"#,
            4.0,
            unit.map(|v| 2.0 * v),
        ),
        ("integral", "idt(ddt(@),0)", 0.0, unit),
        (
            "lapldiff",
            "laplace_nd(ddt(@),{1},{1,0.2})",
            0.0,
            s.map(|s| s / (1.0 + 0.2 * s)),
        ),
    ] {
        for (stim, input) in [(false, "V(a)"), (true, r#"(2+ac_stim("ac"))"#)] {
            let call = inner.replace('@', input);
            let external = if stim { 0.0 } else { 1.0 };
            for temporary in [false, true] {
                let (pre, value) = if temporary {
                    (format!("t={call};"), "t")
                } else {
                    (String::new(), call.as_str())
                };
                for (tag, outer, slope, feedthrough) in [
                    ("plain", "@", 1.0, 0.0),
                    ("nonlin", "(1+@)*(1+@)", 2.0 * (1.0 + bias), 0.0),
                    ("scale", "@*V(a)", 2.0, external * bias),
                    ("star", "(@)*(@)", 2.0 * bias, 0.0),
                ] {
                    let id = format!("{name}/{stim}/{temporary}/{tag}");
                    assert!(cases.insert(id.clone()), "duplicate {id}");
                    let rhs = outer.replace('@', &format!("({value})"));
                    let model = Model::new(&format!(
                        "module dut(a,y); inout a,y; electrical a,y; real t;
                         analog begin {pre} V(y)<+{rhs}; end endmodule"
                    ));
                    let deck = netlist(
                        &model,
                        &format!("X1 a y dut\nVa a 0 dc 2 ac {external}\nR1 y 0 1k\n"),
                    );
                    let gains = ac(&deck, &FREQ, "y");
                    assert_eq!(gains.len(), FREQ.len(), "{id}");
                    for (i, gain) in gains.into_iter().enumerate() {
                        let expected = slope * transfer[i] + feedthrough;
                        assert!(
                            (gain - expected).norm() < 1e-7 * expected.norm().max(1.0),
                            "{id} at {} Hz: {rhs} gave {gain}, expected {expected}",
                            FREQ[i]
                        );
                    }
                }
            }
        }
    }
    assert_eq!(cases.len(), 144);
}

/// `ac_stim` drives the AC sweep: magnitude one by default, the given
/// magnitude and phase (in radians) otherwise, into a potential or out of a
/// node as a current. It is zero in a transient run.
#[test]
fn an_ac_stim_drives_the_ac_sweep_and_nothing_else() {
    let model = Model::new(
        r#"`include "disciplines.vams"
module stimulus(o1, o2, o3);
  inout o1, o2, o3; electrical o1, o2, o3;
  analog begin
    V(o1) <+ ac_stim();
    V(o2) <+ ac_stim("ac", 2.0, 1.5707963267948966);
    I(o3) <+ ac_stim("ac", 1m);
  end
endmodule
"#,
    );
    let deck = netlist(
        &model,
        "X1 o1 o2 o3 stimulus\nR1 o1 0 1k\nR2 o2 0 1k\nR3 o3 0 1k\n",
    );
    let [o1, o2, o3] = ["o1", "o2", "o3"].map(|node| ac(&deck, &[1.0e3], node)[0]);
    for (found, expected, what) in [
        (o1, Complex64::new(1.0, 0.0), "the default stimulus"),
        (o2, Complex64::new(0.0, 2.0), "magnitude 2 at 90 degrees"),
        (o3, Complex64::new(-1.0, 0.0), "1 mA out of o3 into 1 kOhm"),
    ] {
        assert!((found - expected).norm() < 1e-12, "{what}: {found}");
    }
    let result = Engine::default()
        .run_tran(&deck, 1.0e-6, 1.0e-7)
        .expect("the transient solves");
    for voltages in &result.voltages {
        assert!(voltages.iter().all(|voltage| *voltage == 0.0));
    }
}

#[test]
fn opposing_ac_stimuli_leave_the_smaller_source_on_the_same_node() {
    let model = Model::new(
        r#"module drive(p,n); inout p,n; electrical p,n;
           parameter real gain=1;
           analog I(p,n)<+gain*ac_stim();
           endmodule"#,
    );
    for sources in [
        "X1 y 0 drive gain=1e100\nX2 y 0 drive gain=1m\nX3 0 y drive gain=1e100",
        "X1 y 0 drive gain=1e100\nX2 y 0 drive gain=1m\nI3 0 y AC 1e100",
        "I1 y 0 AC 1e100\nI2 y 0 AC 1m\nX3 0 y drive gain=1e100",
    ] {
        let deck = netlist(&model, &format!("{sources}\nRy y 0 1k\n"));
        for y in ac(&deck, &[1., 1e3, 1e6], "y") {
            assert!((y + 1.).norm() < 1e-12, "{sources}: {y}");
        }
    }
}

#[test]
fn mixed_ac_stimuli_add_to_runtime_and_external_sources_at_the_held_bias() {
    let analog = Model::new(
        r#"module plain(y); inout y; electrical y;
        analog I(y)<+ac_stim("ac", 1m); endmodule"#,
    );
    let mixed = Model::new(
        r#"`timescale 1ns/1ps
        module mixed(a,y,z); inout a,y,z; electrical a,y,z;
        parameter real mag=1m;
        integer d; initial d=0;
        real extra;
        analog begin
            @(initial_step("ac")) extra=0;
            @(final_step("ac")) extra=mag;
            I(y)<+V(a)*ac_stim("ac",mag) + V(a)*1m;
            V(z)<+ac_stim("ac",2,1.5707963267948966);
            I(y)<+ac_stim("ac",extra);
        end endmodule"#,
    );
    let deck = netlist(
        &mixed,
        &format!(
            ".va \"{}\" plain\nVa a 0 dc 2 ac 1\nX1 y plain\nX2 a y z mixed mag=2m\nRy y 0 1k\nRz z 0 1k\n",
            analog.deck_path()
        ),
    );
    let frequencies = [1.0, 10.0, 1e3, 2e3, 3e3, 4e3, 5e3, 1e5, 1e6];
    let y = ac(&deck, &frequencies, "y");
    for (i, value) in y.iter().enumerate() {
        let expected = if i + 1 == y.len() { -8.0 } else { -6.0 };
        assert!((*value - expected).norm() < 1e-12, "{i}: {value}");
    }
    for z in ac(&deck, &frequencies, "z") {
        assert!((z - Complex64::new(0., 2.)).norm() < 1e-12, "{z}");
    }
}

#[test]
fn noise_keeps_the_authored_ac_stim_separate_from_unit_transfer_and_psd() {
    use rspice_core::{NoAbort, SimulationConfig, config::NoiseReference};

    let model = Model::new(
        r#"module drive(p,n); inout p,n; electrical p,n;
           real gain, noise_only;
           analog begin
               @(initial_step("noise")) noise_only=1m;
               @(initial_step("ac")) gain=1m;
               @(final_step("ac")) gain=-1m;
               I(p,n)<+(gain+noise_only)*ac_stim();
           end
           endmodule"#,
    );
    let deck = netlist(
        &model,
        "Vin in 0 AC 1\nR1 in y 1k\nRy y 0 1k\nX1 0 y drive\n",
    );
    let frequencies = [10., 1e3];
    let signal = ac(&deck, &frequencies, "y");
    let mut psd = None;
    for reference in [NoiseReference::AcOutput, NoiseReference::UnitSource] {
        let engine = Engine::new(SimulationConfig {
            noise_reference: reference,
            ..Default::default()
        });
        let noise = engine
            .run_noise_named_with_input_source_and_abort(
                &deck,
                "y",
                None,
                "Vin",
                &frequencies,
                300.15,
                &NoAbort,
            )
            .unwrap();
        for (i, point) in noise.iter().enumerate() {
            let y = point
                .node_names
                .iter()
                .position(|n| n.eq_ignore_ascii_case("y"))
                .unwrap();
            let expected = if i == 0 { 1.0 } else { 0.0 };
            assert!((signal[i] - expected).norm() < 1e-12);
            assert!((point.voltages[y] - signal[i]).norm() < 1e-12);
            let gain = if reference == NoiseReference::AcOutput {
                expected
            } else {
                0.5
            };
            assert_eq!(point.input_referral_available(), gain != 0.);
            assert_close(point.input_gain_squared, gain * gain, 1e-12, "gain squared");
            assert!(point.output_noise_density > 0.);
            let baseline = *psd.get_or_insert(point.output_noise_density);
            assert_close(
                point.output_noise_density / baseline,
                1.,
                1e-12,
                "output PSD",
            );
            if gain != 0. {
                assert_close(
                    point.input_referred_density / baseline,
                    1. / (gain * gain),
                    1e-12,
                    "input PSD",
                );
            }
        }
    }
}

#[test]
fn a_noise_label_never_adds_a_phasor_to_an_external_ac_drive() {
    let frequencies = [1., 10.];
    for label in [
        "thermal",
        "$rspice$ac_stim$re$abc",
        "$rspice$ac_stim$im$abc",
    ] {
        let model = Model::new(&format!(
            r#"module dut(a,y); inout a,y; electrical a,y;
            analog V(y)<+V(a)+white_noise(1,"{label}"); endmodule"#
        ));
        let deck = netlist(&model, "Va a 0 DC 2 AC 1\nX1 a y dut\nRy y 0 1k\n");
        for gain in ac(&deck, &frequencies, "y") {
            assert!(
                (gain - Complex64::new(1., 0.)).norm() < 1e-12,
                "{label}: {gain}"
            );
        }
        let engine = Engine::default();
        let output = engine
            .build_circuit(&deck)
            .unwrap()
            .get_node_by_name("y")
            .unwrap();
        let noise = engine
            .run_noise(&deck, output, &frequencies, 300.15)
            .unwrap();
        assert_eq!(noise.len(), frequencies.len());
        for point in noise {
            assert!(
                (point.output_noise_density.sqrt() - 1.).abs() < 1e-12,
                "{label}"
            );
        }
    }
}
