//! Periodic noise of a runtime module whose noise power or gain reads the
//! output of an operator with state, held to a closed form.
//!
//! Each module drives a white noise current into 1 kOhm at `x` and couples
//! `V(x)` into another 1 kOhm at `a` through a gain that varies over the
//! period, `l(θ) = 1 + b·(cos θ + sin θ)`, `θ = 2π·f0·t`. The circuit is
//! memoryless and linear in the noise, so the noise at `a` is white with the
//! intensity `R²·s(θ)·l(θ)²`, `s` the intensity of the current, and the
//! one-sided density periodic noise reports at every output sideband is its
//! mean over the period.
//!
//! With `s = S0·(p0 + pc·cos θ + ps·sin θ + p2·sin 2θ)` and
//! `l² = 1 + b² + 2b·(cos θ + sin θ) + b²·sin 2θ`, that mean is
//!
//! ```text
//! S0·R²·(p0·(1 + b²) + b·(pc + ps) + b²·p2/2)
//! ```
//!
//! so an operator read at its operating point, or at the wrong instant of
//! the period, moves the answer: only `p0` survives the first, and a shift
//! by `δ` turns `pc·cos θ` into `pc·cos(θ − δ)`.
//!
//! Allowance: the orbit and the response are linear solves whose entries
//! span `1e-9` to `1e-3`, so rounding leaves at most about `1e6` units of the
//! last place, `1e-10`; every value is held to `1e-9` of the closed form.

use super::{Engine, HbConfig, Netlist, SimulationConfig, pnoise_by_sideband, write_model};
use rspice_core::NoAbort;
use rspice_core::engine::{PeriodicNoiseRequest, PeriodicNoiseSidebands};

/// The intensity scale of every module's noise current, A²/Hz.
const S0: f64 = 1.0e-20;
/// `b` in the coupling `l(θ)`.
const B: f64 = 0.3;

/// The harmonic content `[p0, pc, ps, p2]` of an intensity.
type Intensity = [f64; 4];

fn expected([p0, pc, ps, p2]: Intensity) -> f64 {
    S0 * 1.0e6 * (p0 * (1.0 + B * B) + B * (pc + ps) + 0.5 * B * B * p2)
}

/// A module of four nodes: `s` carries `sin θ`, `c` carries `cos θ`.
/// `statements` run first, `noise` is the current's noise function, and
/// `carrier` is `cos θ + sin θ` as the module reads it.
fn module(name: &str, statements: &str, noise: &str, carrier: &str) -> (String, String) {
    let path = write_model(
        name,
        &format!(
            "`include \"disciplines.vams\"\n\
             module {name}(s, c, x, a);\n\
             inout s, c, x, a;\n\
             electrical s, c, x, a;\n\
             real y, z;\n\
             analog begin\n\
             {statements}\n\
             I(x) <+ V(x) / 1.0e3;\n\
             I(x) <+ {noise};\n\
             I(a) <+ (V(a) - (1.0 + {B} * ({carrier})) * V(x)) / 1.0e3;\n\
             end\n\
             endmodule\n"
        ),
    );
    let deck = format!(
        "* noise that reads an operator over the period\n\
         V1 s 0 DC 0 SIN(0 1 1meg)\n\
         V2 c 0 DC 0 SIN(0 1 1meg 0 0 90)\n\
         XN s c x a {name}\n\
         .va \"{path}\" {name}\n\
         .end\n"
    );
    (path, deck)
}

fn assert_folds(name: &str, deck: &str, shooting: bool, intensity: Intensity) {
    let want = expected(intensity);
    for (sideband, noise) in (-2..=2).zip(pnoise_by_sideband(deck, "xn", shooting)) {
        for (offset, &value) in [0.13, 0.37].iter().zip(&noise.device) {
            assert!(
                (value - want).abs() <= 1.0e-9 * want,
                "{name}, shooting: {shooting}, sideband {sideband}, offset {offset} f0: \
                 {value:e} V²/Hz against the closed form's {want:e}"
            );
        }
    }
}

