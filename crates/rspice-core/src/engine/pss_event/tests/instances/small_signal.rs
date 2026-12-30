//! PAC, PXF and the loop gain through runtime Verilog-A instances on
//! event-shot orbits.

use super::*;
use crate::analysis::{PacConfig, PacSweepType};
use crate::engine::{PssOperatingPoint, SimulationError};

/// What PAC and the loop gain are certified to: each analysis halves its
/// steps until what is left of their error is within a relative 1e-3, or a
/// microvolt for a unit input.
const RELTOL: Value = 1.0e-3;
const VNTOL: Value = 1.0e-6;

/// What the closed-loop buck `deck` answers: V(out) from Vin at 1 kHz and
/// 40 kHz by PAC, the same by PXF, and the loop gain at `Vprobe`.
struct Answers {
    line: [Complex64; 2],
    transfer: [Complex64; 2],
    loop_gain: crate::engine::StbAnalysisResult,
}

impl Answers {
    fn of(deck: &str) -> Self {
        let engine = Engine::new(SimulationConfig::default());
        let netlist = Netlist::parse(deck).expect("the closed loop parses");
        let point = converter_orbit(&engine, &netlist, 300.0e-6);
        assert!(point.analysis().recurrence_confirmed);
        let pxf = engine
            .run_pxf_card_from_pss_with_abort(&netlist, &transfer_card("Vin"), &point, &NoAbort)
            .expect("PXF runs on the converter's orbit");
        Self {
            line: converter_pac(&engine, &netlist, &point, "Vin"),
            transfer: [pxf.points[0].transfer, pxf.points[1].transfer],
            loop_gain: engine
                .run_stb_from_pss_with_abort(&netlist, loop_gain_config(), &point, &NoAbort)
                .expect("the loop gain is measured on the converter's orbit"),
        }
    }

    /// Both decks state one circuit, so their answers differ by what each
    /// analysis leaves of its error: twice what it is certified to.
    fn assert_meet(&self, label: &str, native: &Self) {
        let mut pairs: Vec<(String, Complex64, Complex64)> = Vec::new();
        for (index, frequency) in ["1 kHz", "40 kHz"].into_iter().enumerate() {
            pairs.push((
                format!("line at {frequency}"),
                self.line[index],
                native.line[index],
            ));
            pairs.push((
                format!("PXF at {frequency}"),
                self.transfer[index],
                native.transfer[index],
            ));
        }
        let (own, other) = (&self.loop_gain, &native.loop_gain);
        for ((frequency, own), other) in own
            .frequencies
            .iter()
            .zip(&own.loop_gains)
            .zip(&other.loop_gains)
        {
            pairs.push((format!("loop gain at {frequency} Hz"), *own, *other));
        }
        for (what, own, native) in pairs {
            let apart = (own - native).norm();
            let allowed = 2.0 * (RELTOL * native.norm() + VNTOL);
            eprintln!(
                "{label}, {what}: {own:.6} against the native deck's {native:.6}, {:.2e} of it \
                 apart, of {:.2e}",
                apart / native.norm(),
                allowed / native.norm()
            );
            assert!(
                apart <= allowed,
                "{label}, {what}: {apart:e} apart, beyond {allowed:e}"
            );
        }
    }
}

