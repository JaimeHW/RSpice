//! The electronic load (`I… LOAD=CC|CR|CP|CV`) in each analysis it takes
//! part in, against the law it is built from: the operating point and its
//! report, a sweep of its setpoint, its small-signal conductance, a
//! transient that turns it on and latches it, a periodic steady state and
//! harmonic balance.
//! The `load` and `Vsat=` forms LTspice and QSPICE write are checked against
//! both tools in `netlist/foreign_deck_syntax.rs`.

use rspice_core::SimulationResult;
use rspice_core::analysis::{HbConfig, PssConfig};
use rspice_core::engine::Engine;
use rspice_core::netlist::Netlist;

fn parse(deck: &str) -> Netlist {
    Netlist::parse(deck).unwrap_or_else(|error| panic!("deck parses: {error}\n{deck}"))
}

fn assert_close(label: &str, actual: f64, expected: f64, tolerance: f64) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{label}: {actual:.9e} vs {expected:.9e} (tolerance {tolerance:e})"
    );
}

/// A 6 V supply through 2 Ω into the load card `load` on node `out`.
fn supplied(load: &str) -> String {
    format!("e-load\nV1 in 0 DC 6 AC 1\nR1 in out 2\n{load}\n.end\n")
}

fn operating_point(load: &str) -> SimulationResult {
    Engine::default()
        .run_dc_op(&parse(&supplied(load)))
        .unwrap_or_else(|error| panic!("operating point solves: {error}\n{load}"))
}

/// The voltage on `out` and the load's current at the operating point.
fn bias(load: &str) -> (f64, f64) {
    let op = operating_point(load);
    (
        op.try_voltage_named("out").expect("V(out)"),
        op.branch_current_named("I1").expect("I(I1)"),
    )
}

/// The root of `f` between `low` and `high`, where it changes sign.
fn bisect(f: impl Fn(f64) -> f64, mut low: f64, mut high: f64) -> f64 {
    assert!(f(low) * f(high) <= 0.0, "no sign change in {low}..{high}");
    for _ in 0..200 {
        let middle = 0.5 * (low + high);
        if f(low) * f(middle) <= 0.0 {
            high = middle;
        } else {
            low = middle;
        }
    }
    0.5 * (low + high)
}

#[test]
fn each_mode_holds_its_quantity_at_the_operating_point() {
    // Constant current: 1 A drops 2 V across R1.
    let (v, i) = bias("I1 out 0 DC 1 LOAD=CC");
    assert_close("CC V", v, 4.0, 1e-9);
    assert_close("CC I", i, 1.0, 1e-9);
    // Constant resistance: 4 Ω under 2 Ω.
    let (v, i) = bias("I1 out 0 DC 4 LOAD=CR");
    assert_close("CR V", v, 4.0, 1e-9);
    assert_close("CR I", i, 1.0, 1e-9);
    // Constant power: 4 W, the upper of the two roots of I(6 - 2I) = 4.
    let (v, i) = bias("I1 out 0 DC 4 LOAD=CP");
    assert_close("CP V", v, 4.0, 1e-9);
    assert_close("CP I", i, 1.0, 1e-9);
    // Constant voltage: 5 V on the default 1 mΩ slope, so the load sinks
    // what the supply gives above 5 V.
    let (v, i) = bias("I1 out 0 DC 5 LOAD=CV");
    assert_close("CV I", i, 1.0 / (2.0 + 1e-3), 1e-9);
    assert_close("CV V", v, 5.0 + i * 1e-3, 1e-9);
}