/// The driven circuit's `cos θ + sin θ`.
const DRIVEN: &str = "V(c) + V(s)";
/// `θ` advanced a quarter turn from the start, by a module that integrates
/// its own frequency.
const PHASE: &str = "y = 6.283185307179586 * idtmod(1.0e6, 0.25, 1.0);";
const OWN: &str = "cos(y) + sin(y)";
/// `y = 1.25 − cos θ`: the integral of `ω·sin θ` from its initial condition
/// 0.25 at `θ = 0`. The module's own equation reads it.
const INTEGRAL: &str = "y = idt(6.283185307179586e6 * V(s), 0.25); I(s) <+ 1.0e-9 * y;";
/// `y = cos θ`, a derivative only the noise reads.
const DERIVATIVE: &str = "y = ddt(V(s)) / 6.283185307179586e6;";

/// The power of a noise process follows the value an `idt`, an `idtmod`, a
/// `ddt`, an `absdelay` or a `laplace_nd` has at each instant of the period: a
/// `ddt` only the noise reads, one whose charge the module also contributes,
/// one that differentiates a function of another, an integral, and a delay and
/// a filter that only the noise reads, from a variable and inside its call.
#[test]
fn a_noise_power_reads_each_operator_over_the_period() {
    let charge = "y = ddt(1.0e-9 * V(s)); I(s) <+ y; y = y / 6.283185307179586e-3;";
    // z = d(cos²θ)/dθ = −sin 2θ. The module's own equation reads `y`.
    let nested = "y = ddt(V(s)) / 6.283185307179586e6; I(s) <+ 1.0e-9 * y; \
                  z = ddt(y * y) / 6.283185307179586e6;";
    // A quarter period late, sin θ is −cos θ.
    let delay = "y = -absdelay(V(s), 2.5e-7);";
    // H(j·ω0) = 1/(1 + j), which leaves (sin θ − cos θ)/2 of sin θ.
    let filter = "y = laplace_nd(V(s), '{1.0}, '{1.0, 1.5915494309189535e-7});";
    for (name, statements, power, carrier, intensity) in [
        (
            "va_power_idt",
            INTEGRAL,
            "2.0 + y",
            DRIVEN,
            [3.25, -1.0, 0.0, 0.0],
        ),
        (
            "va_power_idtmod",
            PHASE,
            "2.0 + cos(y)",
            OWN,
            [2.0, 1.0, 0.0, 0.0],
        ),
        (
            "va_power_ddt",
            DERIVATIVE,
            "2.0 + y",
            DRIVEN,
            [2.0, 1.0, 0.0, 0.0],
        ),
        (
            "va_power_charge",
            charge,
            "2.0 + y",
            DRIVEN,
            [2.0, 1.0, 0.0, 0.0],
        ),
        (
            "va_power_nested",
            nested,
            "2.0 + z",
            DRIVEN,
            [2.0, 0.0, 0.0, -1.0],
        ),
        (
            "va_power_delay",
            delay,
            "2.0 + y",
            DRIVEN,
            [2.0, 1.0, 0.0, 0.0],
        ),
        (
            "va_power_delay_in_the_call",
            "",
            "2.0 - absdelay(V(s), 2.5e-7)",
            DRIVEN,
            [2.0, 1.0, 0.0, 0.0],
        ),
        (
            "va_power_laplace",
            filter,
            "2.0 + 2.0 * V(s) - 2.0 * y",
            DRIVEN,
            [2.0, 1.0, 1.0, 0.0],
        ),
        // Half a period late, −cos θ is cos θ.
        (
            "va_power_nested_delays",
            "y = absdelay(V(s), 2.5e-7); z = absdelay(y, 5.0e-7);",
            "2.0 + z",
            DRIVEN,
            [2.0, 1.0, 0.0, 0.0],
        ),
    ] {
        let noise = format!("white_noise({S0:e} * ({power}), \"n\")");
        let (path, deck) = module(name, statements, &noise, carrier);
        assert_folds(name, &deck, false, intensity);
        let _ = std::fs::remove_file(path);
    }
}