/// The closed-loop buck with its reactive parts as modules answers PAC, PXF
/// and the loop gain as the circuit's own parts do, and as QSPICE measured
/// them: its output and compensation capacitors, each whole or as two
/// parallel halves; its inductor and its error amplifier as integrals, whose
/// outputs are unknowns of the period; its error amplifier as a filter, whose
/// pole is a hundred thousand periods slow; and a resistor of its divider as a
/// conductance an `@(initial_step)` sets.
#[test]
fn a_closed_loop_buck_with_module_parts_answers_as_its_native_twin() {
    let capacitor = module("va_cap_loop", CAPACITOR);
    let kept = module("va_kept_loop", KEPT_RESISTOR);
    let inductor = module(
        "va_inductor_loop",
        "module va_inductor(p, n);\n\
         inout p, n;\n\
         electrical p, n;\n\
         parameter real l = 1u;\n\
         analog I(p, n) <+ idt(V(p, n) / l, 0.0);\n\
         endmodule\n",
    );
    let amplifier = module(
        "va_error_amplifier_loop",
        "module va_error_amplifier(p, n, y);\n\
         inout p, n, y;\n\
         electrical p, n, y;\n\
         parameter real gm = 0.1m;\n\
         parameter real c = 100n;\n\
         parameter real ro = 10M;\n\
         analog V(y) <+ idt((gm * V(p, n) - V(y) / ro) / c, 0.0);\n\
         endmodule\n",
    );
    let filter = module(
        "va_filter_loop",
        "module va_filter(p, n, y);\n\
         inout p, n, y;\n\
         electrical p, n, y;\n\
         parameter real gm = 0.1m;\n\
         parameter real c = 100n;\n\
         parameter real ro = 10M;\n\
         analog V(y) <+ laplace_nd(V(p, n), {gm * ro}, {1.0, ro * c});\n\
         endmodule\n",
    );
    let replaced = |deck: &str, from: &str, to: &str| {
        assert!(deck.contains(from), "{from:?} is in the deck");
        deck.replace(from, to)
    };
    let capacitors = |output: &str, compensation: &str| {
        let deck = replaced(
            CLOSED_LOOP_BUCK,
            "C1 out y 22u\n",
            &format!("XC1 out y va_cap {output}\n"),
        );
        replaced(
            &deck,
            "Ccomp comp 0 100n\n",
            &format!("Xcomp comp 0 va_cap {compensation}\n.va \"{capacitor}\" va_cap\n"),
        )
    };
    let native = Answers::of(CLOSED_LOOP_BUCK);
    let integrating = {
        let deck = replaced(
            CLOSED_LOOP_BUCK,
            "L1 sw x 22u\n",
            &format!("XL1 sw x va_inductor l=22u\n.va \"{inductor}\" va_inductor\n"),
        );
        replaced(
            &deck,
            "G1 0 comp ref fb 0.1m\nCcomp comp 0 100n\nRo comp 0 10Meg\n",
            &format!(
                "XG1 ref fb comp va_error_amplifier\n.va \"{amplifier}\" va_error_amplifier\n"
            ),
        )
    };
    let filtering = replaced(
        CLOSED_LOOP_BUCK,
        "G1 0 comp ref fb 0.1m\nCcomp comp 0 100n\nRo comp 0 10Meg\n",
        &format!("XG1 ref fb comp va_filter\n.va \"{filter}\" va_filter\n"),
    );
    let divided = replaced(
        CLOSED_LOOP_BUCK,
        "Rf1 outp fb 10k\n",
        &format!("XRf1 outp fb va_kept r=10k\n.va \"{kept}\" va_kept\n"),
    );
    for (label, deck) in [
        ("module capacitors", capacitors("c=22u", "c=100n")),
        ("halved capacitors", capacitors("c=11u m=2", "c=50n m=2")),
        ("module integrals", integrating),
        ("module filter", filtering),
        ("kept conductance", divided),
    ] {
        let answers = Answers::of(&deck);
        for got in [answers.line, answers.transfer] {
            assert_transfers(label, got, CLOSED_LOOP_LINE, (0.03, 0.4));
        }
        assert_loop_gains(&answers.loop_gain);
        answers.assert_meet(label, &native);
    }
}

/// A deck and the periodic steady state its small-signal analyses run on.
struct Solved {
    engine: Engine,
    netlist: Netlist,
    point: PssOperatingPoint,
}

impl Solved {
    fn of(deck: &str, config: &PssConfig) -> Self {
        let engine = Engine::new(SimulationConfig::default());
        let netlist = Netlist::parse(deck).expect("the deck parses");
        let point = engine
            .run_pss_operating_point_with_abort(&netlist, config.clone(), &NoAbort)
            .expect("the orbit certifies");
        assert!(point.is_event_orbit());
        Self {
            engine,
            netlist,
            point,
        }
    }

    /// V(`node`) at every sideband from −1 to 1 for a unit sine on `input` at
    /// each of `points` frequencies from `start` to `stop`, in steps alike.
    fn pac(
        &self,
        input: &str,
        node: &str,
        (start, stop, points): (Value, Value, usize),
    ) -> Result<Vec<[Complex64; 3]>, SimulationError> {
        let config = PacConfig::new()
            .with_sweep(start, stop, points)
            .with_sweep_type(PacSweepType::Linear)
            .with_sidebands(-1, 1)
            .with_input_source(input)
            .with_output_node(node);
        let pac = self.engine.run_pac_from_pss_with_abort(
            &self.netlist,
            config,
            &self.point,
            &NoAbort,
        )?;
        let node = pac.result.node_index(node).expect("the node is solved");
        Ok((0..points)
            .map(|index| {
                [-1, 0, 1].map(|sideband| {
                    pac.result
                        .get_sideband_data(index, sideband)
                        .expect("the sideband is published")
                        .node_voltages[node]
                })
            })
            .collect())
    }