#[test]
fn the_operating_point_report_names_what_the_load_is_doing() {
    let reading = |op: &SimulationResult, quantity: &str| {
        op.try_dc_observable_named(&format!("I1:{quantity}"))
            .unwrap_or_else(|| panic!("I1:{quantity} reported"))
    };
    // A constant-power load is a negative conductance, -P/V².
    let op = operating_point("I1 out 0 DC 4 LOAD=CP");
    assert_close("CP i", reading(&op, "i"), 1.0, 1e-9);
    assert_close("CP v", reading(&op, "v"), 4.0, 1e-9);
    assert_close("CP power", reading(&op, "power"), 4.0, 1e-9);
    assert_close("CP g", reading(&op, "g"), -0.25, 1e-9);
    // A regulator deep in its current limit keeps a slope of picosiemens
    // from its hyperbolic tangent, which the report gives as zero.
    // Here 6.5 mV above its setpoint on a 1 mΩ slope it is 13 limits deep.
    let op = operating_point("I1 out 0 DC 4.9935 LOAD=CV ILIMIT=0.5");
    assert_close("limited i", reading(&op, "i"), 0.5, 1e-9);
    assert_eq!(reading(&op, "g"), 0.0);
    // A constant current above its knee has no conductance at all, and
    // one the supply cannot hold has the knee's.
    let op = operating_point("I1 out 0 DC 1 LOAD=CC");
    assert_eq!(reading(&op, "g"), 0.0);
    let op = operating_point("I1 out 0 DC 3.5 LOAD=CC");
    assert!(reading(&op, "g") > 0.0, "below the knee");
    assert!(reading(&op, "v") < 0.5, "below the knee");
}

#[test]
fn a_dc_sweep_of_the_load_sweeps_its_setpoint() {
    let points = Engine::default()
        .run_dc_sweep(
            &parse(&supplied("I1 out 0 DC 1 LOAD=CC")),
            "I1",
            0.0,
            2.0,
            0.5,
        )
        .expect("the sweep runs");
    assert_eq!(points.len(), 5);
    for (setpoint, result) in &points {
        let v = result.try_voltage_named("out").unwrap();
        assert_close(
            &format!("V(out) at {setpoint} A"),
            v,
            6.0 - 2.0 * setpoint,
            1e-9,
        );
    }
}

fn ac_voltage(deck: &str, node: &str) -> f64 {
    let results = Engine::default()
        .run_ac(&parse(deck), &[1e3])
        .unwrap_or_else(|error| panic!("AC runs: {error}\n{deck}"));
    let index = results[0]
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("no AC voltage for {node}"));
    results[0].voltages[index].norm()
}

#[test]
fn a_constant_power_load_is_a_negative_conductance_to_small_signals() {
    // At 4 V and 4 W the load's conductance is -0.25 S, so under 2 Ω
    // V(out)/V(in) = 0.5 / (0.5 - 0.25) = 2: the supply's ripple doubles.
    let gain = ac_voltage(&supplied("I1 out 0 DC 4 LOAD=CP"), "out");
    assert_close("|V(out)/V(in)|", gain, 2.0, 1e-9);
}

#[test]
fn an_ac_magnitude_on_the_card_is_a_small_signal_current() {
    // A 4 Ω constant-resistance load with AC 1 drives one ampere of signal
    // into 2 Ω beside its own 4 Ω.
    let deck = "e-load ac\nV1 in 0 DC 6\nR1 in out 2\nI1 out 0 DC 4 AC 1 LOAD=CR\n.end\n";
    assert_close("|V(out)|", ac_voltage(deck, "out"), 2.0 * 4.0 / 6.0, 1e-9);
}

/// The solver stops a Newton solve once its last step moved each voltage by
/// less than `RELTOL·|v| + VNTOL`, which the decks below set to these; a
/// circuit with no stored charge has no other error at a solved point.
const RELTOL: f64 = 1e-6;
const VNTOL: f64 = 1e-9;
const OPTIONS: &str = ".options reltol=1e-6 vntol=1e-9";

fn converged(label: &str, actual: f64, expected: f64) {
    assert_close(label, actual, expected, RELTOL * expected.abs() + VNTOL);
}

