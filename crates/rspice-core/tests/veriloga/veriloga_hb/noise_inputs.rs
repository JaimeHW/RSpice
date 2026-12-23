//! Periodic noise of a runtime module whose noise process enters the input of
//! an operator with state, held to a closed form.
//!
//! Each module writes `w = white_noise(S0)` and drives the current
//!
//! ```text
//! G·(l(θ)·y + d·w),    y = H·w,    l(θ) = 1 + b·(cos θ + sin θ),  θ = 2π·f0·t
//! ```
//!
//! into `1/G` = 1 kOhm at `a`, `H` the operator it is after. The part of `w` at the
//! frequency `f - n·f0` reaches the output at `f` through
//! `l_n·H(f - n·f0) + d·δ_n0`, with `l_0 = 1` and `|l_±1|² = b²/2`, and the
//! parts at different frequencies are independent, so the density at `f` is
//!
//! ```text
//! m·S0·(|H(f) + d|² + b²/2·(|H(f - f0)|² + |H(f + f0)|²))
//! ```
//!
//! for `m` copies in parallel. Frequencies below are in units of `f0`.
//!
//! Allowance: the orbit and the response are linear solves whose entries
//! span `1e-9` to `1`, so rounding leaves at most about `1e6` units of the
//! last place, `1e-10`, and the two terms of a sum here cancel to a tenth at
//! most; every value is held to `1e-9` of the closed form.

use super::{Engine, HbConfig, Netlist, SimulationConfig, pnoise_by_sideband, write_model};
use num_complex::Complex64;
use rspice_core::NoAbort;
use std::f64::consts::PI;

const S0: f64 = 1.0e-12;
const B: f64 = 0.3;

/// `s` carries `sin θ` and `c` carries `cos θ`; `statements` set `y`, and
/// `current` is the current into `a`, in milliamperes.
fn deck(name: &str, statements: &str, current: &str, copies: u32) -> (String, String) {
    let path = write_model(
        name,
        &format!(
            "`include \"constants.vams\"\n\
             `include \"disciplines.vams\"\n\
             module {name}(s, c, a);\n\
             inout s, c, a;\n\
             electrical s, c, a;\n\
             real w, y, z, l;\n\
             analog begin\n\
             w = white_noise({S0:e}, \"n\");\n\
             l = 1.0 + {B} * (V(c) + V(s));\n\
             {statements}\n\
             I(a) <+ 1.0e-3 * ({current});\n\
             end\n\
             endmodule\n"
        ),
    );
    let deck = format!(
        "* noise inside the input of an operator\n\
         V1 s 0 DC 0 SIN(0 1 1meg)\n\
         V2 c 0 DC 0 SIN(0 1 1meg 0 0 90)\n\
         RL a 0 1k\n\
         XN s c a {name} m={copies}\n\
         .va \"{path}\" {name}\n\
         .end\n"
    );
    (path, deck)
}

fn assert_density(name: &str, value: f64, want: f64) {
    assert!(
        (value - want).abs() <= 1.0e-9 * want,
        "{name}: {value:e} V²/Hz against the closed form's {want:e}"
    );
}

type Response = fn(f64) -> Complex64;

/// `idt(2π·f0·x)`.
fn integral(f: f64) -> Complex64 {
    Complex64::new(0.0, -1.0 / f)
}

/// `ddt(x)/(2π·f0)`.
fn derivative(f: f64) -> Complex64 {
    Complex64::new(0.0, f)
}