    fn loop_gains(
        &self,
        probe: &str,
        (start, stop, points): (Value, Value, usize),
    ) -> Result<Vec<Complex64>, SimulationError> {
        let mut config = crate::analysis::stb::StbConfig::new()
            .with_sweep(start, stop, points)
            .with_sweep_type(crate::analysis::stb::StbSweepType::Linear)
            .with_probe(probe);
        config.carrier = crate::netlist::StbCarrier::Shooting;
        self.engine
            .run_stb_from_pss_with_abort(&self.netlist, config, &self.point, &NoAbort)
            .map(|result| result.loop_gains)
    }
}

/// Two PACs of one circuit are apart by twice what each is certified to. A
/// sideband is judged by the largest of its frequency.
fn assert_same_pac(label: &str, own: &[[Complex64; 3]], other: &[[Complex64; 3]]) {
    for (index, (own, other)) in own.iter().zip(other).enumerate() {
        let largest = other.iter().fold(0.0, |m: Value, v| m.max(v.norm()));
        let allowed = 2.0 * (RELTOL * largest + VNTOL);
        for (sideband, (own, other)) in (-1..=1).zip(own.iter().zip(other)) {
            let apart = (own - other).norm();
            eprintln!(
                "{label}, frequency {index}, sideband {sideband}: {own:.6} against {other:.6}, \
                 {apart:.2e} apart, of {allowed:.2e}"
            );
            assert!(
                apart <= allowed,
                "{label}, frequency {index}, sideband {sideband}: {own} against {other}, \
                 {apart:e} apart, beyond {allowed:e}"
            );
        }
    }
}

/// A resistor whose conductance an `@(initial_step)` sets, which the instance
/// keeps over the period.
const KEPT_RESISTOR: &str = "module va_kept(p, n);\n\
     inout p, n;\n\
     electrical p, n;\n\
     parameter real r = 1k;\n\
     real g;\n\
     analog begin\n\
     @(initial_step) g = 1.0 / r;\n\
     I(p, n) <+ g * V(p, n);\n\
     end\n\
     endmodule\n";

/// A conductance an instance keeps over the period is a coordinate of the
/// period's state whose multiplier is one, and no undamped response of the
/// circuit: at the fundamental and at its harmonics, where such a response
/// has no bounded answer, PAC answers as with the circuit's own resistor.
#[test]
fn a_kept_conductance_answers_at_the_fundamentals_multiples() {
    let model = module("va_kept_pac", KEPT_RESISTOR);
    let native = sampler("c2 x 0 300p", "");
    let kept = sampler("c2 x 0 300p", &format!(".va \"{model}\" va_kept"))
        .replace("r1 in c 1k\n", "xr1 in c va_kept r=1k\n");
    let sweep = (1.0e6, 3.0e6, 3);
    let [kept, native] = [kept, native].map(|deck| Solved::of(&deck, &sampler_config(None)));
    let answers = |solved: &Solved, input: &str| {
        solved
            .pac(input, "x", sweep)
            .expect("PAC answers at the fundamental's multiples")
    };
    assert_same_pac("kept", &answers(&kept, "vin"), &answers(&native, "vin"));
    let held = Solved {
        point: kept.point.clone().with_rejected_recurrence(),
        ..kept
    };
    assert_same_pac("kept, held", &answers(&held, "vb"), &answers(&native, "vb"));
}

/// An input that moves no switch is answered on the steps that hold every
/// switch to its instant, as where the PSS could not confirm the recurrence.
/// Those steps carry a module's charge, its integral, a rate its current is
/// quadratic in, and a conductance it keeps, and meet the recurrence on each.
#[test]
fn steps_that_hold_their_switches_carry_an_instance_as_the_recurrence_does() {
    let capacitor = module("va_cap_held", CAPACITOR);
    let kept = module("va_kept_held", KEPT_RESISTOR);
    let rates = module(
        "va_rates_held",
        "module va_rates(p, n);\n\
         inout p, n;\n\
         electrical p, n;\n\
         real rate;\n\
         analog begin\n\
         rate = ddt(90p * V(p, n));\n\
         I(p, n) <+ ddt(180p * V(p, n)) + rate * (1.0 + 200.0 * rate)\n\
         + idt(V(p, n), 0.0) / 1m;\n\
         end\n\
         endmodule\n",
    );
    for (label, held, models) in [
        (
            "charge",
            "xc x 0 va_cap c=150p m=2",
            format!(".va \"{capacitor}\" va_cap"),
        ),
        (
            "rates",
            "xc x 0 va_rates",
            format!(".va \"{rates}\" va_rates"),
        ),
        (
            "kept",
            "c2 x 0 300p\nxr x 0 va_kept r=5k",
            format!(".va \"{kept}\" va_kept"),
        ),
    ] {
        let timed = Solved::of(&sampler(held, &models), &sampler_config(None));
        assert!(timed.point.analysis().recurrence_confirmed, "{label}");
        let sweep = (1.0e4, 1.21e6, 3);
        let answer = timed.pac("vb", "x", sweep).expect("PAC by the recurrence");
        let held = Solved {
            point: timed.point.clone().with_rejected_recurrence(),
            ..timed
        };
        assert_same_pac(
            label,
            &held.pac("vb", "x", sweep).expect("PAC with switches held"),
            &answer,
        );
        let refusal = held
            .pac("vin", "x", sweep)
            .expect_err("vin moves the switch")
            .to_string();
        assert!(
            refusal.contains("could not confirm how far it moves"),
            "{label}: {refusal}"
        );
    }
}