/// A 1 A constant-current load with a 3 V turn-on and a 0.5 V knee, at `v`:
/// the gate `3w² - 2w³` times the knee's `u(2 - u)`, without the gate once
/// it has latched.
fn gated_load(v: f64, latched: bool) -> f64 {
    let u = (v / 0.5).clamp(0.0, 1.0);
    let w = ((v - 3.0) / 0.5).clamp(0.0, 1.0);
    let gate = if latched {
        1.0
    } else {
        w * w * (3.0 - 2.0 * w)
    };
    gate * u * (2.0 - u)
}

#[test]
fn a_turn_on_voltage_opens_the_load_and_the_latch_keeps_it_on() {
    // The supply rises to 6 V over 1 ms, holds, and falls to zero by 3 ms,
    // through 2 Ω into each load. The first latches once fully on, at
    // 3.5 V, and then gives way only at its knee; the second follows its
    // gate down as it followed it up. Every accepted point solves
    // v = s - 2·I(v), with the latch the points before it left.
    let deck = format!(
        "turn-on and latch\n\
         V1 in 0 PWL(0 0 1m 6 2m 6 3m 0)\n\
         R1 in a 2\nI1 a 0 DC 1 LOAD=CC VON=3\n\
         R2 in b 2\nI2 b 0 DC 1 LOAD=CC VON=3 LATCH=0\n\
         {OPTIONS}\n.tran 10u 3m\n.end\n"
    );
    let tran = Engine::default()
        .run_tran(&parse(&deck), 3e-3, 1e-5)
        .unwrap_or_else(|error| panic!("transient solves: {error}"));
    let supply = |t: f64| {
        if t <= 1e-3 {
            6.0 * t / 1e-3
        } else if t <= 2e-3 {
            6.0
        } else {
            6.0 * (3e-3 - t) / 1e-3
        }
    };
    let latching = tran.try_voltage_waveform_named("a").unwrap();
    let gated = tran.try_voltage_waveform_named("b").unwrap();
    let mut latched = false;
    let (mut held, mut released) = (false, false);
    for (index, &t) in tran.time.iter().enumerate() {
        let s = supply(t);
        let solve =
            |latched: bool| bisect(|v| v - s + 2.0 * gated_load(v, latched), s - 2.5, s + 0.5);
        converged(&format!("V(a) at {t:e} s"), latching[index], solve(latched));
        converged(&format!("V(b) at {t:e} s"), gated[index], solve(false));
        // The run has to reach each region on the way down: below turn-on,
        // and below the latched load's knee.
        if latched && s > 2.2 && s < 3.0 {
            held = true;
        }
        if latched && s < 1.0 {
            released = true;
        }
        latched |= latching[index] >= 3.5;
    }
    assert!(latched && held && released, "the run crossed every region");
}

#[test]
fn a_periodic_steady_state_carries_the_load_through_each_period() {
    // A 2 W load on a 6 V supply with 1 V of 1 kHz ripple through 2 Ω:
    // v² - s·v + 4 = 0, the upper root, at every instant.
    let deck = format!(
        "periodic e-load\nV1 in 0 SIN(6 1 1k)\nR1 in out 2\nI1 out 0 DC 2 LOAD=CP\n\
         {OPTIONS}\n.end\n"
    );
    let result = Engine::default()
        .run_pss(&parse(&deck), PssConfig::new(1e3).with_harmonics(10))
        .unwrap_or_else(|error| panic!("PSS solves: {error}"))
        .result;
    let out = 1 + result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("out solved");
    let wave = &result.waveform(out).expect("V(out)").values;
    for (time, v) in result.time.iter().zip(wave) {
        let supply = 6.0 + (std::f64::consts::TAU * 1e3 * time).sin();
        let expected = 0.5 * (supply + (supply * supply - 16.0).sqrt());
        converged(&format!("V(out) at {time:e} s"), *v, expected);
    }
}