/// A process enters the input of an `idt`, a `ddt`, an `absdelay`, a
/// `laplace_nd`, or one of them inside another, and reaches the output through
/// it from every sideband, by itself or beside a direct part of the same
/// process. The integral also carries the pump.
#[test]
fn noise_inside_an_operators_input_goes_through_the_operator() {
    let cases: [(&str, &str, &str, Response, f64); 8] = [
        (
            "va_into_idt",
            "y = idt(6.283185307179586e6 * (V(s) + w), 0.25);",
            "l * y",
            integral,
            0.0,
        ),
        (
            "va_into_idt_and_out",
            "y = idt(6.283185307179586e6 * (V(s) + w), 0.25);",
            "l * y + 0.5 * w",
            integral,
            0.5,
        ),
        (
            "va_into_ddt",
            "y = ddt(V(s) + w) / 6.283185307179586e6;",
            "l * y",
            derivative,
            0.0,
        ),
        // Only the noise is in the filter, and in the delay: the module's
        // equations have nothing to filter.
        (
            "va_into_laplace_alone",
            "y = laplace_nd(w, '{1.0}, '{1.0, 1.5915494309189535e-7});",
            "l * y + 0.5 * w",
            |f| Complex64::new(1.0, f).inv(),
            0.5,
        ),
        (
            "va_into_delay_alone",
            "y = absdelay(w, 2.5e-7);",
            "l * y + 0.5 * w",
            |f| Complex64::from_polar(1.0, -0.5 * PI * f),
            0.5,
        ),
        // A quarter of a period late.
        (
            "va_into_delay",
            "y = absdelay(V(s) + w, 2.5e-7);",
            "l * y + 0.5 * w",
            |f| Complex64::from_polar(1.0, -0.5 * PI * f),
            0.5,
        ),
        (
            "va_into_laplace",
            "y = laplace_nd(V(s) + w, '{1.0}, '{1.0, 1.5915494309189535e-7});",
            "l * y + 0.5 * w",
            |f| Complex64::new(1.0, f).inv(),
            0.5,
        ),
        (
            "va_into_nest",
            "z = idt(6.283185307179586e6 * (V(s) + w), 0.25); y = absdelay(z, 2.5e-7);",
            "l * y + 0.5 * w",
            |f| integral(f) * Complex64::from_polar(1.0, -0.5 * PI * f),
            0.5,
        ),
    ];
    for (name, statements, current, response, direct) in cases {
        for copies in [1, 3] {
            let (path, deck) = deck(name, statements, current, copies);
            for (sideband, noise) in (-2..=2).zip(pnoise_by_sideband(&deck, "xn", false)) {
                for (offset, &value) in [0.13, 0.37].into_iter().zip(&noise.device) {
                    let f = f64::from(sideband) + offset;
                    let folded = (response(f) + direct).norm_sqr()
                        + 0.5
                            * B
                            * B
                            * (response(f - 1.0).norm_sqr() + response(f + 1.0).norm_sqr());
                    let want = f64::from(copies) * S0 * folded;
                    assert_density(&format!("{name}, m = {copies}, at {f} f0"), value, want);
                }
            }
            let _ = std::fs::remove_file(path);
        }
    }
}

/// A `ddt` that only contributes a charge differentiates the noise in it at
/// the frequency of each output sideband: `ddt(l(θ)·w)/ω0` carries the part of
/// `w` at `f - n·f0` to `f` through `j·f·l_n`. Beside the integral of the same
/// process, `j·f + 1/(j·f)`, the two cancel at `f0`, which the wrong sign of
/// either would not.
#[test]
fn noise_inside_a_charge_is_differentiated_at_each_sideband() {
    for (name, statements, current, coupled, direct) in [
        (
            "va_into_charge",
            "",
            "ddt(1.5915494309189535e-7 * l * w)",
            0.5 * B * B,
            (|_| Complex64::ZERO) as Response,
        ),
        (
            "va_into_charge_and_idt",
            "y = idt(6.283185307179586e6 * (V(s) + w), 0.25);",
            "ddt(1.5915494309189535e-7 * w) + y",
            0.0,
            integral,
        ),
    ] {
        for shooting in [false, true] {
            // Shooting carries no integral of the module's.
            if shooting && !statements.is_empty() {
                continue;
            }
            let (path, deck) = deck(name, statements, current, 3);
            for (sideband, noise) in (-2..=2).zip(pnoise_by_sideband(&deck, "xn", shooting)) {
                for (offset, &value) in [0.13, 0.37].into_iter().zip(&noise.device) {
                    let f = f64::from(sideband) + offset;
                    let folded = (derivative(f) + direct(f)).norm_sqr() + 2.0 * coupled * f * f;
                    let want = 3.0 * S0 * folded;
                    let name = format!("{name}, shooting: {shooting}, at {f} f0");
                    assert_density(&name, value, want);
                }
            }
            let _ = std::fs::remove_file(path);
        }
    }
}