/// A capacitance that reads a voltage keeps the recurrence from stating the
/// period, so the steps that hold every switch answer, with a module's
/// capacitor in them as with the circuit's own.
#[test]
fn a_modules_capacitor_beside_a_voltage_controlled_one_answers_as_the_circuits_own() {
    let model = module("va_cap_beside", CAPACITOR);
    let controlled = "c3 x 0 C={100p*(1+0.2*V(x))}";
    let sweep = (1.0e4, 1.21e6, 3);
    let [own, native] = [
        sampler(
            &format!("xc x 0 va_cap c=200p\n{controlled}"),
            &format!(".va \"{model}\" va_cap"),
        ),
        sampler(&format!("c2 x 0 200p\n{controlled}"), ""),
    ]
    .map(|deck| {
        Solved::of(&deck, &sampler_config(None))
            .pac("vb", "x", sweep)
            .expect("PAC with switches held")
    });
    assert_same_pac("beside a controlled capacitance", &own, &native);
}

/// A junction's charge as a module answers as the charge of the circuit's own
/// diode, reverse biased throughout: its capacitance follows the voltage that
/// the switch steps.
#[test]
fn a_modules_junction_charge_answers_as_a_diodes() {
    let model = module(
        "va_junction_pac",
        "module va_junction(a, c);\n\
         inout a, c;\n\
         electrical a, c;\n\
         parameter real cjo = 300p;\n\
         parameter real vj = 0.8;\n\
         parameter real m = 0.4;\n\
         analog I(a, c) <+ ddt(cjo * vj / (1.0 - m)\n\
         * (1.0 - pow(1.0 - V(a, c) / vj, 1.0 - m)));\n\
         endmodule\n",
    );
    let sweep = (1.0e4, 1.21e6, 3);
    let [own, native] = [
        sampler(
            "xj 0 x va_junction",
            &format!(".va \"{model}\" va_junction"),
        ),
        sampler("dj 0 x dj", ".model dj d is=1e-30 cjo=300p vj=0.8 m=0.4"),
    ]
    .map(|deck| Solved::of(&deck, &sampler_config(None)));
    for input in ["vin", "vb"] {
        let [own, native] =
            [&own, &native].map(|solved| solved.pac(input, "x", sweep).expect("PAC runs"));
        assert_same_pac(&format!("junction, {input}"), &own, &native);
    }
}

/// The Fourier coefficient of `node` at harmonic `m` of the orbit `result`,
/// by the trapezoid over its own points, and how far that is off where the
/// waveform times the harmonic has a second derivative of at most `curved`.
fn harmonic(result: &PssResult, node: &str, m: Value, curved: Value) -> (Complex64, Value) {
    let values = waveform(result, node);
    let time = &result.time;
    let span = time[time.len() - 1] - time[0];
    let turn = |index: usize| {
        Complex64::from_polar(
            values[index],
            -std::f64::consts::TAU * m * time[index] / span,
        )
    };
    let (mut sum, mut off) = (Complex64::new(0.0, 0.0), 0.0);
    for index in 1..time.len() {
        let h = time[index] - time[index - 1];
        sum += (turn(index - 1) + turn(index)) * (0.5 * h);
        off += h * h * h / 12.0 * curved;
    }
    (sum / span, off / span)
}