/// A load whose setpoint does not repeat with the period is refused by its
/// own name, never by the private source that carries its setpoint.
#[test]
fn a_periodic_steady_state_refuses_an_unrepeated_load_by_its_name() {
    let deck = "periodic e-load\nV1 in 0 6\nR1 in out 2\n\
                I5 out 0 PWL(0 0 1m 1 3m 1 3.2m 2) LOAD=CC\n.end\n";
    let error = Engine::default()
        .run_pss(&parse(deck), PssConfig::new(1e3).with_harmonics(10))
        .expect_err("a PWL setpoint does not repeat every 1 ms");
    let rspice_core::SimulationError::UnsupportedCapability(refusal) = error else {
        panic!("a capability refusal, not {error}");
    };
    assert_eq!(refusal.capability, "analysis.pss.driven_source_waveform");
    assert_eq!(
        refusal.instance.as_deref(),
        Some("I5"),
        "{}",
        refusal.detail
    );
}

#[test]
fn a_periodic_tone_list_names_a_load_by_its_name() {
    // A load whose pulse repeats every period is one of the circuit's
    // periodic sources, so a driven tone list names it, by its own name.
    let deck = "tones e-load\nV1 in 0 SIN(6 0.5 1k)\nR1 in out 2\n\
                I5 out 0 PULSE(0.5 1 0 10u 10u 400u 1m) LOAD=CC\n.end\n";
    let netlist = parse(deck);
    let engine = Engine::default();
    let names = |list: &[&str]| {
        list.iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        engine.driven_pss_tone_sources(&netlist).expect("the tones"),
        names(&["I5", "V1"])
    );
    engine
        .validate_periodic_source_contract(&netlist, &names(&["V1", "I5"]), 1e3)
        .unwrap_or_else(|error| panic!("the load completes the tone list: {error}"));
    let refusal = engine
        .validate_periodic_source_contract(&netlist, &names(&["V1"]), 1e3)
        .expect_err("a tone list without the load is incomplete")
        .to_string();
    assert!(refusal.ends_with("omitted: I5"), "{refusal}");
}

#[test]
fn harmonic_balance_starts_from_the_operating_point() {
    // A 2 W load on a steady 6 V supply through 2 ohms has no solution below
    // its knee, so harmonic balance has to start from the operating point,
    // not from a guess near zero. It holds v = 3 + sqrt(5) with no ripple.
    // The DC row meets the solve's tolerance times its scale, the sum of
    // its terms (0.5 S x 6 V, 0.5 S x v and 2 W / v, which sum to 6 A), plus
    // its abstol; across the 0.5 S of the resistor less the load's 2 W / v², a
    // current error moves V(out) by that over 0.42 S.
    let deck = "harmonic balance from the operating point\nV1 in 0 SIN(6 0 1k)\n\
                R1 in out 2\nI1 out 0 DC 2 LOAD=CP\n.end\n";
    let config = HbConfig::new(1e3);
    let bound = (config.tolerance * 6.0 + config.abstol) / 0.42;
    let hb = Engine::default()
        .run_hb(&parse(deck), config)
        .unwrap_or_else(|error| panic!("harmonic balance solves: {error}"));
    assert!(hb.converged);
    let out = hb
        .result
        .spectral_voltages
        .iter()
        .find(|row| row.node_name.eq_ignore_ascii_case("out"))
        .expect("V(out) solved");
    assert_close("V(out)", out.dc(), 3.0 + 5f64.sqrt(), bound);
    for harmonic in 1..out.coefficients.len() {
        assert_close(
            &format!("V(out) harmonic {harmonic}"),
            out.magnitude(harmonic),
            0.0,
            bound,
        );
    }
}

