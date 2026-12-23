//! `idtmod(x, ic, m, o)` in a behavioral source: the integral of `x` from
//! `ic`, wrapped into `[0, m)`, plus `o`. The forms and the values at time
//! zero are LTspice's.

use rspice_core::analysis::transient::TransientResult;
use rspice_core::engine::Engine;
use rspice_core::netlist::Netlist;

fn run(sources: &str) -> TransientResult {
    let deck = format!("Phases\n{sources}\nR1 a 0 1k\nV1 a 0 0\n.tran 10u 3m\n.end\n");
    let netlist = Netlist::parse(&deck).unwrap_or_else(|error| panic!("{sources}: {error}"));
    Engine::default()
        .run_tran(&netlist, 3e-3, 10e-6)
        .unwrap_or_else(|error| panic!("{sources}: {error}"))
}

/// `(form, integrand, initial value, modulus, offset)`.
#[test]
fn idtmod_is_the_integral_wrapped_into_a_turn() {
    let forms = [
        ("idtmod(1k, 0.2, 1)", 1e3, 0.2, 1.0, 0.0),
        ("idtmod(1k, 0.2, 1, -0.5)", 1e3, 0.2, 1.0, -0.5),
        ("idtmod(-1k, 0.2, 1)", -1e3, 0.2, 1.0, 0.0),
        ("idtmod(-1k, 0.2, 1, -0.5)", -1e3, 0.2, 1.0, -0.5),
        ("idtmod(1k, 1.7, 1)", 1e3, 1.7, 1.0, 0.0),
        ("idtmod(1k, -0.3, 1)", 1e3, -0.3, 1.0, 0.0),
        ("2*idtmod(1k, {start}, {turn}, 0.25)", 1e3, 0.1, 0.4, 0.25),
        ("idtmod(1k, temper/100, 1)", 1e3, 0.27, 1.0, 0.0),
    ];
    for (form, rate, initial, modulus, offset) in forms {
        let scale = if form.starts_with('2') { 2.0 } else { 1.0 };
        let result = run(&format!(
            ".param start=0.1 turn=0.4\nB1 y 0 V={form}\nRy y 0 1k"
        ));
        let phase = result.try_voltage_waveform_named("y").unwrap();
        // Each step's sum rounds by at most half a unit of a turn, and so
        // does each product of the closed form.
        let bound = result.time.len() as f64 * f64::EPSILON * scale * (1.0 + modulus);
        for (&time, &value) in result.time.iter().zip(phase.iter()) {
            let expected = (rate * time + initial).rem_euclid(modulus);
            let actual = value / scale - offset;
            assert!(
                (-bound..modulus + bound).contains(&actual),
                "{form}: {value}"
            );
            // A turn that closes a rounding early or late is the same phase.
            let apart = (actual - expected).rem_euclid(modulus);
            assert!(
                apart.min(modulus - apart) <= bound,
                "{form} at {time:e}: {actual} is not {expected}"
            );
        }
        assert!(
            (phase[0] - scale * (initial.rem_euclid(modulus) + offset)).abs() <= bound,
            "{form} starts at {}",
            phase[0]
        );
    }
}

/// The offset is any expression, added to the phase as it stands.
#[test]
fn the_offset_of_idtmod_may_move() {
    let result = run(
        "V2 b 0 PWL(0 0 3m 3)\nB1 y 0 V=idtmod(1k, 0, 1, V(b)*V(b))\nRy y 0 1k\n\
         B2 z 0 V=idtmod(1k, 0, 1)\nRz z 0 1k",
    );
    let wave = |name| result.try_voltage_waveform_named(name).unwrap();
    let (moved, phase, control) = (wave("y"), wave("z"), wave("b"));
    for index in 0..result.time.len() {
        let expected = phase[index] + control[index] * control[index];
        assert!((moved[index] - expected).abs() <= 1e-12 * (1.0 + expected.abs()));
    }
}

/// With no modulus, or one that is not positive, nothing wraps: `idtmod` is
/// `idt` to the last bit.
#[test]
fn idtmod_without_a_positive_modulus_is_idt() {
    for (form, integral) in [
        ("idtmod(1k+V(a))", "idt(1k+V(a))"),
        ("idtmod(1k, 0.2)", "idt(1k, 0.2)"),
        ("idtmod(1k, 0.2, 0)", "idt(1k, 0.2)"),
        ("idtmod(1k, 0.2, -1, 3)", "(idt(1k, 0.2)+(3))"),
    ] {
        let waves = [form, integral].map(|value| {
            let result = run(&format!("B1 y 0 V={value}\nRy y 0 1k"));
            let wave = result.try_voltage_waveform_named("y").unwrap().to_vec();
            (result.time, wave)
        });
        assert_eq!(waves[0], waves[1], "{form}");
    }
    let result = run(".param turn=-1\nB1 y 0 V=idtmod(1k, 0.2, {turn})\nRy y 0 1k");
    let last = *result
        .try_voltage_waveform_named("y")
        .unwrap()
        .last()
        .unwrap();
    assert!((last - 3.2).abs() < 1e-12, "{last}");
}

#[test]
fn an_idtmod_that_is_no_phase_is_refused_by_name() {
    for (card, reason) in [
        (
            "B1 y 0 V=idtmod(1k, V(a), 1)",
            "the initial value of idtmod() must be a number or an expression of parameters",
        ),
        (
            "B1 y 0 V=idtmod(1k, 0, 1+V(a))",
            "the modulus of idtmod() must be a number or an expression of parameters",
        ),
        (
            "B1 y 0 V=idtmod(1k, 0, 1+time)",
            "the modulus of idtmod() must be a number or an expression of parameters",
        ),
        (
            "B1 y 0 V=idtmod(1k, 0, 1, 0, 1)",
            "idtmod() takes 1 to 4 arguments, got 5",
        ),
        (
            "B1 y 0 V=idtmod(1k, 0, exp(1meg*temper))",
            "the modulus of idtmod() in behavioral source",
        ),
        (
            "C1 y 0 C={1u*(1+idtmod(V(a), 0, 1))}",
            "a capacitance cannot read idtmod()",
        ),
    ] {
        let deck = format!("Refused\nV1 a 0 0\n{card}\nRy y 0 1k\n.tran 10u 1m\n.end\n");
        let error = Netlist::parse(&deck)
            .map_err(|error| error.to_string())
            .and_then(|netlist| {
                Engine::default()
                    .run_tran(&netlist, 1e-3, 10e-6)
                    .map_err(|error| error.to_string())
            })
            .expect_err(card);
        assert!(error.contains(reason), "{card}: {error}");
    }
}