/// An open-loop VCO at a constant control closes a switch each turn. A sine
/// on the control moves its phase by `kv/(jω)` turns a volt, so everything it
/// drives moves in time together: V is `V(t) + V'(t)·δt`, whose sideband `m`
/// at an offset `f` is `m·(kv/f)·c_m`, with `c_m` the orbit's own harmonic,
/// and nothing at the base band. That holds of the sine the VCO puts out and
/// of the switched node, whose edges only move. A filter after the switched
/// node takes its sideband at `f + m·f₀` where it takes the orbit's harmonic
/// at `m·f₀`.
///
/// PAC is certified to a relative 1e-3 of the frequency's largest sideband.
/// The harmonics are off by their trapezoid: the second derivative of the
/// sine times a harmonic is at most `(2ω₀)²`, and of the filter's output,
/// which relaxes within one volt at 10 us, `1/τ² + 2ω₀/τ + ω₀²`.
#[test]
fn an_open_loop_idtmod_vco_answers_its_control_as_its_closed_form() {
    let model = idtmod_vco("idtmod_vco_pac", "1.0");
    let (frequency, gain, tau) = (100.0e3, 100.0e3, 10.0e-6);
    let deck = format!(
        "open-loop vco\n\
         vc ctl 0 dc 0.5\n\
         xv ctl vco idtmod_vco f0=50k kv=100k\n\
         vd d 0 dc 1\n\
         s1 d sw vco 0 swm\n\
         rs sw 0 1k\n\
         eb g 0 sw 0 1\n\
         rf g f 10k\n\
         cf f 0 1n\n\
         .model swm sw vt=0 vh=0.1 ron=1 roff=1meg\n\
         .va \"{model}\" idtmod_vco\n.end\n"
    );
    let solved = Solved::of(&deck, &PssConfig::new(frequency).with_tstab(100.0e-6));
    assert!(solved.point.analysis().recurrence_confirmed);
    let result = &solved.point.analysis().result;
    let omega = std::f64::consts::TAU * frequency;
    let filter = |f: Value| 1.0 / Complex64::new(1.0, std::f64::consts::TAU * f * tau);
    let offsets = [1.0e3, 20.0e3];
    for (node, curved, filtered) in [
        ("vco", 4.0 * omega * omega, false),
        (
            "f",
            1.0 / tau / tau + 2.0 * omega / tau + omega * omega,
            true,
        ),
    ] {
        let answers = solved
            .pac("vc", node, (offsets[0], offsets[1], 2))
            .expect("PAC runs on the VCO's orbit");
        for (offset, answer) in offsets.into_iter().zip(answers) {
            let expected = [-1.0, 0.0, 1.0].map(|m| {
                let (c, off) = harmonic(result, node, m, curved);
                let through = if filtered {
                    filter(offset + m * frequency) / filter(m * frequency)
                } else {
                    Complex64::new(1.0, 0.0)
                };
                let moved = through * (m * gain / offset);
                (moved * c, moved.norm() * off)
            });
            let largest = expected
                .iter()
                .fold(0.0, |s: Value, (v, _)| s.max(v.norm()));
            for (answer, (expected, off)) in answer.into_iter().zip(expected) {
                let (miss, allowed) = ((answer - expected).norm(), RELTOL * largest + VNTOL + off);
                eprintln!(
                    "V({node}) at {offset} Hz: {answer:.6} against {expected:.6}, {miss:.2e} \
                     off, of {allowed:.2e}"
                );
                assert!(
                    miss <= allowed,
                    "V({node}) at {offset} Hz: {answer} against {expected}, {miss:e} off, beyond \
                     {allowed:e}"
                );
            }
        }
    }
}

/// What a Verilog-A instance does that no period carries is what PAC, PXF and
/// the loop gain say of it. An `idt` that restarts keeps the time it did, which
/// no period brings back, so the PSS finds no orbit with one, and what the
/// analyses would say is asked of the period itself; so it is of a nested `ddt`
/// that Gear's rule takes on, in a circuit without a switch.
#[test]
fn each_analysis_refuses_an_unstated_instance_by_what_it_does() {
    let capacitor = module("va_cap_unstated", CAPACITOR);
    let mut cases: Vec<(&str, String, PssConfig, &[&str])> = UNSTATED
        .iter()
        .map(|&(name, source, instance, words)| {
            let deck = unstated_deck(name, source, instance);
            (name, deck, sampler_config(None), words)
        })
        .collect();
    cases.push((
        "alternating",
        sampler(
            "c2 x 0 300p\nxg in 0 va_cap c=300p",
            &format!(".va \"{capacitor}\" va_cap"),
        ),
        sampler_config(Some(IntegrationMethod::Trapezoidal)),
        &["'xg'", "`ddt`", "alternate at t = ", "Gear"],
    ));
    cases.push((
        "nested",
        nested_deck("va_nested_unstated"),
        PssConfig::new(1.0e6).with_tstab(2.0e-6),
        &["'x1'", "nested ddt()", "to t = ", "Gear"],
    ));
    let [pac, pxf, stb] = [
        "PAC cannot linearize this steady state: Verilog-A instance",
        "PXF cannot linearize this steady state: Verilog-A instance",
        "The loop gain cannot be measured around this steady state: Verilog-A instance",
    ];
    let check = |case: &str, refusal: SimulationError, says: &str, words: &[&str]| {
        let refusal = refusal.to_string();
        eprintln!("{case}: {refusal}");
        for word in words.iter().chain([&says]) {
            assert!(refusal.contains(word), "{case}: {word:?} is in {refusal:?}");
        }
    };
    for (name, deck, config, words) in cases {
        if name.starts_with("va_reset") || name == "nested" {
            on_orbit(&deck, &config, |orbit, image, z, mesh| {
                for (analysis, says) in [(AnalysisKind::Pac, pac), (AnalysisKind::Stb, stb)] {
                    let refusal = orbit
                        .forced_period(analysis, image, z, mesh, None)
                        .err()
                        .expect("the instance is not carried");
                    check(name, refusal, says, words);
                }
            });
            continue;
        }
        let deck = deck.replace("r2 x 0 2k\n", "vprobe x y 0\nr2 y 0 2k\n");
        let solved = Solved::of(&deck, &config);
        let sweep = (1.0e4, 2.0e4, 2);
        let mut card = transfer_card("vb");
        card.output_node = "x".to_owned();
        let transfer = solved
            .engine
            .run_pxf_card_from_pss_with_abort(&solved.netlist, &card, &solved.point, &NoAbort)
            .map(drop);
        for (analysis, says, answer) in [
            ("PAC", pac, solved.pac("vb", "x", sweep).map(drop)),
            ("PXF", pxf, transfer),
            ("STB", stb, solved.loop_gains("vprobe", sweep).map(drop)),
        ] {
            let refusal = answer.expect_err("the instance is not carried");
            check(&format!("{name}, {analysis}"), refusal, says, words);
        }
    }
}