#[test]
fn harmonic_balance_carries_the_load_through_each_instant() {
    // The same load with 1 V of ripple on the supply, on 2N + 1 collocation
    // instants. The circuit is memoryless, so at each instant the spectra
    // put back together solve the load's own law, (s - v)/2 = 2/v.
    const HARMONICS: usize = 10;
    const TOLERANCE: f64 = 1e-10;
    const ABSTOL: f64 = 1e-14;
    let deck = "harmonic balance e-load\nV1 in 0 SIN(6 1 1k)\nR1 in out 2\n\
                I1 out 0 DC 2 LOAD=CP\n.end\n";
    let mut config = HbConfig::new(1e3)
        .with_harmonics(HARMONICS)
        .with_collocation_points(2 * HARMONICS + 1);
    config.tolerance = TOLERANCE;
    config.abstol = ABSTOL;
    let hb = Engine::default()
        .run_hb(&parse(deck), config)
        .unwrap_or_else(|error| panic!("harmonic balance solves: {error}"));
    assert!(hb.converged);
    let spectrum = |name: &str| {
        &hb.result
            .spectral_voltages
            .iter()
            .find(|row| row.node_name.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("V({name}) solved"))
            .coefficients
    };
    let (supply, out) = (spectrum("in"), spectrum("out"));
    let at = |coefficients: &[num_complex::Complex64], phase: f64| {
        coefficients
            .iter()
            .enumerate()
            .map(|(k, c)| {
                let angle = k as f64 * phase;
                c.re * angle.cos() - c.im * angle.sin()
            })
            .sum::<f64>()
    };
    // Each harmonic of the out row meets TOLERANCE times the row's scale,
    // plus ABSTOL. The scale sums the magnitudes of the row's terms: the
    // resistor's two node currents (each under 0.5 S x 7 V) and the load's
    // (under 2 W / 4 V), each harmonic at most twice its waveform's peak.
    // An instant's current error is at most twice the sum over the N + 1
    // harmonics, whichever one- or two-sided spectrum the solve keeps.
    let scale = 2.0 * (3.5 + 3.5 + 0.5);
    let bound = 2.0 * (HARMONICS + 1) as f64 * (TOLERANCE * scale + ABSTOL);
    let points = 2 * HARMONICS + 1;
    for point in 0..points {
        let phase = std::f64::consts::TAU * point as f64 / points as f64;
        let (s, v) = (at(supply, phase), at(out, phase));
        let error = (s - v) / 2.0 - 2.0 / v;
        assert!(
            error.abs() <= bound,
            "instant {point}: V(in) {s}, V(out) {v}, current error {error:e} A over {bound:e} A"
        );
    }
}

#[test]
fn ltspice_and_qspice_load_forms_read_as_the_same_loads() {
    // LTspice's and QSPICE's `B P=` and `B R=`, and LTspice's `I R=`.
    for (load, voltage) in [
        ("B1 out 0 P=4", 4.0),
        ("B1 out 0 P=4 vprx=1", 4.0),
        ("B1 out 0 P={2*2} VPRXOVER=1", 4.0),
        ("B1 out 0 R=4", 4.0),
        ("I1 out 0 R=4", 4.0),
    ] {
        let deck = format!("forms\nV1 in 0 DC 6\nR1 in out 2\n{load}\n.end\n");
        let op = Engine::default()
            .run_dc_op(&parse(&deck))
            .unwrap_or_else(|error| panic!("{load}: {error}"));
        assert_close(load, op.try_voltage_named("out").unwrap(), voltage, 1e-9);
    }
    // QSPICE's `VSAT2=` neither gives out power nor conducts in reverse:
    // nothing flows with the load's voltage turned round.
    let deck = "reverse\nV1 0 in DC 1\nR1 in out 1k\nI1 out 0 DC 1m VSAT2=0.5\n.end\n";
    let op = Engine::default().run_dc_op(&parse(deck)).unwrap();
    assert_close(
        "VSAT2 reversed",
        op.try_voltage_named("out").unwrap(),
        -1.0,
        1e-9,
    );
}