/// The gain a process reaches its branch through follows the same operators:
/// a gain `g(θ)` gives the intensity `S0·g²`. With `g = 0.25 ± cos θ` that is
/// `S0·(0.0625 + 1/2 ± 0.5·cos θ + cos(2θ)/2)`, and `cos 2θ` has no part in
/// `l²`. The integral's gain is `1.25 − cos θ`. At its operating-point value
/// the `ddt` leaves a gain of 0.25.
#[test]
fn a_noise_gain_reads_each_operator_over_the_period() {
    // A quarter period late, sin θ is −cos θ.
    let delay = "y = -absdelay(V(s), 2.5e-7);";
    for (name, statements, gain, carrier, intensity) in [
        (
            "va_gain_idt",
            INTEGRAL,
            "y",
            DRIVEN,
            [2.0625, -2.5, 0.0, 0.0],
        ),
        (
            "va_gain_idtmod",
            PHASE,
            "(0.25 + cos(y))",
            OWN,
            [0.5625, 0.5, 0.0, 0.0],
        ),
        (
            "va_gain_ddt",
            DERIVATIVE,
            "(0.25 + y)",
            DRIVEN,
            [0.5625, 0.5, 0.0, 0.0],
        ),
        (
            "va_gain_delay",
            delay,
            "(0.25 + y)",
            DRIVEN,
            [0.5625, 0.5, 0.0, 0.0],
        ),
    ] {
        let noise = format!("{gain} * white_noise({S0:e}, \"n\")");
        let (path, deck) = module(name, statements, &noise, carrier);
        assert_folds(name, &deck, false, intensity);
        let _ = std::fs::remove_file(path);
    }
}

/// On shooting's carrier a module may keep only the charges it contributes,
/// and the noise that reads such a charge's rate follows it over the period.
#[test]
fn a_noise_power_reads_a_charge_rate_on_the_shooting_carrier() {
    let charge = "y = ddt(1.0e-9 * V(s)); I(s) <+ y; y = y / 6.283185307179586e-3;";
    let noise = format!("white_noise({S0:e} * (2.0 + y), \"n\")");
    let name = "va_power_charge_pss";
    let (path, deck) = module(name, charge, &noise, DRIVEN);
    assert_folds(name, &deck, true, [2.0, 1.0, 0.0, 0.0]);
    let _ = std::fs::remove_file(path);
}

/// Over a two-tone lattice the derivative follows each tone at its own rate.
/// With `s = sin θ1 + 0.5·sin θ2` at 1 MHz and 1.3 MHz, `ddt(V(s))/ω1` is
/// `cos θ1 + 0.65·cos θ2`; with `c = cos θ1 + cos θ2` and the coupling
/// `1 + b·V(c)`, whose square is `1 + b² + 2b·(cos θ1 + cos θ2)` and lines no
/// first power meets, the mean of `(2 + y)·l²` is `2·(1 + b²) + 1.65·b`.
#[test]
fn a_noise_power_reads_a_derivative_over_a_two_tone_lattice() {
    use rspice_core::engine::QpssConfig;
    use rspice_core::netlist::AnalysisCommand;
    let name = "va_power_ddt_qp";
    let noise = format!("white_noise({S0:e} * (2.0 + y), \"n\")");
    let (path, deck) = module(name, DERIVATIVE, &noise, "V(c)");
    let deck = deck
        .replace("V1 s 0", "V3 s1 0 DC 0 SIN(0 0.5 1.3meg)\nV1 s s1")
        .replace("V2 c 0", "V4 c1 0 DC 0 SIN(0 1 1.3meg 0 0 90)\nV2 c c1")
        .replace(
            ".end\n",
            ".QPSS 1meg 1.3meg HARMS=3\n\
             .QPNOISE LIN 2 130k 370k OUTS=((V(a),(0,0)),(V(a),(1,0)),(V(a),(-1,1)))\n.end\n",
        );
    let netlist = Netlist::parse(&deck).expect("parse");
    let (mut config, mut card) = (None, None);
    for analysis in &netlist.analyses {
        match analysis {
            AnalysisCommand::Qpss(qpss) => {
                config = Some(QpssConfig::from_qpss_card(qpss).expect("QPSS config"));
            }
            AnalysisCommand::Qpnoise(qpnoise) => card = Some(qpnoise.as_ref().clone()),
            _ => {}
        }
    }
    let engine = Engine::new(SimulationConfig::default());
    let point = engine
        .run_qpss_with_abort(&netlist, config.expect("a .QPSS card"), &NoAbort)
        .unwrap_or_else(|error| panic!("QPSS must run: {error}\n{deck}"));
    let result = engine
        .run_qpnoise_card_from_qpss_with_abort(
            &netlist,
            &card.expect("a .QPNOISE card"),
            &point,
            &NoAbort,
        )
        .unwrap_or_else(|error| panic!("QPNOISE must run: {error}\n{deck}"));
    let _ = std::fs::remove_file(path);
    let want = S0 * 1.0e6 * (2.0 * (1.0 + B * B) + 1.65 * B);
    assert_eq!(result.total_covariances.len(), 2);
    for covariance in &result.total_covariances {
        for output in 0..3 {
            let value = covariance.values[output * covariance.outputs + output].re;
            assert!(
                (value - want).abs() <= 1.0e-9 * want,
                "output {output}: {value:e} V²/Hz against the closed form's {want:e}"
            );
        }
    }
}