/// A module keeps a rate in volts a second, near 1e8 to a volt here, and that
/// is not to be taken for a natural response of the circuit.
///
/// A current of `k` = 1e-20 A·s²/V times the voltage's second derivative,
/// behind 1 kOhm, rings at 50 MHz, which Gear's method damps by three quarters
/// over a period, and passes `1/(1 + s²Rk)`. And in the sampler, a thousand
/// times as fast, a current quadratic in the rate is answered on the steps
/// that hold the switch as by the recurrence.
#[test]
fn a_rate_in_volts_a_second_is_no_natural_response() {
    let ringing = module(
        "va_ringing",
        "module va_ringing(p, n);\n\
         inout p, n;\n\
         electrical p, n;\n\
         analog I(p, n) <+ 1e-20 * ddt(ddt(V(p, n)));\n\
         endmodule\n",
    );
    let deck = format!(
        "ringing\n\
         vg g 0 pulse(0 1 0.25u 1n 1n 0.499u 1u)\n\
         vb b 0 dc 1\n\
         s1 b x g 0 swm\n\
         r2 x 0 2k\n\
         c2 x 0 300p\n\
         vin in 0 sin(0 1 1meg)\n\
         rg in q 1k\n\
         xg q 0 va_ringing\n\
         .model swm sw vt=0.5 vh=0.1 ron=1k roff=1e9\n\
         .va \"{ringing}\" va_ringing\n.end\n"
    );
    let config = sampler_config(Some(IntegrationMethod::Gear2));
    let answers = Solved::of(&deck, &config)
        .pac("vin", "q", (1.0e4, 1.21e6, 3))
        .expect("PAC by the recurrence");
    for (frequency, [below, answer, above]) in [1.0e4, 6.1e5, 1.21e6].into_iter().zip(answers) {
        let s = Complex64::new(0.0, std::f64::consts::TAU * frequency);
        let exact = 1.0 / (1.0 + s * s * 1.0e3 * 1.0e-20);
        let allowed = RELTOL * exact.norm() + VNTOL;
        let off = (answer - exact).norm();
        eprintln!(
            "ringing at {frequency} Hz: {answer:.6} against {exact:.6}, {off:.2e} off, of {allowed:.2e}"
        );
        assert!(off <= allowed, "{frequency} Hz: {answer} against {exact}");
        assert!(below.norm() <= allowed && above.norm() <= allowed);
    }

    let quadratic = module(
        "va_quadratic",
        "module va_quadratic(p, n);\n\
         inout p, n;\n\
         electrical p, n;\n\
         real rate;\n\
         analog begin\n\
         rate = ddt(V(p, n));\n\
         I(p, n) <+ 0.3p * rate * (1.0 + 1e-10 * rate);\n\
         end\n\
         endmodule\n",
    );
    let deck = sampler(
        "xc x 0 va_quadratic",
        &format!(".va \"{quadratic}\" va_quadratic"),
    )
    .replace("1meg", "1g")
    .replace("c1 c 0 300p", "c1 c 0 0.3p");
    let timed = Solved::of(&deck, &PssConfig::new(1.0e9).with_tstab(5.0e-9));
    let sweep = (1.0e7, 1.21e9, 3);
    let answer = timed.pac("vb", "x", sweep).expect("PAC by the recurrence");
    let held = Solved {
        point: timed.point.clone().with_rejected_recurrence(),
        ..timed
    };
    assert_same_pac(
        "rate in V/s, held",
        &held.pac("vb", "x", sweep).expect("PAC with switches held"),
        &answer,
    );
}