#[test]
fn a_load_card_refuses_what_it_cannot_mean() {
    for (card, message) in [
        (
            "I1 out 0 DC 1 LOAD=CX",
            "LOAD= takes CC, CR, CP or CV, found CX",
        ),
        (
            "I1 out 0 DC 1 LOAD=CC Vsat=1",
            "A current source takes only one of",
        ),
        (
            "I1 out 0 DC 1 LOAD=CC VKNEE=0",
            "'VKNEE' must be positive, found 0",
        ),
        (
            "I1 out 0 DC 1 LOAD=CC LATCH=2",
            "LATCH= takes 1 or 0, found 2",
        ),
        (
            "I1 out 0 DC 1 LOAD=CP REVERSE=BLOCK",
            "REVERSE= applies only to a constant-current load (LOAD=CC)",
        ),
        ("I1 out 0 1 R=4", "gives 'R=' and a current"),
        ("I1 out 0 DC 1 LOAD=CC VON=1 VON=2", "'VON=' is given twice"),
        (
            "I1 out 0 DC 1 LOAD=CC ILIMIT=2",
            "ILIMIT= applies only to a resistive, power or voltage load",
        ),
        (
            "I1 out 0 DC 4 LOAD=CR RSLOPE=1m",
            "RSLOPE= applies only to a voltage load",
        ),
        (
            "I1 out 0 DC 5 LOAD=CV VON=3",
            "VON= applies only to a current, resistive or power load",
        ),
        (
            "B1 out 0 P=V(in)*2",
            "'P=' on a behavioral source takes a value or a parameter, not node voltages",
        ),
        (
            "B1 out 0 R=4 vprx=1",
            "applies only to a behavioral source's 'P=' line",
        ),
        (
            "B1 out 0 P=-4",
            "is a load and takes a power of zero or more, found -4",
        ),
    ] {
        let deck = format!("refused\nV1 in 0 DC 6\nR1 in out 2\n{card}\n.end\n");
        let error = Netlist::parse(&deck)
            .map(|_| ())
            .expect_err(card)
            .to_string();
        assert!(error.contains(message), "{card}: {error}");
    }
}

#[test]
fn a_waveform_repeat_after_a_pwl_is_not_a_resistive_load() {
    // ngspice's `PWL(...) R=0` repeats the list; the source stays a source.
    let deck = "repeat\nI1 0 out PWL(0 0 1m 1m) R=0\nR1 out 0 1k\n.end\n";
    let op = Engine::default().run_dc_op(&parse(deck)).unwrap();
    assert_close("V(out)", op.try_voltage_named("out").unwrap(), 0.0, 1e-12);
}

#[test]
fn a_load_fed_only_by_a_current_source_takes_that_current() {
    // The load is the only path from each node, so the node settles where
    // the load sinks what the source gives: 1 mA through 1 kΩ, and 1 mA from
    // a 2 mA load below its 0.5 V knee, 2m·u(2 - u) = 1m. A load is a DC
    // path, so nothing warns that a node lacks one, and the solve starts
    // from each load's own law, not from a system it cannot factor.
    let deck = "fed\nI0 0 a DC 1m\nI1 a 0 R=1k\n\
                I2 0 b DC 1m\nI3 b 0 DC 2m LOAD=CC VKNEE={2*0.25}\n.end\n";
    let (op, warnings) = super::log_capture::lines_logged(log::LevelFilter::Warn, || {
        Engine::default().run_dc_op(&parse(deck))
    });
    let op = op.unwrap_or_else(|error| panic!("operating point solves: {error}"));
    assert!(warnings.is_empty(), "{warnings:#?}");
    assert_close("V(a)", op.try_voltage_named("a").unwrap(), 1.0, 1e-9);
    let u = 1.0 - 0.5f64.sqrt();
    assert_close("V(b)", op.try_voltage_named("b").unwrap(), 0.5 * u, 1e-9);
}