/// No periodic solver supplies the output of a `transition`, a `slew` or a
/// `zi_*` filter over the period. A noise power that read the settled value
/// there would be wrong, so the module is refused and the operator named.
#[test]
fn a_noise_power_that_reads_a_filter_no_solver_supplies_is_refused_by_name() {
    for (operator, statement) in [
        ("transition", "y = transition(V(s) > 0.0, 0.0, 1n, 1n);"),
        ("slew", "y = slew(V(s), 1.0e9, -1.0e9);"),
        ("zi", "y = zi_nd(V(s), '{1.0}, '{1.0}, 1n);"),
    ] {
        let name = format!("va_power_{operator}");
        let noise = format!("white_noise({S0:e} * (2.0 + y), \"n\")");
        let (path, deck) = module(&name, statement, &noise, DRIVEN);
        let netlist = Netlist::parse(&deck).expect("parse");
        let engine = Engine::new(SimulationConfig::default());
        let error = engine
            .run_hb(&netlist, HbConfig::new(1.0e6).with_harmonics(8))
            .and_then(|hb| {
                let request = PeriodicNoiseRequest {
                    sampling: None,
                    offsets: &[1.3e5],
                    output_node: "a",
                    output_ref: None,
                    input_source: None,
                    max_sideband: 4,
                    sidebands: PeriodicNoiseSidebands {
                        input: 0,
                        output: 0,
                    },
                };
                engine.run_pnoise_from_hb_request_with_abort(
                    &netlist,
                    &request,
                    &hb.operating_point,
                    &NoAbort,
                )
            })
            .map(drop)
            .expect_err("the noise cannot follow the filter")
            .to_string();
        let _ = std::fs::remove_file(path);
        assert!(
            error.contains(operator) && error.to_lowercase().contains("xn"),
            "{operator}: {error}"
        );
    }
}

/// Harmonic balance finds an integral's mean from the equations that read it.
/// With only a noise power reading it nothing fixes that mean, and the refusal
/// says so rather than blame the integral's input, which follows `V(s)`.
#[test]
fn an_integral_only_the_noise_reads_is_refused_for_what_it_is() {
    let (path, deck) = module(
        "va_power_unread_idt",
        "y = idt(6.283185307179586e6 * V(s), 0.25);",
        &format!("white_noise({S0:e} * (2.0 + y), \"w\")"),
        DRIVEN,
    );
    let netlist = Netlist::parse(&deck).expect("parse");
    let error = Engine::new(SimulationConfig::default())
        .run_hb(&netlist, HbConfig::new(1.0e6).with_harmonics(4))
        .map(drop)
        .expect_err("nothing fixes the integral's mean")
        .to_string();
    let _ = std::fs::remove_file(path);
    assert!(
        error.contains("only the module's noise reads it") && error.contains("idt"),
        "{error}"
    );
}