/// The charge-pump loop of
/// [`a_charge_pump_loop_answers_as_its_sampled_closed_form_and_its_transient`].
pub(super) mod pump {
    use super::*;

    /// The reference, the pump's current, and the VCO's rest frequency and
    /// gain.
    pub(in super::super) const F0: Value = 100.0e3;
    pub(in super::super) const PUMP: Value = 100.0e-6;
    pub(in super::super) const REST: Value = 50.0e3;
    pub(in super::super) const GAIN: Value = 100.0e3;
    /// The filter: R1 and C1 in series, C2 and the leak across it.
    pub(in super::super) const R1: Value = 6.3e3;
    pub(in super::super) const C1: Value = 10.0e-9;
    pub(in super::super) const C2: Value = 630.0e-12;
    pub(in super::super) const LEAK: Value = 2.5e6;

    pub(in super::super) fn deck(model: &str) -> String {
        format!(
            "charge-pump loop\n\
             vref ref 0 pulse(0 1 0 1n 1n 5u {:e})\n\
             a1 ref vco 0 0 0 0 f 0 PHASEDET IOUT={PUMP:e}\n\
             r1 f z {R1:e}\n\
             c1 z 0 {C1:e}\n\
             c2 f 0 {C2:e}\n\
             rl f 0 {LEAK:e}\n\
             vinj ctl f 0\n\
             xv ctl vco idtmod_vco f0={REST:e} kv={GAIN:e}\n\
             .va \"{model}\" idtmod_vco\n.end\n",
            1.0 / F0
        )
    }

    /// V(f) for a unit sine at `offset`, a multiple of 10 kHz, in series with
    /// the control: a transient of the loop's own equations, which takes them
    /// from edge to edge by the classical Runge-Kutta rule and dates the VCO's
    /// edges by Newton's method. A 10 uV sine of either sign moves the edges
    /// by 160 ps at most, and what the two have in common cancels. After 100
    /// periods, the Fourier coefficient is taken over ten.
    pub(super) fn transient(offset: Value) -> Complex64 {
        const STEP: Value = 50.0e-9;
        const SINE: Value = 10.0e-6;
        let omega = std::f64::consts::TAU * offset;
        let coefficient = |amplitude: Value| {
            // V(f), C1's voltage, the VCO's turns since its last edge, and the
            // integrals of V(f) times the cosine and the sine.
            type State = [Value; 5];
            let rates = |time: Value, state: &State, pumped: Value| -> State {
                let (sine, cosine) = (omega * time).sin_cos();
                let [v, held, ..] = *state;
                let through = (v - held) / R1;
                [
                    (pumped * PUMP - through - v / LEAK) / C2,
                    through / C1,
                    REST + GAIN * (v + amplitude * sine),
                    v * cosine,
                    v * sine,
                ]
            };
            let step = |time: Value, state: &State, pumped: Value, h: Value| -> State {
                let moved = |by: &State, h: Value| -> State {
                    std::array::from_fn(|index| state[index] + h * by[index])
                };
                let k1 = rates(time, state, pumped);
                let k2 = rates(time + 0.5 * h, &moved(&k1, 0.5 * h), pumped);
                let k3 = rates(time + 0.5 * h, &moved(&k2, 0.5 * h), pumped);
                let k4 = rates(time + h, &moved(&k3, h), pumped);
                std::array::from_fn(|index| {
                    state[index] + h / 6.0 * (k1[index] + 2.0 * (k2[index] + k3[index]) + k4[index])
                })
            };
            let mut state = [0.5, 0.5, 0.0, 0.0, 0.0];
            let (mut time, mut pumped) = (0.0, 0.0_f64);
            for period in 1..=110 {
                if period == 101 {
                    state[3..].fill(0.0);
                }
                // The reference's edge.
                pumped = (pumped + 1.0).min(1.0);
                let end = f64::from(period) / F0;
                while time < end {
                    let mut h = STEP.min(end - time);
                    let mut next = step(time, &state, pumped, h);
                    let edge = next[2] >= 1.0;
                    if edge {
                        for _ in 0..6 {
                            h += (1.0 - next[2]) / rates(time + h, &next, pumped)[2];
                            next = step(time, &state, pumped, h);
                        }
                        next[2] -= 1.0;
                    }
                    state = next;
                    time += h;
                    if edge {
                        pumped = (pumped - 1.0).max(-1.0);
                    }
                }
            }
            Complex64::new(state[4], state[3]) * (2.0 * F0 / 10.0)
        };
        (coefficient(SINE) - coefficient(-SINE)) / (2.0 * SINE)
    }
}