/// White frequency noise of an oscillator's phase: `sin(2π·idtmod(f0 + w))`
/// turns by `2π·φ`, `φ` the integral of `w`, so the density at `f` is
/// `S/4·(1/(f - f0)² + 1/(f + f0)²)`, and `m` copies have `m` times that. No
/// unknown moves such a phase. As a charge, `ddt(sin(2πφ))/ω0`, it is `f²`
/// times that.
#[test]
fn noise_inside_an_idtmod_is_a_random_walk_of_its_phase() {
    for (name, current, charge) in [
        ("va_into_idtmod", "sin(`M_TWO_PI * y)", false),
        (
            "va_into_idtmod_charge",
            "ddt(1.5915494309189535e-7 * sin(`M_TWO_PI * y))",
            true,
        ),
    ] {
        for copies in [1, 3] {
            let statement = "y = idtmod(1.0e6 + w, 0.25, 1.0);";
            let (path, deck) = deck(name, statement, current, copies);
            for (sideband, noise) in (-2..=2).zip(pnoise_by_sideband(&deck, "xn", false)) {
                for (offset, &value) in [0.13, 0.37].into_iter().zip(&noise.device) {
                    let f = f64::from(sideband) + offset;
                    let walk = 0.25e-12 * S0 * ((f - 1.0).powi(-2) + (f + 1.0).powi(-2));
                    let want = f64::from(copies) * walk * if charge { f * f } else { 1.0 };
                    assert_density(&format!("{name}, m = {copies}, at {f} f0"), value, want);
                }
            }
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Over a two-tone lattice the operator sees each output's own frequency:
/// the integral of the noise is `1/f²` there. A `ddt` that only contributes a
/// charge has no equation its noise could enter, and is refused by name.
#[test]
fn noise_inside_an_integral_over_a_two_tone_lattice() {
    use rspice_core::engine::QpssConfig;
    use rspice_core::netlist::AnalysisCommand;
    let run = |name: &str, statements: &str, current: &str| {
        let (path, deck) = deck(name, statements, current, 3);
        let deck = deck
            .replace("V1 s 0", "V3 s1 0 DC 0 SIN(0 0.5 1.3meg)\nV1 s s1")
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
        let result = engine.run_qpnoise_card_from_qpss_with_abort(
            &netlist,
            &card.expect("a .QPNOISE card"),
            &point,
            &NoAbort,
        );
        let _ = std::fs::remove_file(path);
        result
    };
    let name = "va_into_idt_qp";
    let result = run(
        name,
        "y = idt(6.283185307179586e6 * (V(s) + w), 0.25);",
        "y",
    )
    .unwrap_or_else(|error| panic!("QPNOISE must run: {error}"));
    // The load's own 4kT/R is beside the module's noise.
    let load = 4.0 * 1.380649e-23 * 300.15 * 1.0e3;
    assert_eq!(result.total_covariances.len(), 2);
    for (offset, covariance) in [0.13, 0.37].into_iter().zip(&result.total_covariances) {
        for (output, tone) in [0.0, 1.0, 0.3].into_iter().enumerate() {
            let f = tone + offset;
            let want = 3.0 * S0 / (f * f) + load;
            let value = covariance.values[output * covariance.outputs + output].re;
            assert_density(&format!("{name} at {f} f0"), value, want);
        }
    }
    let error = run("va_into_charge_qp", "", "ddt(1.0e-7 * w) + V(s)")
        .map(drop)
        .expect_err("a lattice has no rate for the charge")
        .to_string();
    assert!(
        error.contains("varies with frequency") && error.to_lowercase().contains("xn"),
        "{error}"
    );
}

/// A noise process that moves an operator's delay would move what the solve
/// holds, and is refused by module.
#[test]
fn noise_that_moves_a_delay_is_refused() {
    let (path, deck) = deck(
        "va_into_delay_time",
        "y = absdelay(V(s), 2.5e-7 * (1.0 + 1.0e-3 * w), 1.0e-6);",
        "y",
        1,
    );
    let netlist = Netlist::parse(&deck).expect("parse");
    let engine = Engine::new(SimulationConfig::default());
    let error = engine
        .run_hb(&netlist, HbConfig::new(1.0e6).with_harmonics(4))
        .and_then(|hb| {
            engine.run_pnoise_from_hb_request_with_abort(
                &netlist,
                &rspice_core::engine::PeriodicNoiseRequest {
                    sampling: None,
                    offsets: &[1.3e5],
                    output_node: "a",
                    output_ref: None,
                    input_source: None,
                    max_sideband: 2,
                    sidebands: rspice_core::engine::PeriodicNoiseSidebands {
                        input: 0,
                        output: 0,
                    },
                },
                &hb.operating_point,
                &NoAbort,
            )
        })
        .map(drop)
        .expect_err("the solve holds the delay")
        .to_string();
    let _ = std::fs::remove_file(path);
    assert!(error.contains("delay"), "{error}");
}