/// A charge-pump loop at 100 kHz: a phase detector pumps 100 uA into a
/// filter that a resistor leaks from, and the filter steers an `idtmod` VCO
/// through `vinj`, a source in series with its control.
///
/// Sampled once a period, the loop has a closed form. A change `δφ` of the
/// VCO's phase, in turns, moves its edge by `δφ/f₀`, and the pump's pulse ends
/// that much sooner or later: an impulse of charge `I·δφ/f₀` at the edge. With
/// `A(s) = I·Z(s)·kv/s` that gives the loop gain `T(s) = A(s)/(1 + S(s))`,
/// `S` the sum of `A(s + jmω₀)` over every `m` but zero, and V(f) answers a
/// volt in series with the control by `−T/(1 + T)`.
///
/// That is exact for a pulse of no width. Here the pump makes up for the leak
/// with a pulse of `w` = 0.5 V/(2.5 MOhm·100 uA·f₀) = 20 ns, which raises the
/// filter's 630 pF by at most `I·w/C2` by its end, where the edge is, and the
/// VCO runs above its mean frequency there by a share of at most
/// `ε = kv·I·w/(C2·f₀)` = 3.2e-3. Its edge moves by that share less, which
/// takes it off `A` and `S` alike: `T` moves by `ε·|T|²/|A|`, and the answer by
/// that over `|1 + T|²`.
///
/// [`pump::transient`] takes no such limit. Its rule misses the filter's
/// fastest relaxation, 3.7 us, by `(50 ns/3.7 us)⁵/120` = 4e-12 a step, and
/// the loop's slowest, 37 us, has died out by `e⁻²⁶` when it measures, so the
/// difference is what PAC and the loop gain are certified to.
#[test]
fn a_charge_pump_loop_answers_as_its_sampled_closed_form_and_its_transient() {
    use pump::{C1, C2, F0, GAIN, LEAK, PUMP, R1};
    let model = idtmod_vco("idtmod_vco_pump", "1.0");
    let solved = Solved::of(&pump::deck(&model), &PssConfig::new(F0).with_tstab(1.0e-3));
    assert!(solved.point.analysis().recurrence_confirmed);
    let offsets = [10.0e3, 20.0e3, 30.0e3];
    let sweep = (offsets[0], offsets[2], offsets.len());
    let answers = solved
        .pac("vinj", "f", sweep)
        .expect("PAC runs on the loop");
    let gains = solved
        .loop_gains("vinj", sweep)
        .expect("the loop gain is measured on the loop");

    let one = Complex64::new(1.0, 0.0);
    let forward = |s: Complex64| {
        let admittance = one / (one / (s * C1) + R1) + s * C2 + one / LEAK;
        one * PUMP * GAIN / (admittance * s)
    };
    let width = 0.5 / (LEAK * PUMP * F0);
    let early = GAIN * PUMP * width / (C2 * F0);
    let check = |what: String, got: Complex64, expected: Complex64, moved: Value| {
        let miss = (got - expected).norm();
        let allowed = moved + RELTOL * expected.norm() + VNTOL;
        eprintln!("{what}: {got:.6} against {expected:.6}, {miss:.2e} off, of {allowed:.2e}");
        assert!(
            miss <= allowed,
            "{what}: {got} against {expected}, {miss:e} off, beyond {allowed:e}"
        );
    };
    for ((offset, answer), loop_gain) in offsets.into_iter().zip(answers).zip(gains) {
        let s = Complex64::new(0.0, std::f64::consts::TAU * offset);
        // The terms fall as 1/m², and those left out move 1 + S by 5e-6 of it.
        let aliases: Complex64 = (1..=20_000)
            .map(|m| Complex64::new(0.0, std::f64::consts::TAU * F0 * f64::from(m)))
            .map(|carrier| forward(s + carrier) + forward(s - carrier))
            .sum();
        let sampled = forward(s) / (one + aliases);
        let moved = early * sampled.norm_sqr() / forward(s).norm();
        let turned = (one + sampled).norm_sqr();
        let v = answer[1];
        check(
            format!("T at {offset} Hz, sampled"),
            loop_gain,
            sampled,
            moved,
        );
        check(
            format!("V(f) at {offset} Hz, sampled"),
            v,
            -sampled / (one + sampled),
            moved / turned,
        );
        let run = pump::transient(offset);
        check(format!("V(f) at {offset} Hz, transient"), v, run, 0.0);
        check(
            format!("T at {offset} Hz, transient"),
            loop_gain,
            -run / (one + run),
            0.0,
        );
    }
}
