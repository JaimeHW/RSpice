//! Code models the circuit builder translates onto native devices.
//!
//! A translated A-card runs the analyses the native devices run, the
//! periodic ones among them, which the code-model host refuses. Its answers
//! in the analyses both run are pinned by the ngspice oracle tables and the
//! deck tests in `xspice_analog_models`; these tests pin what translation
//! adds and what it must keep.

use rspice_core::Complex64;
use rspice_core::analysis::{HbConfig, PacConfig, PacSweepType, PssConfig};
use rspice_core::engine::Engine;
use rspice_core::expr::{LookupInterpolation, LookupTable, SmoothedLaw};
use rspice_core::netlist::Netlist;
use rspice_core::notice::{EngineNotice, NoticeCollector};
use rspice_core::xspice::{register_data_file, unregister_data_file};

fn parse(deck: &str) -> Netlist {
    Netlist::parse(deck).unwrap_or_else(|error| panic!("deck parses: {error}\n{deck}"))
}

fn node(names: &[String], name: &str) -> usize {
    names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("node {name} in {names:?}"))
}

/// Linear code models become controlled sources and resistors, so a periodic
/// steady state runs through them and each output follows its law at every
/// instant: the gain with its offsets, the weighted sum, and the
/// potentiometer's divider.
#[test]
fn translated_linear_code_models_run_a_periodic_steady_state() {
    let deck = "\
* periodic linear code models
vin in 0 sin(0.5 1 1k)
vb b 0 0.25
again in g gain1
.model gain1 gain(gain=2 in_offset=0.1 out_offset=-0.3)
rg g 0 1k
asum [in b] s sum1
.model sum1 summer(in_gain=[3 -1] in_offset=[0 0.5] out_gain=0.5 out_offset=0.2)
rs s 0 1k
apot 0 w in pot1
.model pot1 potentiometer(r=10k position=0.25)
rw w 0 1meg
.end
";
    let result = Engine::default()
        .run_pss(&parse(deck), PssConfig::new(1e3).with_harmonics(10))
        .unwrap_or_else(|error| panic!("PSS runs through the translations: {error}"))
        .result;
    let wave = |name: &str| {
        &result
            .waveform(1 + node(&result.node_names, name))
            .unwrap_or_else(|| panic!("V({name})"))
            .values
    };
    let (input, gain, sum, wiper) = (wave("in"), wave("g"), wave("s"), wave("w"));
    // The wiper divides V(in) between 2.5k (ground at r0 to the wiper) and
    // 7.5k (the wiper to V(in) at r1), with the 1 Meg load across the 2.5k.
    let lower = 2.5e3 * 1e6 / (2.5e3 + 1e6);
    for index in 0..input.len() {
        let v = input[index];
        // Each output is solved to the shooting's tolerance on its own scale.
        let close = |label: &str, got: f64, want: f64| {
            assert!(
                (got - want).abs() <= 1e-6 * want.abs().max(1.0),
                "{label} at sample {index}: {got} against {want}"
            );
        };
        close("gain", gain[index], 2.0 * (v + 0.1) - 0.3);
        close("summer", sum[index], 0.5 * (3.0 * v - (0.25 + 0.5)) + 0.2);
        close("potentiometer", wiper[index], v * lower / (7.5e3 + lower));
    }
}

/// `divider`, `integrator` and `differentiator` are RSpice's long names of
/// `divide`, `int` and `d_dt`. A deck gives the same bits under both names in
/// every analysis, and runs the periodic ones under either: the long names
/// used to stay on the code-model host, which harmonic balance and periodic
/// steady state refuse.
#[test]
fn a_long_name_gives_the_bits_of_its_ngspice_name() {
    let cases = [
        (
            "divider",
            "divide",
            "in b out",
            "num_offset=0.1 den_gain=2 out_gain=3",
        ),
        (
            "integrator",
            "int",
            "e out",
            "gain=-1e3 out_ic=0.1 out_lower_limit=-10 out_upper_limit=10 limit_range=1e-3",
        ),
        (
            "differentiator",
            "d_dt",
            "in out",
            "gain=1e-4 out_offset=0.2 out_lower_limit=-10 out_upper_limit=10 limit_range=1e-3",
        ),
    ];
    let engine = Engine::default();
    for (long, short, ports, settings) in cases {
        // The integrator closes its loop through `e`, so it has a period.
        let deck = |model: &str| {
            parse(&format!(
                "* {long}\nvin in 0 dc 0.5 ac 1 sin(0.5 1 1k)\nvb b 0 2\nr1 in e 1k\n\
                 r2 out e 1k\na1 {ports} law\n.model law {model}({settings})\nrout out 0 1k\n.end\n"
            ))
        };
        let (long_deck, short_deck) = (deck(long), deck(short));
        let bits = |values: &[f64]| values.iter().map(|v| v.to_bits()).collect::<Vec<_>>();

        let op = |netlist| engine.run_dc_op(netlist).expect("operating point");
        let (left, right) = (op(&long_deck), op(&short_deck));
        assert_eq!(
            left.try_voltage_named("out").unwrap().to_bits(),
            right.try_voltage_named("out").unwrap().to_bits(),
            "{long} at the operating point"
        );

        let (left, right) = (
            ac_out(&engine, &long_deck, 1e3),
            ac_out(&engine, &short_deck, 1e3),
        );
        assert_eq!(
            [left.re.to_bits(), left.im.to_bits()],
            [right.re.to_bits(), right.im.to_bits()],
            "{long} in AC"
        );

        let tran = |netlist| engine.run_tran(netlist, 3e-3, 1e-5).expect("transient");
        let (left, right) = (tran(&long_deck), tran(&short_deck));
        assert_eq!(bits(&left.time), bits(&right.time), "{long}'s time grid");
        assert_eq!(left.node_names, right.node_names);
        for (left, right) in left.voltages.iter().zip(&right.voltages) {
            assert_eq!(bits(left), bits(right), "{long} in a transient");
        }

        // A `d_dt` is refused there, under either name.
        let pss = |netlist| {
            let result = engine
                .run_pss(netlist, PssConfig::new(1e3).with_harmonics(10))
                .map_err(|error| error.to_string())?
                .result;
            let out = 1 + node(&result.node_names, "out");
            Ok::<_, String>(bits(&result.waveform(out).expect("V(out)").values))
        };
        let periodic = pss(&long_deck);
        assert_eq!(
            periodic,
            pss(&short_deck),
            "{long} in periodic steady state"
        );
        assert_eq!(periodic.is_err(), short == "d_dt", "{long}: {periodic:?}");
    }
}

/// A deck whose digital net `mix`, which a buffer drives from a pulse, meets
/// analog parts, so the build puts a bridge there.
fn bridged_deck(options: &str, digital: &str, bridge: &str) -> String {
    format!(
        "* bridge\n.param vcc=5\n{options}\nvin a 0 pulse(0 5 2u 10n 10n 5u 10u)\n\
         aadc [a] [gate] adc\n.model adc adc_bridge(in_low=2 in_high=3)\n\
         abuf gate {digital} buf\n.model buf d_buffer(rise_delay=1n fall_delay=1n)\n\
         rload mix 0 1k\ncload mix 0 100p\n{bridge}\n.end\n"
    )
}

/// `V(mix)` at each time point of a transient.
fn mix_wave(netlist: &Netlist, label: &str) -> Vec<(f64, f64)> {
    let result = Engine::default()
        .run_tran(netlist, 12e-6, 1e-7)
        .unwrap_or_else(|error| panic!("{label}: {error}"));
    let mix = &result.voltages[node(&result.node_names, "mix")];
    result
        .time
        .iter()
        .copied()
        .zip(mix.iter().copied())
        .collect()
}

/// Both waves hold the same bits, or the first point where they part.
fn assert_same_wave(label: &str, left: &[(f64, f64)], right: &[(f64, f64)]) {
    let bits = |&(time, value): &(f64, f64)| (time.to_bits(), value.to_bits());
    for (index, (one, other)) in left.iter().zip(right).enumerate() {
        assert_eq!(
            bits(one),
            bits(other),
            "{label}, point {index}: {one:?}, {other:?}"
        );
    }
    assert_eq!(left.len(), right.len(), "{label}: points");
}

/// An auto-bridge template writes A-cards as a deck does, and gets a deck's
/// answers from them: a template subcircuit gives the bits of the same
/// subcircuit placed on the net by hand, whether the card in it has no
/// memory, has a state, or stays on the code model.
#[test]
fn a_template_subcircuit_gives_the_bits_of_the_same_card_in_the_deck() {
    let directory =
        std::env::temp_dir().join(format!("rspice-template-cards-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("a directory for the include file");
    let path = directory.join("main.cir");
    for (label, card) in [
        (
            "gain",
            "acard m a law\n.model law gain(gain={vcc/10} out_offset=0.1)",
        ),
        (
            "s_xfer",
            "acard m a law\n.model law s_xfer(gain=1 num_coeff=[1] den_coeff=[1e-6 1] int_ic=[0])",
        ),
        (
            "controlled delay",
            "acard m a m law\n.model law delay(delay=1u has_delay_cnt=TRUE delmin=0.1u delmax=1u)",
        ),
    ] {
        std::fs::write(
            directory.join("bridge.sub"),
            format!(
                ".subckt tmpl d a vcc=3\nadac [d] [m] dm\n\
                 .model dm dac_bridge(out_low=0 out_high={{vcc}} t_rise=10n t_fall=10n)\n\
                 rm m 0 {{vcc*1k}}\n{card}\n.ends\n"
            ),
        )
        .expect("the include file");
        let parse = |deck: &str| {
            Netlist::parse_with_path(deck, &path)
                .unwrap_or_else(|error| panic!("{label}: {error}\n{deck}"))
        };
        let template = parse(&bridged_deck(
            "",
            "mix",
            ".control\npre_set auto_bridge_d_out = ( \".include bridge.sub\" \
             \"xtb%d %s %s tmpl vcc=%g\" 1 )\n.endc",
        ));
        let by_hand = parse(&bridged_deck(
            "",
            "mix",
            ".include bridge.sub\nxtb mix mix tmpl vcc=5",
        ));
        let (template, by_hand) = (mix_wave(&template, label), mix_wave(&by_hand, label));
        assert!(
            by_hand.iter().any(|&(_, v)| v > 0.5),
            "{label} drives the net"
        );
        assert_same_wave(label, &template, &by_hand);
    }
    std::fs::remove_dir_all(&directory).expect("remove the include file");
}

/// Templates that bridge a net the deck reads and a net it drives, each with a
/// card that translates, give the bits of both subcircuits placed by hand.
#[test]
fn templates_for_both_directions_give_the_bits_of_their_cards_in_the_deck() {
    let directory =
        std::env::temp_dir().join(format!("rspice-template-directions-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("a directory for the include file");
    std::fs::write(
        directory.join("bridge.sub"),
        ".subckt inward a d\nagain a m law\n.model law gain(gain=2)\naadc [m] [d] am\n\
         .model am adc_bridge(in_low=4 in_high=6)\n.ends\n\
         .subckt outward d a\nadac [d] [m] dm\n\
         .model dm dac_bridge(out_low=0 out_high=5 t_rise=10n t_fall=10n)\n\
         acard m a law\n.model law s_xfer(gain=1 num_coeff=[1] den_coeff=[1e-6 1] \
         int_ic=[0])\n.ends\n",
    )
    .expect("the include file");
    let wave = |label: &str, bridges: &str| {
        let deck = format!(
            "* bridges each way\nvin a 0 pulse(0 5 2u 10n 10n 5u 10u)\nabuf a mix buf\n\
             .model buf d_buffer(rise_delay=1n fall_delay=1n)\nrload mix 0 1k\n\
             cload mix 0 100p\n{bridges}\n.end\n"
        );
        let netlist = Netlist::parse_with_path(&deck, &directory.join("main.cir"))
            .unwrap_or_else(|error| panic!("{label}: {error}\n{deck}"));
        mix_wave(&netlist, label)
    };
    let template = wave(
        "templates",
        ".control\npre_set auto_bridge_d_in = ( \".include bridge.sub\" \
         \"xin%d %s %s inward\" 1 )\npre_set auto_bridge_d_out = ( \".include bridge.sub\" \
         \"xout%d %s %s outward\" 1 )\n.endc",
    );
    let by_hand = wave(
        "by hand",
        ".include bridge.sub\nxin a a inward\nxout mix mix outward",
    );
    assert!(by_hand.iter().any(|&(_, v)| v > 0.5), "the net is driven");
    assert_same_wave("both directions", &template, &by_hand);
    std::fs::remove_dir_all(&directory).expect("remove the include file");
}

/// A template of one card alone gives the bits of that card in the deck, too.
/// The card's output is the net its input reads, so each holds itself: the
/// deck by hand keeps the digital net apart, where no bridge is wanted.
#[test]
fn a_single_card_template_gives_the_bits_of_the_same_card_in_the_deck() {
    for (label, options, model, card) in [
        ("gain", "", "gain(gain=0.5 out_offset=1)", "%s %s"),
        (
            "int",
            "",
            "int(gain=-1e6 in_offset=-1 out_ic=0.25 out_lower_limit=-10 out_upper_limit=10 \
             limit_range=1e-3)",
            "%s %s",
        ),
        (
            "ramped capacitoric",
            ".options ramptime=1u",
            "capacitoric(c=1n ic=2)",
            "%s 0",
        ),
    ] {
        let template = parse(&bridged_deck(
            options,
            "mix",
            &format!(
                ".control\npre_set auto_bridge_d_out = ( \".model law {model}\" \
                 \"atb%d {card} law\" 1 )\n.endc"
            ),
        ));
        let card = card.replace("%s", "mix");
        let by_hand = parse(&bridged_deck(
            options,
            "apart",
            &format!("atb {card} law\n.model law {model}"),
        ));
        assert_same_wave(
            label,
            &mix_wave(&template, label),
            &mix_wave(&by_hand, label),
        );
    }
}

/// A translated `s_xfer` is its rational transfer in harmonic balance too:
/// the fundamental of a second-order Butterworth low-pass at 1 kHz equals the
/// same deck's AC answer, both from the same native elements.
#[test]
fn translated_s_xfer_answers_harmonic_balance_with_its_transfer() {
    // The prototype's damping as the deck writes it.
    let damping = "1.414214";
    let deck = format!(
        "\
* s_xfer in harmonic balance
vin in 0 sin(0 1 1k) ac 1
afilt in out filter1
.model filter1 s_xfer(gain=1 num_coeff=[1] den_coeff=[1 {damping} 1] int_ic=[0 0]
+ denormalized_freq=6283.185307)
rout out 0 1meg
.end
"
    );
    let netlist = parse(&deck);
    let engine = Engine::default();
    let ac = engine
        .run_ac(&netlist, &[1e3])
        .expect("AC solves")
        .pop()
        .expect("one point");
    let expected = ac.voltages[node(&ac.node_names, "out")];
    // At the denormalized corner the prototype gives 1/(j·1.414214).
    let analytic = Complex64::new(1.0, 0.0) / Complex64::new(0.0, damping.parse::<f64>().unwrap());
    assert!(
        (expected - analytic).norm() <= 1e-9,
        "AC {expected} against {analytic}"
    );
    let config = HbConfig::new(1e3);
    let hb = engine
        .run_hb(&netlist, config.clone())
        .unwrap_or_else(|error| panic!("harmonic balance runs: {error}"));
    assert!(hb.converged);
    let out = hb
        .result
        .spectral_voltages
        .iter()
        .find(|row| row.node_name.eq_ignore_ascii_case("out"))
        .expect("V(out) solved");
    // SIN(0 1 1k) is sin(ωt): its phasor is -j against the AC drive's 1.
    let fundamental = out.coefficients[1];
    let want = expected * Complex64::new(0.0, -1.0);
    assert!(
        (fundamental - want).norm() <= config.tolerance * 1.0 + config.abstol,
        "HB fundamental {fundamental} against {want}"
    );
}

/// The translation reads its parameters from the code model's own
/// declarations and `init`, so a parameter the code model refuses is refused
/// in the same words.
#[test]
fn a_parameter_the_code_model_refuses_is_refused_unchanged() {
    let deck = "\
* improper s_xfer denormalization
vin in 0 dc 1
afilt in out filter1
.model filter1 s_xfer(num_coeff=[1] den_coeff=[1 1] denormalized_freq=0)
rout out 0 1k
.op
.end
";
    let error = Engine::default()
        .run_dc_op(&parse(deck))
        .expect_err("a zero denormalization frequency is refused")
        .to_string();
    assert!(
        error.contains("Failed to initialize code-model instance 'AFILT'")
            && error.contains("denormalized_freq must be finite and non-zero"),
        "{error}"
    );
}

fn s_xfer_deck(title: &str, output: &str, gain: f64, numerator: &str, denominator: &str) -> String {
    format!(
        "* {title}\nV1 in 0 dc 0 ac 1\nA1 in {output} filt\n.model filt s_xfer(gain={gain:e} \
         num_coeff=[{numerator}] den_coeff=[{denominator}])\nRload out 0 1\n.end\n"
    )
}

fn ac_out(engine: &Engine, netlist: &Netlist, frequency: f64) -> Complex64 {
    let point = engine
        .run_ac(netlist, &[frequency])
        .unwrap_or_else(|error| panic!("AC at {frequency:e} Hz solves: {error}"))
        .remove(0);
    point.voltages[node(&point.node_names, "out")]
}

fn close(actual: f64, expected: f64) {
    // A complex norm would itself underflow for some of these finite gains.
    assert!(
        actual.is_finite() && (actual - expected).abs() <= 5e-14 * expected.abs(),
        "{actual:e} != {expected:e}"
    );
}

/// A power of s common to numerator and denominator is cancelled before the
/// transfer is realized: its modes feed nothing and nothing reads them, so
/// the answer is the reduced transfer's, at DC too, and its poles are the
/// reduced transfer's. A transfer that is identically zero drives zero, even
/// on what would be its pole.
#[test]
fn s_xfer_cancels_common_powers_of_s_and_drives_a_zero_transfer_as_zero() {
    let engine = Engine::default();
    let unit = Complex64::new(1.0, 0.0);
    for (gain, numerator, denominator, frequency, expected, poles) in [
        (1.0, "1 0", "1 0", 0.0, unit, vec![]),
        // 2·3s²/(s³ + 2s²) = 6/(s + 2).
        (
            2.0,
            "3 0 0",
            "1 2 0 0",
            0.0,
            Complex64::new(3.0, 0.0),
            vec![-2.0],
        ),
        (
            2.0,
            "3 0 0",
            "1 2 0 0",
            1.0 / std::f64::consts::TAU,
            Complex64::new(6.0, 0.0) / Complex64::new(2.0, 1.0),
            vec![-2.0],
        ),
        (0.0, "1", "1 0", 0.0, Complex64::new(0.0, 0.0), vec![]),
        (
            1.0,
            "0",
            "1 0 1",
            1.0 / std::f64::consts::TAU,
            Complex64::new(0.0, 0.0),
            vec![],
        ),
    ] {
        let deck = s_xfer_deck("cancelled powers", "out", gain, numerator, denominator);
        let netlist = parse(&deck);
        let actual = ac_out(&engine, &netlist, frequency);
        if expected.re == 0.0 && expected.im == 0.0 {
            assert_eq!(actual, expected, "{deck}");
        } else {
            close(actual.re, expected.re);
            close(
                actual.im.abs() + expected.re.abs(),
                expected.im.abs() + expected.re.abs(),
            );
            assert_eq!(actual.im.signum(), expected.im.signum(), "{deck}");
        }
        let spectrum = engine.run_pole_spectrum(&netlist).unwrap();
        assert!(spectrum.evidence.is_qualified(), "{deck}");
        assert_eq!(
            spectrum.poles.len(),
            poles.len(),
            "{deck}: {:?}",
            spectrum.poles
        );
        for (pole, expected) in spectrum.poles.iter().zip(&poles) {
            assert!(
                (pole - Complex64::new(*expected, 0.0)).norm() < 1e-10,
                "{deck}: {pole}"
            );
        }
    }
}

/// The realization is balanced: its states are scaled by powers of two so
/// that each stamped value sits near one, so a transfer whose coefficients
/// span the double range keeps its answer to rounding, at either sign.
#[test]
fn s_xfer_with_coefficients_across_the_double_range_keeps_its_transfer() {
    let large_frequency = 1e200;
    let inverse_omega = 1.0 / (std::f64::consts::TAU * large_frequency);
    let corner_ratio = std::f64::consts::TAU * 0.1;
    let lowpass = Complex64::new(1.0, -corner_ratio) / (1.0 + corner_ratio * corner_ratio);
    let highpass = Complex64::new(corner_ratio * corner_ratio, corner_ratio)
        / (1.0 + corner_ratio * corner_ratio);
    let list = |values: &[f64]| {
        values
            .iter()
            .map(|value| format!("{value:e}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let engine = Engine::default();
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
            let deck = s_xfer_deck(
                "balanced",
                "out",
                sign * gain,
                &list(&numerator),
                &list(&denominator),
            );
            let actual = ac_out(&engine, &parse(&deck), frequency);
            close(actual.re, sign * expected.re);
            close(actual.im, sign * expected.im);
        }
    }
}

/// Every refusal names the instance and says why: a frequency on a pole of
/// the transfer, a state below the smallest double there, and a transfer
/// whose own coefficient is beyond the double range, which no balancing of
/// its states can bring back. A refusal never names a private node.
#[test]
fn s_xfer_refusals_name_the_instance_and_the_reason() {
    let engine = Engine::default();
    let refused = |error: rspice_core::SimulationError, context: &str| {
        let message = error.to_string();
        assert!(message.contains("A1"), "{context}: {message}");
        assert!(!message.contains("__"), "{context}: {message}");
        message
    };
    for (numerator, denominator, frequency, poles, imaginary) in [
        ("1", "1 0", 0.0, 1, 0.0),
        ("1", "1 0 1", 1.0 / std::f64::consts::TAU, 2, 1.0),
    ] {
        let netlist = parse(&s_xfer_deck("pole", "out", 1.0, numerator, denominator));
        let message = refused(
            engine.run_ac(&netlist, &[frequency]).unwrap_err(),
            "AC on a pole",
        );
        assert!(message.contains("pole"), "{message}");
        // Noise reads only positive frequencies.
        if frequency > 0.0 {
            refused(
                engine
                    .run_noise_named_with_input_source_and_abort(
                        &netlist,
                        "out",
                        None,
                        "V1",
                        &[frequency],
                        300.15,
                        &rspice_core::NoAbort,
                    )
                    .unwrap_err(),
                "noise on a pole",
            );
        }
        let spectrum = engine.run_pole_spectrum(&netlist).unwrap();
        assert!(spectrum.evidence.is_qualified());
        assert_eq!(spectrum.poles.len(), poles);
        for pole in &spectrum.poles {
            assert!(pole.re.abs() < 1e-12 && (pole.im.abs() - imaginary).abs() < 1e-12);
        }
    }
    // s²/(s² + 1) at 1e200 Hz: its lowest state is 1/ω² there.
    let netlist = parse(&s_xfer_deck("underflow", "out", 1.0, "1 0 0", "1 0 1"));
    refused(
        engine.run_ac(&netlist, &[1e200]).unwrap_err(),
        "a state below the double range",
    );
    for output in ["out", "%id[out 0]"] {
        for (gain, numerator) in [(100.0, "1e308"), (10.0, "1e308 0"), (-10.0, "1e308 0")] {
            let deck = s_xfer_deck("beyond range", output, gain, numerator, "1 1");
            refused(engine.run_dc_op(&parse(&deck)).unwrap_err(), &deck);
        }
    }
}

/// A sine-driven `s_xfer`, from `in` to `out`, whose loop `feedback` closes
/// or leaves open.
fn periodic_s_xfer_deck(gain: f64, denominator: &str, fundamental: f64, feedback: bool) -> String {
    let around = if feedback {
        "Rs s in 1k\nRf out in 1k\n"
    } else {
        "Rs s in 1\nRload out 0 1\n"
    };
    format!(
        "* periodic s_xfer\nV1 s 0 sin(0 1 {fundamental}) ac 1\n{around}A1 in out filt\n.model filt \
         s_xfer(gain={gain:e} num_coeff=[1] den_coeff=[{denominator}])\n.end\n"
    )
}

/// Harmonic balance and periodic AC solve the native network. A harmonic or
/// sideband on a translated transfer's pole leaves that network singular
/// when nothing closes a loop around the transfer, and they then name the
/// instance as AC does. Inside a feedback loop the same transfer solves. An
/// integrator's pole is at DC: it keeps the level a transient starts from,
/// and only a mean in its input leaves it without a steady state.
#[test]
fn harmonic_balance_and_periodic_ac_name_a_translated_pole_they_land_on() {
    let engine = Engine::default();
    let named = |error: rspice_core::SimulationError, context: &str| {
        let message = error.to_string();
        assert!(
            message.contains("A1") && message.contains("pole") && !message.contains("__"),
            "{context}: {message}"
        );
    };
    // s² + 1 has its poles on a fundamental of 1/(2π) Hz.
    let resonance = 1.0 / std::f64::consts::TAU;
    let netlist = parse(&periodic_s_xfer_deck(1.0, "1 0 1", resonance, false));
    named(
        engine
            .run_hb(&netlist, HbConfig::new(resonance))
            .unwrap_err(),
        "1 0 1",
    );
    // From zero, the integral of sin(ωt) is (1 − cos(ωt))/ω.
    let deck = periodic_s_xfer_deck(1.0, "1 0", 1e3, false);
    let hb = engine.run_hb(&parse(&deck), HbConfig::new(1e3)).unwrap();
    let out = (hb.result.spectral_voltages.iter())
        .find(|row| row.node_name.eq_ignore_ascii_case("out"))
        .expect("V(out) solved");
    let level = 1.0 / (std::f64::consts::TAU * 1e3);
    for (coefficient, want) in out.coefficients.iter().zip([level, -level]) {
        let off = (coefficient - Complex64::new(want, 0.0)).norm();
        assert!(off <= 1e-12 * level, "{coefficient} against {want}");
    }
    let drifting = deck.replace("sin(0 1", "sin(0.5 1");
    let error = engine
        .run_hb(&parse(&drifting), HbConfig::new(1e3))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("'A1' does not repeat") && !error.contains("__"),
        "{error}"
    );
    let netlist = parse(&periodic_s_xfer_deck(1.0, "1 0 1", 1e3, false));
    let pac = PacConfig::new()
        .with_fundamental(1e3)
        .with_sweep(resonance, resonance, 1)
        .with_sweep_type(PacSweepType::Linear)
        .with_sidebands(-1, 1)
        .with_input_source("V1")
        .with_output_node("out");
    named(engine.run_pac(&netlist, pac).unwrap_err(), "PAC");

    // −k/s with k = 2π·1 kHz between equal resistors: the loop holds V(in)
    // at zero at DC, and V(out)/V(s) = −k/(2s + k), −1/(1 + 2j) at 1 kHz.
    let k = std::f64::consts::TAU * 1e3;
    let netlist = parse(&periodic_s_xfer_deck(-k, "1 0", 1e3, true));
    let ac = ac_out(&engine, &netlist, 1e3);
    let analytic = -Complex64::new(1.0, 0.0) / Complex64::new(1.0, 2.0);
    assert!((ac - analytic).norm() <= 1e-9, "AC {ac} against {analytic}");
    let config = HbConfig::new(1e3);
    let hb = engine
        .run_hb(&netlist, config.clone())
        .unwrap_or_else(|error| panic!("harmonic balance solves the loop: {error}"));
    assert!(hb.converged);
    let out = hb
        .result
        .spectral_voltages
        .iter()
        .find(|row| row.node_name.eq_ignore_ascii_case("out"))
        .expect("V(out) solved");
    // SIN(0 1 1k) is sin(ωt): its phasor is −j against the AC drive's 1.
    let want = ac * Complex64::new(0.0, -1.0);
    assert!(
        (out.coefficients[1] - want).norm() <= config.tolerance + config.abstol,
        "HB fundamental {} against {want}",
        out.coefficients[1]
    );
}

/// `capacitoric` (C = 1 µF, ic = 2 V) and `inductoric` (L = 10 mH,
/// ic = 1 mA), each fed from `vin` through 1 kΩ.
fn reactive_deck(source: &str) -> String {
    format!(
        "\
* capacitoric and inductoric
vin in 0 {source}
rs in n 1k
a1 n 0 cap1
.model cap1 capacitoric(c=1u ic=2)
rs2 in m 1k
a2 m 0 ind1
.model ind1 inductoric(l=10m ic=1m)
.end
"
    )
}

/// A few roundings of a solve this small: the held values are stamped
/// exactly, and V(m) = vin − 1 kΩ·1 mA is one product and one difference.
const HELD_TOLERANCE: f64 = 16.0 * f64::EPSILON;

/// The code models' DC output is their `ic`, at the operating point and at
/// every point of a DC sweep, in every dialect: capacitoric holds V(n) at
/// 2 V, inductoric holds its 1 mA, so V(m) = vin − 1 V. ngspice-46 gives
/// 2.000 and −0.500 at `.op` with vin = 0.5 V, and −1, −0.5, 0 over the
/// sweep. The capacitor the builder used to lower capacitoric to held its IC
/// at the transient bias alone, and gave V(n) = 0.5 at `.op`.
#[test]
fn capacitoric_and_inductoric_hold_their_ic_at_every_operating_point() {
    use rspice_core::engine::{SimulationConfig, SpiceDialect};
    let netlist = parse(&reactive_deck("dc 0.5"));
    for dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ] {
        let engine = Engine::new(SimulationConfig {
            spice_dialect: dialect,
            ..SimulationConfig::default()
        });
        let op = engine
            .run_dc_op(&netlist)
            .unwrap_or_else(|error| panic!("{dialect:?} operating point: {error}"));
        let held = |name: &str| op.try_voltage_named(name).expect("node voltage");
        let (n, m) = (held("n"), held("m"));
        assert!(
            (n - 2.0).abs() <= HELD_TOLERANCE * 2.0,
            "{dialect:?} V(n) {n}"
        );
        assert!((m + 0.5).abs() <= HELD_TOLERANCE, "{dialect:?} V(m) {m}");
        let sweep = engine
            .run_dc_sweep(&netlist, "vin", 0.0, 1.0, 0.5)
            .unwrap_or_else(|error| panic!("{dialect:?} DC sweep: {error}"));
        assert_eq!(sweep.len(), 3);
        for (vin, point) in &sweep {
            let n = point.try_voltage_named("n").expect("V(n)");
            let m = point.try_voltage_named("m").expect("V(m)");
            assert!(
                (n - 2.0).abs() <= HELD_TOLERANCE * 2.0,
                "{dialect:?} V(n) {n} at {vin}"
            );
            assert!(
                (m - (vin - 1.0)).abs() <= HELD_TOLERANCE,
                "{dialect:?} V(m) {m} at {vin}"
            );
        }
    }
}

/// From the held values the elements integrate as the code models do:
/// V(n) = 0.5 + 1.5·e^(−t/1 ms) and V(m) = −0.5·e^(−t/10 µs). At a step of
/// a thousandth of each time constant the trapezoidal rule's global error
/// is (h/τ)²/12 of the swing, under 1e-7 of it; its first steps, which may
/// be backward Euler, add at most (h/τ)²/2. The bound is 1e-6 of the swing.
#[test]
fn capacitoric_and_inductoric_integrate_from_their_held_values() {
    let netlist = parse(&reactive_deck("dc 0.5"));
    for (name, tau, stop, swing, start) in [
        ("n", 1.0e-3, 3.0e-3, 1.5, 2.0),
        ("m", 10.0e-6, 30.0e-6, 0.5, -0.5),
    ] {
        let result = Engine::default()
            .run_tran(&netlist, stop, tau / 1000.0)
            .unwrap_or_else(|error| panic!("transient for V({name}): {error}"));
        let index = node(&result.node_names, name);
        let wave = &result.voltages[index];
        assert_eq!(wave[0], start, "V({name}) starts at its held value");
        let settle = if name == "n" { 0.5 } else { 0.0 };
        for (time, got) in result.time.iter().zip(wave) {
            let want = settle + (start - settle) * (-time / tau).exp();
            assert!(
                (got - want).abs() <= 1.0e-6 * swing,
                "V({name}) {got} at {time:e} against {want}"
            );
        }
    }
}

/// In AC the elements are a capacitor and an inductor: V(n) = 1/(1 + jωRC)
/// and V(m) = jωL/(R + jωL), and at 0 Hz the capacitor is open and the
/// inductor a short. ngspice-46's capacitoric gives the same at 500 Hz and
/// 1 kHz (0.0920 − j0.2890 at 500 Hz) and NaN at 0 Hz; its inductoric
/// stamps jωL as an admittance and gives 1.0132e-9 − j3.1831e-5 at 500 Hz,
/// where its native inductor gives 0.00098599 + j0.031385, the closed form.
#[test]
fn capacitoric_and_inductoric_are_a_capacitor_and_an_inductor_in_ac() {
    let netlist = parse(&reactive_deck("dc 0.5 ac 1"));
    let results = Engine::default()
        .run_ac(&netlist, &[0.0, 500.0, 1.0e3])
        .expect("AC solves");
    for result in results {
        let omega = 2.0 * std::f64::consts::PI * result.frequency;
        let n = result.voltages[node(&result.node_names, "n")];
        let m = result.voltages[node(&result.node_names, "m")];
        let want_n = Complex64::new(1.0, 0.0) / Complex64::new(1.0, omega * 1e3 * 1e-6);
        let reactance = Complex64::new(0.0, omega * 10e-3);
        let want_m = reactance / (reactance + 1e3);
        // A complex solve of five unknowns: a few dozen roundings.
        for (label, got, want) in [("n", n, want_n), ("m", m, want_m)] {
            assert!(
                (got - want).norm() <= 64.0 * f64::EPSILON * want.norm().max(1.0),
                "V({label}) {got} against {want} at {} Hz",
                result.frequency
            );
        }
    }
}

/// The periodic steady state sees the elements, not their held values:
/// driven by SIN(0.5 1 1k), V(n) is 0.5 plus the AC answer to the sine and
/// V(m) the AC answer alone, the inductor shorting the DC. Harmonic balance
/// gives those harmonics, and the shooting PSS those waveforms to the
/// accuracy that certifies its orbit: the engine's default voltage reltol
/// (1e-3) of the waveform's peak plus its vntol (1e-6).
#[test]
fn capacitoric_and_inductoric_run_a_periodic_steady_state() {
    let netlist = parse(&reactive_deck("sin(0.5 1 1k) ac 1"));
    let engine = Engine::default();
    let ac = engine
        .run_ac(&netlist, &[1e3])
        .expect("AC solves")
        .pop()
        .expect("one point");
    let phasor = |name: &str| ac.voltages[node(&ac.node_names, name)];
    let (dc_n, dc_m) = (0.5, 0.0);
    let config = HbConfig::new(1e3);
    let hb = engine
        .run_hb(&netlist, config.clone())
        .unwrap_or_else(|error| panic!("harmonic balance runs: {error}"));
    assert!(hb.converged);
    for (name, dc) in [("n", dc_n), ("m", dc_m)] {
        let row = hb
            .result
            .spectral_voltages
            .iter()
            .find(|row| row.node_name.eq_ignore_ascii_case(name))
            .expect("solved");
        // SIN's phasor is −j against the AC drive's 1.
        let want = phasor(name) * Complex64::new(0.0, -1.0);
        let bound = config.tolerance + config.abstol;
        assert!(
            (row.coefficients[0].re - dc).abs() <= bound,
            "HB V({name}) DC {} against {dc}",
            row.coefficients[0]
        );
        assert!(
            (row.coefficients[1] - want).norm() <= bound,
            "HB V({name}) fundamental {} against {want}",
            row.coefficients[1]
        );
    }
    let pss = engine
        .run_pss(&netlist, PssConfig::new(1e3).with_harmonics(10))
        .unwrap_or_else(|error| panic!("PSS runs: {error}"))
        .result;
    for (name, dc) in [("n", dc_n), ("m", dc_m)] {
        let wave = pss
            .waveform(1 + node(&pss.node_names, name))
            .unwrap_or_else(|| panic!("V({name})"));
        let phasor = phasor(name);
        let bound = 1e-3 * (dc + phasor.norm()) + 1e-6;
        for (time, got) in pss.time.iter().zip(&wave.values) {
            let rotation = Complex64::from_polar(1.0, 2.0 * std::f64::consts::PI * 1e3 * time);
            // sin(ωt) is Im(e^{jωt}): the steady state is Im(phasor·e^{jωt}).
            let want = dc + (phasor * rotation).im;
            assert!(
                (got - want).abs() <= bound,
                "PSS V({name}) {got} at {time:e} against {want}"
            );
        }
    }
}

/// ngspice's `cm_smooth_corner`, as the code models evaluate it.
fn smooth_corner(x: f64, x0: f64, y0: f64, d: f64, lower: f64, upper: f64) -> f64 {
    let x_upper = x0 + d;
    let y_upper = y0 + upper * d;
    let a = ((upper - lower) / 4.0) / d;
    let b = upper - 2.0 * a * x_upper;
    let c = y_upper - a * x_upper * x_upper - b * x_upper;
    a * x * x + b * x + c
}

/// The code models' limiter of `raw` between `low` and `high`, with corners
/// of half-width `range`.
fn limited(raw: f64, low: f64, high: f64, range: f64) -> f64 {
    if raw < low + range {
        if raw > low - range && range > 0.0 {
            smooth_corner(raw, low, low, range, 0.0, 1.0)
        } else {
            low
        }
    } else if raw > high - range {
        if raw < high + range && range > 0.0 {
            smooth_corner(raw, high, high, range, 1.0, 0.0)
        } else {
            high
        }
    } else {
        raw
    }
}

/// The nonlinear code models whose output is an algebraic function of their
/// inputs, all four in one deck, with the input swept through every branch.
fn nonlinear_deck(source: &str) -> String {
    format!(
        "\
* nonlinear code models
vin in 0 {source}
vb b 0 -0.7
vu cu 0 1.5
vl cl 0 -0.5
amul [in b] m mul1
.model mul1 mult(in_offset=[0.1 -0.2] in_gain=[2 0.5] out_gain=1.3 out_offset=0.2)
rm m 0 1k
adiv b in d div1
.model div1 divide(num_offset=0.1 num_gain=2 den_offset=0.3 den_lower_limit=0.2
+ den_domain=0.05 out_gain=0.7 out_offset=0.1)
rd d 0 1k
alim in l lim1
.model lim1 limit(gain=3 in_offset=0.1 out_lower_limit=-1 out_upper_limit=2 limit_range=0.2)
rl l 0 1k
acl in cu cl c cl1
.model cl1 climit(gain=2.5 in_offset=0.05 upper_delta=0.1 lower_delta=0.2 limit_range=0.15
+ fraction=true)
rc c 0 1k
.end
"
    )
}

/// What each output of [`nonlinear_deck`] is at input `v`, as ngspice's code
/// models compute it.
fn nonlinear_outputs(v: f64) -> [f64; 4] {
    let product = (v + 0.1) * (-0.7 - 0.2) * (2.0 * 0.5) * 1.3 + 0.2;
    let numerator = (-0.7 + 0.1) * 2.0;
    let denominator = v + 0.3;
    // The held denominator: ngspice's corner below zero has its slopes the
    // other way round.
    let held = if (0.0..0.25).contains(&denominator) {
        if denominator > 0.15 {
            smooth_corner(denominator, 0.2, 0.2, 0.05, 0.0, 1.0)
        } else {
            0.2
        }
    } else if denominator > -0.25 && denominator < 0.0 {
        if denominator < -0.15 {
            smooth_corner(denominator, -0.2, -0.2, 0.05, 0.0, 1.0)
        } else {
            -0.2
        }
    } else {
        denominator
    };
    let quotient = 0.7 * numerator / held + 0.1;
    let limit = limited(3.0 * (0.1 + v), -1.0, 2.0, 0.2);
    let (low, high) = (-0.5 + 0.2, 1.5 - 0.1);
    let climit = limited(2.5 * (0.05 + v), low, high, 0.15 * (high - low));
    [product, quotient, limit, climit]
}

/// The most each output of [`nonlinear_deck`] curves, |d²y/dV(in)²|, over
/// the inputs within `delta` of `v`, or `None` where its law jumps there:
/// ngspice's corner below zero leaves divide's held denominator at -0.2 where
/// the raw one is -0.25.
fn nonlinear_curvatures(v: f64, delta: f64) -> [Option<f64>; 4] {
    let meets = |x_lo: f64, x_hi: f64, lo: f64, hi: f64| x_hi >= lo && x_lo <= hi;
    let (v_lo, v_hi) = (v - delta, v + delta);
    // The quotient 0.84/held of the denominator x = V(in) + 0.3 curves by
    // 0.84·(2·held'²/|held|³ + held''/held²): in a corner held'' = 1/(2·0.05)
    // and held' is at most 1, with |held| at least 0.2 above zero and 0.15
    // below it; beyond the corners held = x, and 1.68/|x|³.
    let (x_lo, x_hi) = (v_lo + 0.3, v_hi + 0.3);
    let divide = (!meets(x_lo, x_hi, -0.25, -0.25)).then(|| {
        let corner = |held: f64| 0.84 * (2.0 / held.powi(3) + 10.0 / held.powi(2));
        let mut curvature: f64 = 0.0;
        if meets(x_lo, x_hi, 0.15, 0.25) {
            curvature = curvature.max(corner(0.2));
        }
        if meets(x_lo, x_hi, -0.25, -0.15) {
            curvature = curvature.max(corner(0.15));
        }
        if x_hi >= 0.25 || x_lo <= -0.25 {
            let nearest = if x_lo > 0.0 {
                x_lo
            } else if x_hi < 0.0 {
                -x_hi
            } else {
                0.0
            };
            curvature = curvature.max(1.68 / nearest.max(0.25).powi(3));
        }
        curvature
    });
    // A limiter's corner of half-width r turns its slope from 0 to 1 over 2r
    // of its raw input, gain·(V(in) + offset).
    let limiter = |gain: f64, offset: f64, low: f64, high: f64, range: f64| {
        let (raw_lo, raw_hi) = (gain * (v_lo + offset), gain * (v_hi + offset));
        let cornered = meets(raw_lo, raw_hi, low - range, low + range)
            || meets(raw_lo, raw_hi, high - range, high + range);
        Some(if cornered {
            gain * gain / (2.0 * range)
        } else {
            0.0
        })
    };
    [
        Some(0.0),
        divide,
        limiter(3.0, 0.1, -1.0, 2.0, 0.2),
        limiter(2.5, 0.05, -0.3, 1.4, 0.15 * 1.7),
    ]
}

/// The nonlinear code models become behavioural sources, so a periodic
/// steady state runs through them, and each output follows its law at every
/// instant, through every corner and limit.
#[test]
fn translated_nonlinear_code_models_run_a_periodic_steady_state() {
    let netlist = parse(&nonlinear_deck("sin(0 1.2 1k)"));
    let result = Engine::default()
        .run_pss(&netlist, PssConfig::new(1e3).with_harmonics(10))
        .unwrap_or_else(|error| panic!("PSS runs through the translations: {error}"))
        .result;
    let wave = |name: &str| {
        &result
            .waveform(1 + node(&result.node_names, name))
            .unwrap_or_else(|| panic!("V({name})"))
            .values
    };
    let input = wave("in");
    let outputs = [wave("m"), wave("d"), wave("l"), wave("c")];
    // Newton stops once V(in) moves by at most reltol·max(|old|, |new|) +
    // vntol, so the iterate an output was linearized at is within `delta` of
    // the V(in) the source fixes, and the linearization misses the law by at
    // most half the law's curvature times delta².
    let config = Engine::default().config().clone();
    let reltol = config.convergence_config.voltage_reltol;
    let vntol = if config.convergence_config.voltage_abstol > 0.0 {
        config.convergence_config.voltage_abstol
    } else {
        config.tolerance
    };
    let mut checked = [0usize; 4];
    for (index, &v) in input.iter().enumerate() {
        let delta = (reltol * v.abs() + vntol) / (1.0 - reltol);
        let wants = nonlinear_outputs(v);
        let curvatures = nonlinear_curvatures(v, delta);
        for (law, label) in ["mult", "divide", "limit", "climit"].iter().enumerate() {
            let Some(curvature) = curvatures[law] else {
                continue;
            };
            checked[law] += 1;
            let (got, want) = (outputs[law][index], wants[law]);
            let bound = 0.5 * curvature * delta * delta + 1e-12 * want.abs().max(1.0);
            assert!(
                (got - want).abs() <= bound,
                "{label} at V(in) = {v}: {got} against {want}, beyond {bound:e}"
            );
        }
    }
    assert!(
        checked.iter().all(|&count| count * 10 >= input.len() * 9),
        "each law is checked at most samples: {checked:?} of {}",
        input.len()
    );
}

/// Inside a corner, climit's AC gain from a control input is the slope of
/// its DC transfer from that input. ngspice reports a smoothed step there
/// instead, 0.875 where the slope is 0.375 in the upper corner below; the
/// translation answers the slope. The corners are parabolas, so a central
/// difference of the DC sweep is their slope to rounding.
#[test]
fn climit_ac_through_a_control_input_is_the_slope_of_its_dc_transfer() {
    // (input, the control source driven, its value): the upper corner spans
    // 0.8 to 1.0 of the raw input 2.5·(in + 0.05) = 0.875, the lower one
    // -0.4 to -0.2 of -0.25.
    for (input, control, level) in [(0.3, "vcu", 1.0), (-0.15, "vcl", -0.5)] {
        let deck = |ac: &str| {
            format!(
                "* climit in a corner\nvin in 0 {input}\nvcu cu 0 dc 1.0{}\nvcl cl 0 dc -0.5{}\n\
                 acl in cu cl c cl1\n.model cl1 climit(gain=2.5 in_offset=0.05 upper_delta=0.1 \
                 lower_delta=0.2 limit_range=0.1)\nrc c 0 1k\n.end\n",
                if ac == "vcu" { " ac 1" } else { "" },
                if ac == "vcl" { " ac 1" } else { "" },
            )
        };
        let netlist = parse(&deck(control));
        let engine = Engine::default();
        let step = 1e-3;
        let sweep = engine
            .run_dc_sweep(&netlist, control, level - step, level + step, step)
            .unwrap_or_else(|error| panic!("{control} sweep: {error}"));
        assert_eq!(sweep.len(), 3);
        let output = |index: usize| sweep[index].1.try_voltage_named("c").expect("V(c)");
        let slope = (output(2) - output(0)) / (2.0 * step);
        let point = engine
            .run_ac(&netlist, &[1e3])
            .unwrap_or_else(|error| panic!("AC through {control}: {error}"))
            .remove(0);
        let gain = point.voltages[node(&point.node_names, "c")];
        // The two sweep points carry rounding of their 1 V outputs.
        let bound = 4.0 * f64::EPSILON / (2.0 * step);
        assert!(
            (gain.re - slope).abs() <= bound && gain.im == 0.0,
            "{control}: AC {gain} against the DC slope {slope}"
        );
        assert!(
            slope.abs() > 0.1 && slope.abs() < 0.9,
            "{control}: {slope} is inside the corner"
        );
    }
}

/// Inside its upper corner a `limit` is the parabola y = o − (o − 1.8)²/0.8
/// of o = 3·(in + 0.1), so a sinusoid there gives exactly a constant, a
/// fundamental and a second harmonic, which harmonic balance must find.
#[test]
fn a_translated_limit_inside_its_corner_answers_harmonic_balance_exactly() {
    // o = 2 + 0.15·sin(ωt) stays inside the corner, 1.8 < o < 2.2.
    let netlist = parse(&nonlinear_deck("sin(0.566666666666666667 0.05 1k)"));
    let config = HbConfig::new(1e3);
    let hb = Engine::default()
        .run_hb(&netlist, config.clone())
        .unwrap_or_else(|error| panic!("harmonic balance runs: {error}"));
    assert!(hb.converged);
    let row = hb
        .result
        .spectral_voltages
        .iter()
        .find(|row| row.node_name.eq_ignore_ascii_case("l"))
        .expect("V(l) solved");
    // With s = sin(ωt): y = 1.95 + 0.075·s − 0.028125·s², and s² = (1 − cos 2ωt)/2.
    let want = [
        Complex64::new(1.95 - 0.0140625, 0.0),
        // SIN's phasor is −j.
        Complex64::new(0.0, -0.075),
        Complex64::new(0.0140625, 0.0),
    ];
    for (harmonic, want) in want.iter().enumerate() {
        let got = row.coefficients[harmonic];
        assert!(
            (got - want).norm() <= config.tolerance * want.norm() + config.abstol,
            "HB V(l) harmonic {harmonic}: {got} against {want}"
        );
    }
    for (harmonic, got) in row.coefficients.iter().enumerate().skip(3) {
        assert!(
            got.norm() <= config.abstol,
            "HB V(l) harmonic {harmonic} is {got}, where the parabola has none"
        );
    }
}

/// The expressions the translations write mean the same in every expression
/// dialect: the operating point, with `limit` and `climit` inside a corner,
/// is the same, bit for bit, under each.
#[test]
fn nonlinear_translations_mean_the_same_in_every_expression_dialect() {
    use rspice_core::config::ExpressionDialect;
    use rspice_core::netlist::NetlistParseOptions;
    let deck = nonlinear_deck("dc 0.55");
    let voltages = |expression_dialect| {
        let netlist = Netlist::parse_with_options(
            &deck,
            NetlistParseOptions {
                expression_dialect,
                ..NetlistParseOptions::default()
            },
        )
        .expect("deck parses");
        Engine::default()
            .run_dc_op(&netlist)
            .expect("operating point solves")
            .node_voltages
    };
    let ngspice = voltages(ExpressionDialect::Ngspice);
    assert_eq!(ngspice, voltages(ExpressionDialect::Xyce));
    let netlist = parse(&deck);
    let op = Engine::default().run_dc_op(&netlist).expect("solves");
    let at = |name: &str| op.node_voltages[node(&op.node_names, name)];
    for (label, (name, want)) in ["mult", "divide", "limit", "climit"].iter().zip(
        ["m", "d", "l", "c"]
            .into_iter()
            .zip(nonlinear_outputs(0.55)),
    ) {
        assert!(
            (at(name) - want).abs() <= 1e-12 * want.abs().max(1.0),
            "{label}: {} against {want}",
            at(name)
        );
    }
}

/// A lossy `tline` (z = 50 Ω, l = 1 m, a = 3 dB) driven through 50 Ω into
/// `load`. Its line is the one ngspice's AC implies, propagation `α + jω/c0`
/// with `α = a·ln10/40` nepers over the metre: a distortionless line whose
/// impedance is `z` at every frequency.
fn lossy_tline_deck(source: &str, load: f64) -> String {
    format!(
        "\
* lossy tline
vin in 0 {source}
rs in p1 50
a1 p1 0 p2 0 p1 0 p2 0 tl
rl p2 0 {load}
.model tl tline (l=1 z=50 a=3)
.end
"
    )
}

/// The lossy line's loss, `α·l`, and its time of flight, `l/c0`.
const TLINE_LOSS: f64 = 3.0 * std::f64::consts::LN_10 / 40.0;
const TLINE_DELAY: f64 = 1.0 / 299_792_458.0;

/// The terminated lossy line's `(V(p1), V(p2))` per volt of source at
/// `omega`: with `H = e^{-αl - jωl/c0}` and the load's reflection `Gamma =
/// (RL - z)/(RL + z)`, the input impedance is `z(1 + Gamma·H²)/(1 -
/// Gamma·H²)` and `V(p2) = V(p1)(1 + Gamma)H/(1 + Gamma·H²)`.
fn lossy_tline_exact(load: f64, omega: f64) -> (Complex64, Complex64) {
    let h = Complex64::new(-TLINE_LOSS, -omega * TLINE_DELAY).exp();
    let gamma = (load - 50.0) / (load + 50.0);
    let reflected = gamma * h * h;
    let input = 50.0 * (1.0 + reflected) / (1.0 - reflected);
    let v1 = input / (input + 50.0);
    (v1, v1 * (1.0 + gamma) * h / (1.0 + reflected))
}

/// A solve of a handful of unknowns whose entries are within a few ulps of
/// their exact values: a few dozen roundings.
const TLINE_TOLERANCE: f64 = 64.0 * f64::EPSILON;

/// The AC bound at `omega`: the line's phase `ωl/c0` is formed with a few
/// roundings on each side, an error of a few `EPSILON` times the phase in
/// `H`, on top of the solve's.
fn tline_ac_tolerance(omega: f64) -> f64 {
    TLINE_TOLERANCE * (1.0 + omega * TLINE_DELAY)
}

/// A lossy `tline` is ngspice's AC line at every frequency, and at DC the
/// same line's limit, `V(p2) = V(p1)(1 + Gamma)e^{-αl}/(1 + Gamma·e^{-2αl})`.
/// ngspice-46's own operating point ignores `a`: it gives the lossless
/// line's 2/3 V at both ends into 100 Ω.
#[test]
fn a_lossy_tline_is_the_line_ngspices_ac_implies_at_dc_and_in_ac() {
    let netlist = parse(&lossy_tline_deck("dc 1 ac 1", 100.0));
    let engine = Engine::default();
    let op = engine.run_dc_op(&netlist).expect("operating point solves");
    let (want1, want2) = lossy_tline_exact(100.0, 0.0);
    for (port, want) in [("p1", want1), ("p2", want2)] {
        let got = op.node_voltages[node(&op.node_names, port)];
        assert!(
            want.im == 0.0 && (got - want.re).abs() <= TLINE_TOLERANCE,
            "OP V({port}) {got} against {want}"
        );
    }
    let frequencies = [0.0, 1.0e6, 1.0e8, 1.0e9, 1.0e10];
    for result in engine.run_ac(&netlist, &frequencies).expect("AC solves") {
        let omega = 2.0 * std::f64::consts::PI * result.frequency;
        let (want1, want2) = lossy_tline_exact(100.0, omega);
        for (port, want) in [("p1", want1), ("p2", want2)] {
            let got = result.voltages[node(&result.node_names, port)];
            assert!(
                (got - want).norm() <= tline_ac_tolerance(omega),
                "AC V({port}) {got} against {want} at {} Hz",
                result.frequency
            );
        }
    }
}

/// A lossless `tline` (z = 50 Ω, l = 1 m) driven from 1 V through 50 Ω
/// into `load`.
fn lossless_tline_deck(load: f64) -> String {
    format!(
        "\
* lossless tline
vin in 0 dc 1
rs in p1 50
a1 p1 0 p2 0 p1 0 p2 0 tl
rl p2 0 {load}
.model tl tline (l=1 z=50)
.end
"
    )
}

/// At DC a lossless `tline` connects its ends, as its code model does: both
/// sit at the divider's `RL/(RL + 50)` volts, which ngspice-46 prints as
/// 0.5 into 50 Ω and 0.6666667 into 100 Ω, but for the load's current through
/// the line's DC resistance, 1e-12 of its impedance.
#[test]
fn a_lossless_tline_connects_its_ends_at_the_operating_point() {
    let engine = Engine::default();
    for load in [50.0, 100.0] {
        let op = engine
            .run_dc_op(&parse(&lossless_tline_deck(load)))
            .expect("operating point solves");
        let want = load / (load + 50.0);
        let drop = 1e-12 * 50.0 / (load + 50.0);
        for port in ["p1", "p2"] {
            let got = op.node_voltages[node(&op.node_names, port)];
            assert!(
                (got - want).abs() <= TLINE_TOLERANCE + drop,
                "OP V({port}) {got} against {want} into {load} Ω"
            );
        }
    }
}

/// Matched at both ends, the lossy line passes its input on one time of
/// flight later, attenuated: `V(p1) = vin/2` and `V(p2)(t) =
/// e^{-αl}·vin(t - l/c0)/2`. On a ramp the delayed history is read by
/// quadratic interpolation, which is exact on a straight line, so away from
/// the delayed corners (three steps either side) the far end is exact to
/// rounding.
#[test]
fn a_matched_lossy_tline_delays_and_attenuates_its_input() {
    let netlist = parse(&lossy_tline_deck("pwl(0 0 20n 1)", 50.0));
    let step = 0.05e-9;
    let result = Engine::default()
        .run_tran(&netlist, 40.0e-9, step)
        .expect("transient runs");
    let vin = |time: f64| (time / 20.0e-9).clamp(0.0, 1.0);
    let near = &result.voltages[node(&result.node_names, "p1")];
    let far = &result.voltages[node(&result.node_names, "p2")];
    for ((&time, &v1), &v2) in result.time.iter().zip(near).zip(far) {
        assert!(
            (v1 - vin(time) / 2.0).abs() <= TLINE_TOLERANCE,
            "V(p1) {v1} at {time:e}"
        );
        let corners = [TLINE_DELAY, 20.0e-9 + TLINE_DELAY];
        if corners
            .iter()
            .any(|corner| (time - corner).abs() <= 3.0 * step)
        {
            continue;
        }
        let want = (-TLINE_LOSS).exp() * vin(time - TLINE_DELAY) / 2.0;
        assert!(
            (v2 - want).abs() <= TLINE_TOLERANCE,
            "V(p2) {v2} at {time:e} against {want}"
        );
    }
}

/// A matched lossy line under SIN(0 1 10meg) is periodic once its first
/// wave arrives: `V(p2) = e^{-αl}·sin(ω(t - l/c0))/2`. Harmonic balance
/// gives that fundamental to its tolerance. The shooting PSS gives the
/// waveform to the accuracy that certifies its orbit, the engine's default
/// voltage reltol (1e-3) of the peak plus its vntol (1e-6). A transient's
/// last period gives it to the quadratic interpolation of its delayed
/// history, `A(ωh)³/3` for steps `h`, and so the PSS is that last period to
/// the sum of the two, plus the linear interpolation between transient
/// samples, `A(ωh)²/8`.
#[test]
fn a_matched_lossy_tline_runs_a_periodic_steady_state() {
    let netlist = parse(&lossy_tline_deck("sin(0 1 10meg) ac 1", 50.0));
    let engine = Engine::default();
    let frequency = 10.0e6;
    let omega = 2.0 * std::f64::consts::PI * frequency;
    let amplitude = (-TLINE_LOSS).exp() / 2.0;
    let exact = |time: f64| amplitude * (omega * (time - TLINE_DELAY)).sin();

    let config = HbConfig::new(frequency);
    let hb = engine
        .run_hb(&netlist, config.clone())
        .unwrap_or_else(|error| panic!("harmonic balance runs: {error}"));
    assert!(hb.converged);
    let row = hb
        .result
        .spectral_voltages
        .iter()
        .find(|row| row.node_name.eq_ignore_ascii_case("p2"))
        .expect("V(p2) solved");
    // SIN's phasor is −j.
    let want = lossy_tline_exact(50.0, omega).1 * Complex64::new(0.0, -1.0);
    assert!(
        row.coefficients[0].norm() <= config.tolerance + config.abstol
            && (row.coefficients[1] - want).norm() <= config.tolerance + config.abstol,
        "HB V(p2) DC {} and fundamental {} against {want}",
        row.coefficients[0],
        row.coefficients[1]
    );

    let pss = engine
        .run_pss(&netlist, PssConfig::new(frequency).with_harmonics(10))
        .unwrap_or_else(|error| panic!("PSS runs: {error}"))
        .result;
    let pss_wave = pss
        .waveform(1 + node(&pss.node_names, "p2"))
        .expect("V(p2)");
    let pss_bound = 1e-3 * amplitude + 1e-6;
    for (&time, &got) in pss.time.iter().zip(&pss_wave.values) {
        assert!(
            (got - exact(time)).abs() <= pss_bound,
            "PSS V(p2) {got} at {time:e} against {}",
            exact(time)
        );
    }

    let period = 1.0 / frequency;
    let step = period / 1000.0;
    let tran = engine
        .run_tran(&netlist, 5.0 * period, step)
        .expect("transient runs");
    let far = &tran.voltages[node(&tran.node_names, "p2")];
    let tran_bound = amplitude * (omega * step).powi(3) / 3.0 + TLINE_TOLERANCE;
    let last: Vec<(f64, f64)> = tran
        .time
        .iter()
        .zip(far)
        .filter(|(time, _)| **time >= 4.0 * period)
        .map(|(&time, &value)| (time - 4.0 * period, value))
        .collect();
    for &(time, value) in &last {
        assert!(
            (value - exact(time)).abs() <= tran_bound,
            "transient V(p2) {value} at {time:e} into its last period against {}",
            exact(time)
        );
    }
    let between = amplitude * (omega * step).powi(2) / 8.0;
    for (&time, &got) in pss.time.iter().zip(&pss_wave.values) {
        let after = last
            .partition_point(|&(sample, _)| sample < time)
            .clamp(1, last.len() - 1);
        let ((t0, v0), (t1, v1)) = (last[after - 1], last[after]);
        let tran_value = v0 + (v1 - v0) * (time - t0) / (t1 - t0);
        assert!(
            (got - tran_value).abs() <= pss_bound + tran_bound + between,
            "PSS V(p2) {got} at {time:e} against the transient's last period {tran_value}"
        );
    }
}

/// The smoothed law a lookup translation compiles, for comparing against.
fn smoothed(table: &LookupTable) -> &SmoothedLaw {
    match &table.interpolation {
        LookupInterpolation::Smoothed(law) => law,
        other => panic!("{other:?} is not a smoothed law"),
    }
}

/// A behavioural voltage source stamps its linearization at the last
/// Newton iterate v: out − s·in = f(v) − s·v. With its input already at v,
/// the solve rounds s·v twice, the difference and the sum, so the output is
/// f(v) within 2ε(|f| + |s·v|).
fn linearized_bound(value: f64, slope: f64, input: f64) -> f64 {
    2.0 * f64::EPSILON * (value.abs() + (slope * input).abs())
}

/// A translated pwl is ngspice's smoothed law of its settings: its output at
/// each operating point is the law at its input, and its AC gain the law's
/// slope there. The law itself is checked against ngspice where it is
/// built; this checks the settings reach it, input_domain clamped to
/// [1e-12, 0.5] as the code model clamps it.
#[test]
fn a_translated_pwl_is_the_smoothed_law_of_its_settings() {
    let points = [(0.0, 0.0), (1.0, 1.0), (2.0, 1.5), (4.0, 0.5)];
    let inputs = [
        -3.0, -0.5, -0.1, -0.05, 0.0, 0.05, 0.1, 0.5, 0.9, 0.95, 1.0, 1.05, 1.1, 1.9, 1.95, 2.0,
        2.05, 2.1, 3.0, 3.9, 4.0, 4.1, 4.2, 5.0, 7.0,
    ];
    // (input_domain as written, as the code model clamps it, fraction, limit)
    let settings = [
        ("0.1", 0.1, true, false),
        ("0.1", 0.1, true, true),
        ("0.2", 0.2, false, true),
        ("3", 0.5, true, false),
        ("0", 1e-12, false, false),
    ];
    let engine = Engine::default();
    for (written, domain, fraction, limit) in settings {
        let mut deck = String::from("* pwl laws\n");
        for (index, x) in inputs.iter().enumerate() {
            deck.push_str(&format!(
                "vin{index} in{index} 0 dc {x:e} ac 1\napwl{index} in{index} out{index} lut\n\
                 rout{index} out{index} 0 1k\n"
            ));
        }
        deck.push_str(&format!(
            ".model lut pwl(x_array=[0 1 2 4] y_array=[0 1 1.5 0.5] input_domain={written} \
             fraction={fraction} limit={limit})\n.end\n"
        ));
        let netlist = parse(&deck);
        let table = LookupTable::smoothed_pwl(&points, domain, fraction, limit)
            .unwrap()
            .table;
        let law = smoothed(&table);
        let op = engine.run_dc_op(&netlist).expect("operating point");
        let ac = engine.run_ac(&netlist, &[1e3]).expect("AC").remove(0);
        for index in 0..inputs.len() {
            let input = op.try_voltage_named(&format!("in{index}")).unwrap();
            let output = op.try_voltage_named(&format!("out{index}")).unwrap();
            let (value, slope) = law.evaluate(input);
            assert!(
                (output - value).abs() <= linearized_bound(value, slope, input),
                "input_domain={written}, fraction={fraction}, limit={limit}: \
                 pwl({input}) = {output}, the law gives {value}"
            );
            let gain = ac.voltages[node(&ac.node_names, &format!("out{index}"))];
            assert!(
                gain.im == 0.0 && (gain.re - slope).abs() <= 2.0 * f64::EPSILON * slope.abs(),
                "input_domain={written}, fraction={fraction}, limit={limit}: \
                 AC at {input} is {gain}, the law's slope {slope}"
            );
        }
    }
}

/// A table whose corners overlap runs, as ngspice runs it, and says once
/// where its corners overlap.
#[test]
fn a_pwl_whose_corners_overlap_runs_and_says_so_once() {
    let deck = "* overlapping corners\nvin in 0 dc 1.07\napwl in out lut\nrout out 0 1k\n\
                .model lut pwl(x_array=[0 1 1.15] y_array=[0 1 0] input_domain=0.1 \
                fraction=false limit=true)\n.end\n";
    let collector = NoticeCollector::new();
    let _installed = collector.install();
    let op = Engine::default()
        .run_dc_op(&parse(deck))
        .expect("operating point");
    // Corner 1's region, below the midpoint 1.075, cut where corner 1.15's
    // begins.
    let points = [(0.0, 0.0), (1.0, 1.0), (1.15, 0.0)];
    let table = LookupTable::smoothed_pwl(&points, 0.1, false, true)
        .unwrap()
        .table;
    let input = op.try_voltage_named("in").unwrap();
    let (want, slope) = smoothed(&table).evaluate(input);
    let output = op.try_voltage_named("out").unwrap();
    assert!(
        (output - want).abs() <= linearized_bound(want, slope, input),
        "{output} against {want}"
    );
    let notices: Vec<_> = collector
        .take()
        .into_iter()
        .map(|recorded| recorded.notice)
        .filter(|notice| matches!(notice, EngineNotice::OverlappingCorners { .. }))
        .collect();
    assert_eq!(
        notices,
        [EngineNotice::OverlappingCorners {
            element: "APWL".to_string(),
            input_domain: 0.1,
            from: 1.0,
            to: 1.15,
        }]
    );
}

/// A translated pwlts is the pwl law of time: the operating point reads it
/// at zero, AC sees nothing, and a transient run lands on each corner's
/// edges and point past zero and follows the law between.
#[test]
fn a_translated_pwlts_is_the_smoothed_law_of_time() {
    let deck = "* pwlts\nvx x 0 dc 0 ac 1\nrx x 0 1k\napw out lut\nrout out 0 1k\n\
                .model lut pwlts(x_array=[0.5n 1n 2n 4n] y_array=[0.25 1 1.5 0.5] \
                input_domain=0.1 fraction=true limit=false)\n.end\n";
    let netlist = parse(deck);
    let points = [(0.5e-9, 0.25), (1e-9, 1.0), (2e-9, 1.5), (4e-9, 0.5)];
    let table = LookupTable::smoothed_pwl(&points, 0.1, true, false)
        .unwrap()
        .table;
    let law = smoothed(&table);
    let engine = Engine::default();
    let op = engine.run_dc_op(&netlist).expect("operating point");
    let (at_zero, _) = law.evaluate(0.0);
    let output = op.try_voltage_named("out").unwrap();
    assert!(
        (output - at_zero).abs() <= 2.0 * f64::EPSILON * at_zero.abs(),
        "{output} at the operating point, the law at zero {at_zero}"
    );
    let ac = engine.run_ac(&netlist, &[1e3]).expect("AC").remove(0);
    assert_eq!(
        ac.voltages[node(&ac.node_names, "out")],
        Complex64::new(0.0, 0.0)
    );
    let result = engine.run_tran(&netlist, 5e-9, 0.5e-9).expect("transient");
    let out = node(&result.node_names, "out");
    for &corner in law.breakpoints() {
        assert!(
            result
                .time
                .iter()
                .any(|&time| (time - corner).abs() <= 16.0 * f64::EPSILON * corner),
            "the run does not land on {corner}"
        );
    }
    for (step, &time) in result.time.iter().enumerate() {
        let (value, _) = law.evaluate(time);
        let output = result.voltages[out][step];
        assert!(
            (output - value).abs() <= 2.0 * f64::EPSILON * value.abs(),
            "{output} at {time}, the law gives {value}"
        );
    }
}

/// A translated core in its pwl mode draws B(H)·area through its port,
/// H = V/length, ngspice's sign: at V = -150 its source carries
/// +1.6667e-4 A, as ngspice-46 prints. Its AC conductance is
/// dB/dH·area/length.
#[test]
fn a_translated_core_draws_its_flux_through_its_port() {
    let points = [(-1000.0, -1.5), (-100.0, -1.2), (100.0, 1.2), (1000.0, 1.5)];
    let voltages = [
        -150.0, -55.0, -11.0, -10.0, -9.0, 0.0, 9.0, 9.95, 10.0, 10.025, 11.0, 150.0,
    ];
    for (written, domain, fraction) in [("0.1", 0.1, true), ("3", 0.5, false)] {
        let mut deck = String::from("* core\n");
        for (index, voltage) in voltages.iter().enumerate() {
            deck.push_str(&format!(
                "vm{index} m{index} 0 dc {voltage:e} ac 1\nacore{index} m{index} 0 iron\n"
            ));
        }
        deck.push_str(&format!(
            ".model iron core(h_array=[-1000 -100 100 1000] b_array=[-1.5 -1.2 1.2 1.5] \
             area=1e-4 length=0.1 input_domain={written} fraction={fraction} mode=1)\n.end\n"
        ));
        let netlist = parse(&deck);
        let table = LookupTable::smoothed_core(&points, domain, fraction).unwrap();
        let law = smoothed(&table);
        let engine = Engine::default();
        let op = engine.run_dc_op(&netlist).expect("operating point");
        let ac = engine.run_ac(&netlist, &[1e3]).expect("AC").remove(0);
        for index in 0..voltages.len() {
            let voltage = op.try_voltage_named(&format!("m{index}")).unwrap();
            let h = voltage / 0.1;
            let (flux_density, slope) = law.evaluate(h);
            // The source carries what the core draws, the other way round.
            let want = -flux_density * 1e-4;
            let current = op.branch_current_named(&format!("vm{index}")).unwrap();
            // The output current is f(v) − g·v + g·V, rounded as a voltage
            // source's is, plus the roundings of V/length and B·area.
            let conductance = slope * 1e-4 / 0.1;
            let bound = linearized_bound(want, conductance, voltage)
                + 2.0 * f64::EPSILON * (want.abs() + (slope * h * 1e-4).abs());
            assert!(
                (current - want).abs() <= bound,
                "input_domain={written}: at {voltage} V the source carries {current}, the law {want}"
            );
            let branch = ac
                .branch_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case(&format!("vm{index}")))
                .unwrap();
            let gain = ac.currents[branch];
            assert!(
                gain.im == 0.0
                    && (gain.re + conductance).abs() <= 4.0 * f64::EPSILON * conductance.abs(),
                "input_domain={written}: AC at {voltage} V is {gain}, -dB/dH·area/length {}",
                -conductance
            );
        }
    }
    let ngspice = 1.6666666666666666e-4;
    let deck = "* core sign\nvm m 0 dc -150\nacore m 0 iron\n.model iron core(\
                h_array=[-1000 -100 100 1000] b_array=[-1.5 -1.2 1.2 1.5] area=1e-4 length=0.1 \
                input_domain=0.1 fraction=true mode=1)\n.end\n";
    let current = Engine::default()
        .run_dc_op(&parse(deck))
        .expect("operating point")
        .branch_current_named("vm")
        .unwrap();
    assert!(
        (current - ngspice).abs() <= 4.0 * f64::EPSILON * ngspice,
        "{current}"
    );
}

/// A core table the code model has no answer for is refused by name.
#[test]
fn a_core_table_with_overlapping_corners_is_refused_by_name() {
    let deck = "* core 50% rule\nvm m 0 dc 1\nacore m 0 iron\n.model iron core(\
                h_array=[0 1 1.5] b_array=[0 1 1.2] area=1e-4 length=0.1 input_domain=0.3 \
                fraction=false mode=1)\n.end\n";
    let message = Engine::default()
        .run_dc_op(&parse(deck))
        .expect_err("the table is refused")
        .to_string();
    assert!(
        message.contains("'ACORE' (core)")
            && message.contains(
                "input_domain=0.3 is more than half of the h_array segment from 1 to 1.5"
            ),
        "{message}"
    );
}

/// A translated pwl and a translated core are behavioural sources, so a
/// periodic steady state runs through them, and each follows its law at
/// every instant, through every corner.
#[test]
fn translated_lookups_run_a_periodic_steady_state() {
    let deck = "\
* lookups in a periodic steady state
vin in 0 sin(0 1.2 1k)
apwl in out lut
.model lut pwl(x_array=[-1 0 0.5 1] y_array=[0.5 0 1 0.8] input_domain=0.1 fraction=true
+ limit=true)
rout out 0 1k
vm m 0 sin(0 15 1k)
acore m 0 iron
.model iron core(h_array=[-1000 -100 100 1000] b_array=[-1.5 -1.2 1.2 1.5] area=1e-4
+ length=0.1 input_domain=0.1 fraction=true mode=1)
hm hc 0 vm 1
.end
";
    let result = Engine::default()
        .run_pss(&parse(deck), PssConfig::new(1e3).with_harmonics(10))
        .unwrap_or_else(|error| panic!("PSS runs through the translations: {error}"))
        .result;
    let wave = |name: &str| {
        &result
            .waveform(1 + node(&result.node_names, name))
            .unwrap_or_else(|| panic!("V({name})"))
            .values
    };
    let pwl = LookupTable::smoothed_pwl(
        &[(-1.0, 0.5), (0.0, 0.0), (0.5, 1.0), (1.0, 0.8)],
        0.1,
        true,
        true,
    )
    .unwrap()
    .table;
    let core = LookupTable::smoothed_core(
        &[(-1000.0, -1.5), (-100.0, -1.2), (100.0, 1.2), (1000.0, 1.5)],
        0.1,
        true,
    )
    .unwrap();
    // Each corner's curvature is its turn of slope over its width, (su −
    // sl)/(2d); the most of them bounds a law's curvature anywhere. pwl's
    // phantom ends make corners of its end points: at -1 a turn of 0.5 over
    // 0.2, at 0 of 2.5 over 0.1, at 0.5 of 2.4 over 0.1 and at 1 of 0.4 over
    // 0.1. core's at ±100 A/m turn from 1/3000 to 3/250 T·m/A over 40 A/m,
    // and H = V/0.1, the current B·1e-4.
    let pwl_curvature: f64 = 25.0;
    let core_curvature = (3.0 / 250.0 - 1.0 / 3000.0) / 40.0 / (0.1 * 0.1) * 1e-4;
    // Newton stops once a node moves by at most reltol·|v| + vntol, so the
    // iterate a law was linearized at is within `delta` of the input its
    // source fixes, and the linearization misses the law by at most half
    // its curvature times delta².
    let config = Engine::default().config().clone();
    let reltol = config.convergence_config.voltage_reltol;
    let vntol = if config.convergence_config.voltage_abstol > 0.0 {
        config.convergence_config.voltage_abstol
    } else {
        config.tolerance
    };
    let delta = |v: f64| (reltol * v.abs() + vntol) / (1.0 - reltol);
    let (input, output) = (wave("in"), wave("out"));
    for (&v, &got) in input.iter().zip(output) {
        let (want, _) = smoothed(&pwl).evaluate(v);
        let bound = 0.5 * pwl_curvature * delta(v).powi(2) + 1e-12 * want.abs().max(1.0);
        assert!(
            (got - want).abs() <= bound,
            "pwl at {v}: {got} against {want}, beyond {bound:e}"
        );
    }
    let (voltage, current) = (wave("m"), wave("hc"));
    for (&v, &got) in voltage.iter().zip(current) {
        let (flux_density, _) = smoothed(&core).evaluate(v / 0.1);
        // The source carries what the core draws, the other way round.
        let want = -flux_density * 1e-4;
        let bound = 0.5 * core_curvature * delta(v).powi(2) + 1e-12 * want.abs().max(1.0);
        assert!(
            (got - want).abs() <= bound,
            "core at {v} V: {got} against {want}, beyond {bound:e}"
        );
    }
}

/// The zener law of the PSS deck below, v_breakdown=5 and the rest
/// defaults, with its first two derivatives, as the code model computes it.
fn zener_law(v: f64) -> (f64, f64) {
    const VT: f64 = 0.026;
    let (v_breakdown, i_breakdown, r_breakdown, i_rev, i_sat): (f64, f64, f64, f64, f64) =
        (5.0, 2e-2, 1.0, 1e-6, 1e-12);
    let v_1_2 = VT * (VT / 10.0).ln();
    let k = 1.0 / i_breakdown / r_breakdown;
    let v_2_3 = -v_breakdown + (10.0 / i_sat / r_breakdown).ln() / k;
    assert!(v_2_3 < v_1_2, "the deck's knees are apart");
    let i0: f64 = 1e-6;
    let v0 = -v_breakdown + (i_breakdown / i0).ln() / k;
    let ord_1_2 = i_sat * ((v_1_2 / VT).exp() - 1.0);
    let a = i_sat / 10.0;
    let b = ord_1_2 - a * v_1_2;
    let c = a * v_2_3 + b + i0 * (-k * (v_2_3 - v0)).exp();
    let (current, curvature) = if v >= v_1_2 {
        let e = (v / VT).exp();
        (i_sat * (e - 1.0), i_sat * e / (VT * VT))
    } else if v >= v_2_3 {
        (a * v + b, 0.0)
    } else {
        let e = (-k * (v - v0)).exp();
        (-i0 * e + c, -k * k * i0 * e)
    };
    (current + i_rev / v_breakdown * v, curvature)
}

/// The aswitch law of the PSS deck below: log=true, cntl 0 to 1, r_on 1k,
/// r_off 100k, limit=false, with 1 V across it: the current and its second
/// derivative in the control.
fn aswitch_law(control: f64) -> (f64, f64) {
    let rate = (100e3_f64 / 1e3).ln();
    let resistance = 1e3 * (rate * (1.0 - control)).exp();
    let current = 1.0 / resistance;
    (current, rate * rate * current)
}

/// aswitch and zener become behavioural current sources, so a periodic
/// steady state runs through them, and each follows its law at every
/// instant, through zener's breakdown and its forward knee.
#[test]
fn translated_aswitch_and_zener_run_a_periodic_steady_state() {
    let deck = "\
* aswitch and zener in a periodic steady state
vc c 0 sin(0.5 0.7 1k)
vs s 0 dc 1
asw c %gd[s 0] sw
.model sw aswitch(cntl_on=1 cntl_off=0 r_on=1k r_off=100k log=true limit=false)
hs hsw 0 vs 1
vz z 0 sin(-2.7 3.3 1k)
az z 0 zen
.model zen zener(v_breakdown=5)
hz hzen 0 vz 1
.end
";
    let result = Engine::default()
        .run_pss(&parse(deck), PssConfig::new(1e3).with_harmonics(10))
        .unwrap_or_else(|error| panic!("PSS runs through the translations: {error}"))
        .result;
    let wave = |name: &str| {
        &result
            .waveform(1 + node(&result.node_names, name))
            .unwrap_or_else(|| panic!("V({name})"))
            .values
    };
    // Newton stops once a node moves by at most reltol·|v| + vntol, so the
    // iterate a law was linearized at is within `delta` of the input its
    // source fixes, and the linearization misses the law by at most half
    // its curvature, largest at an end of that interval, times delta².
    let config = Engine::default().config().clone();
    let reltol = config.convergence_config.voltage_reltol;
    let vntol = if config.convergence_config.voltage_abstol > 0.0 {
        config.convergence_config.voltage_abstol
    } else {
        config.tolerance
    };
    let delta = |v: f64| (reltol * v.abs() + vntol) / (1.0 - reltol);
    type Law = fn(f64) -> (f64, f64);
    let laws: [(&str, &str, Law); 2] = [("c", "hsw", aswitch_law), ("z", "hzen", zener_law)];
    for (input, output, law) in laws {
        for (&v, &got) in wave(input).iter().zip(wave(output)) {
            let d = delta(v);
            let curvature = [v - d, v, v + d]
                .into_iter()
                .map(|x| law(x).1.abs())
                .fold(0.0, f64::max);
            // The source carries what the element draws, the other way round.
            let want = -law(v).0;
            let bound = 0.5 * curvature * d * d + 1e-12 * want.abs().max(1.0);
            assert!(
                (got - want).abs() <= bound,
                "{output} at {v}: {got} against {want}, beyond {bound:e}"
            );
        }
    }
}

/// The log pswitch of the PSS deck below (cntl_off 0.2, cntl_on 0.8, r_on
/// 100, r_off 100k) with 1 V across it: its current in the control voltage,
/// with that current's second derivative.
fn pswitch_log_law(c: f64) -> (f64, f64) {
    let (r_on, r_off, off, on) = (100.0_f64, 1e5_f64, 0.2, 0.8);
    if c > on {
        return (1.0 / r_on, 0.0);
    }
    if c < off {
        return (1.0 / r_off, 0.0);
    }
    let logmean = (r_on * r_off).sqrt().ln();
    let logratio = (r_on / r_off).ln();
    let (c1, c3) = (1.5 * logratio, 2.0 * logratio);
    let m = (c - off) / (on - off) - 0.5;
    let law = logmean + c1 * m - c3 * (m * m * m);
    let resistance = law.exp().max(r_on);
    let slope = c1 - 3.0 * c3 * m * m;
    let bend = -6.0 * c3 * m;
    let span = on - off;
    (
        1.0 / resistance,
        (slope * slope - bend) / resistance / (span * span),
    )
}

/// The falling linear pswitch of the PSS deck below (cntl_off 0.8, cntl_on
/// 0.2, r_on 100, r_off 10k) with 1 V across it.
fn pswitch_linear_law(c: f64) -> (f64, f64) {
    let (r_on, r_off, off, on) = (100.0, 1e4, 0.8, 0.2);
    if c > off {
        return (1.0 / r_off, 0.0);
    }
    if c < on {
        return (1.0 / r_on, 0.0);
    }
    let slope = (r_on - r_off) / (on - off);
    let resistance = c * slope + (r_off * on - r_on * off) / (on - off);
    (1.0 / resistance, 2.0 * slope * slope / resistance.powi(3))
}

/// The sidiode of the PSS deck below: ron 10, roff 100k, vfwd 0.6, vrev 3,
/// ilimit 50m, revilimit 20m, epsilon 0.1, revepsilon 0.2, rrev 20.
fn sidiode_law(v: f64) -> (f64, f64) {
    let (goff, gon, grev) = (1e-5, 0.1, 0.05);
    let (ilimit, revilimit) = (0.05, -0.02);
    let (va, vb, vc, vd) = (-3.2, -3.0, 0.6, 0.7);
    let a1 = (goff - grev) / 0.2;
    let b1 = (gon - goff) / 0.1;
    if v < va {
        let ia = goff * va + 0.5 * (va - vb) * (va - vb) * a1;
        let k = grev / revilimit;
        let t = (k * (v - va)).tanh();
        let amplitude = revilimit - ia;
        (
            amplitude * t + ia,
            -2.0 * amplitude * k * k * t * (1.0 - t * t),
        )
    } else if v < vb {
        (0.5 * (v - vb) * (v - vb) * a1 + v * goff, a1)
    } else if v < vc {
        (v * goff, 0.0)
    } else if v < vd {
        (0.5 * (v - vc) * (v - vc) * b1 + v * goff, b1)
    } else {
        let id = goff * vd + 0.5 * (vd - vc) * (vd - vc) * b1;
        let k = gon / ilimit;
        let t = (k * (v - vd)).tanh();
        let amplitude = ilimit - id;
        (
            amplitude * t + id,
            -2.0 * amplitude * k * k * t * (1.0 - t * t),
        )
    }
}

/// The spice2poly of the PSS deck below: 0.1 + x − 0.5·x² + 0.25·x³.
fn poly_law(x: f64) -> (f64, f64) {
    (0.1 + x - 0.5 * x * x + 0.25 * x * x * x, -1.0 + 1.5 * x)
}

/// pswitch, sidiode and spice2poly become behavioural sources, so a
/// periodic steady state runs through them, and each follows its law at
/// every instant: pswitch across both clamps and its transition, sidiode
/// through every region, and the polynomial over its whole input swing.
#[test]
fn translated_switch_diode_and_polynomial_run_a_periodic_steady_state() {
    let deck = "\
* pswitch, sidiode and spice2poly in a periodic steady state
vc c 0 sin(0.5 0.6 1k)
vl l 0 dc 1
apl c 0 l 0 swlog
.model swlog pswitch(cntl_off=0.2 cntl_on=0.8 log=true r_on=100 r_off=100k r_cntl_in=1meg)
hl hlog 0 vl 1
vn n 0 dc 1
apn c 0 n 0 swlin
.model swlin pswitch(cntl_off=0.8 cntl_on=0.2 log=false r_on=100 r_off=10k r_cntl_in=1meg)
hn hlin 0 vn 1
vd d 0 sin(-1 2.5 1k)
ad d 0 diode
.model diode sidiode(ron=10 roff=100k vfwd=0.6 vrev=3 ilimit=50m revilimit=20m
+ epsilon=0.1 revepsilon=0.2 rrev=20)
hd hdio 0 vd 1
vx x 0 sin(0 1.5 1k)
ap %vd(x 0) %vd(p 0) poly1
.model poly1 spice2poly(coef=[0.1 1 -0.5 0.25])
rp p 0 1k
.end
";
    let result = Engine::default()
        .run_pss(&parse(deck), PssConfig::new(1e3).with_harmonics(10))
        .unwrap_or_else(|error| panic!("PSS runs through the translations: {error}"))
        .result;
    let wave = |name: &str| {
        &result
            .waveform(1 + node(&result.node_names, name))
            .unwrap_or_else(|| panic!("V({name})"))
            .values
    };
    // As above: the linearization an element was stamped at misses its law
    // by at most half the law's curvature times the Newton step bound².
    let config = Engine::default().config().clone();
    let reltol = config.convergence_config.voltage_reltol;
    let vntol = if config.convergence_config.voltage_abstol > 0.0 {
        config.convergence_config.voltage_abstol
    } else {
        config.tolerance
    };
    let delta = |v: f64| (reltol * v.abs() + vntol) / (1.0 - reltol);
    type Law = fn(f64) -> (f64, f64);
    // A source's current is what its element draws, the other way round;
    // the polynomial's output is its node.
    let laws: [(&str, &str, Law, f64); 4] = [
        ("c", "hlog", pswitch_log_law, -1.0),
        ("c", "hlin", pswitch_linear_law, -1.0),
        ("d", "hdio", sidiode_law, -1.0),
        ("x", "p", poly_law, 1.0),
    ];
    for (input, output, law, sign) in laws {
        for (&v, &got) in wave(input).iter().zip(wave(output)) {
            let d = delta(v);
            let curvature = [v - d, v, v + d]
                .into_iter()
                .map(|x| law(x).1.abs())
                .fold(0.0, f64::max);
            let want = sign * law(v).0;
            let bound = 0.5 * curvature * d * d + 1e-12 * want.abs().max(1.0);
            assert!(
                (got - want).abs() <= bound,
                "{output} at {v}: {got} against {want}, beyond {bound:e}"
            );
        }
    }
}

/// A memristor driven up into rmax, held there, driven down into rmin and
/// held there, with the input that does it: +1 V for 1 ms, −1 V for 1 ms,
/// then 0 V, so at beta = 2e6 Ω/V/s it reaches rmax at 0.25 ms and rmin at
/// 1.5 ms when its bounds are 1k and 2k.
fn memristor_rail_deck(rmin: f64, rmax: f64) -> String {
    format!(
        "* memristor driven into both bounds and held there\n\
         vin in 0 dc 0 pwl(0 0 1u 1 1m 1 1.001m -1 2m -1 2.001m 0 3m 0)\n\
         am in 0 mem\n\
         .model mem memristor(rmin={rmin} rmax={rmax} rinit=1500 alpha=0 beta=2e6 vt=0)\n\
         .end\n"
    )
}

/// The translated memristor stops at each bound within the tolerance
/// Newton holds its state to, and stays there. Reaching a bound costs no
/// rejected step, and at most two more Newton iterations at each step the
/// state spends within its fade, one for each kink of the fade its
/// predictor can land beyond, than a run that never reaches a bound.
#[test]
fn a_translated_memristor_stops_at_its_bounds_within_newtons_tolerance() {
    use rspice_core::config::PhaseTimings;
    use rspice_core::engine::SimulationConfig;
    use std::sync::Arc;
    let run = |rmin: f64, rmax: f64| {
        let timings = Arc::new(PhaseTimings::default());
        let engine = Engine::new(SimulationConfig {
            phase_timings: Some(Arc::clone(&timings)),
            ..SimulationConfig::default()
        });
        let result = engine
            .run_tran(&parse(&memristor_rail_deck(rmin, rmax)), 3e-3, 1e-6)
            .unwrap_or_else(|error| panic!("transient: {error}"));
        (result, timings.take())
    };
    let config = SimulationConfig::default();
    let reltol = config.convergence_config.voltage_reltol;
    let vntol = if config.convergence_config.voltage_abstol > 0.0 {
        config.convergence_config.voltage_abstol
    } else {
        config.tolerance
    };
    let (railed, railed_work) = run(1000.0, 2000.0);
    let input = &railed.voltages[node(&railed.node_names, "in")];
    let branch = railed
        .branch_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("vin"))
        .expect("I(vin)");
    let current = &railed.branch_currents[branch];
    // The source carries what the memristor draws, the other way round.
    let resistance = |index: usize| -input[index] / current[index];
    let mut fading = 0;
    for (window, bound) in [((0.4e-3, 1.0e-3), 2000.0), ((1.6e-3, 2.0e-3), 1000.0)] {
        // Newton holds the state, R / rmax, to reltol·|x| + vntol.
        let width = reltol * f64::abs(bound) + vntol * 2000.0;
        let mut seen = 0;
        for (index, &time) in railed.time.iter().enumerate() {
            if input[index].abs() != 1.0 {
                continue;
            }
            let r = resistance(index);
            if (r - bound).abs() < width {
                fading += 1;
            }
            if time < window.0 || time > window.1 {
                continue;
            }
            assert!(
                (r - bound).abs() <= width + 1e-12 * bound,
                "R {r} at {time:e} against its bound {bound}, beyond {width}"
            );
            seen += 1;
        }
        assert!(seen > 0, "samples on the {bound} bound");
    }
    let (_, free_work) = run(1.0, 1.0e5);
    assert!(
        railed_work.transient_rejected_steps <= free_work.transient_rejected_steps,
        "rejected steps: {} reaching the bounds against {} clear of them",
        railed_work.transient_rejected_steps,
        free_work.transient_rejected_steps
    );
    assert!(
        railed_work.transient_newton_iterations
            <= free_work.transient_newton_iterations + 2 * fading,
        "Newton iterations: {} reaching the bounds against {} clear of them, {} steps fading",
        railed_work.transient_newton_iterations,
        free_work.transient_newton_iterations,
        fading
    );
}

/// ilimit becomes behavioural current sources, so a periodic steady state
/// runs through it. Driven past both current limits into a 40 Ω load, its
/// output current stays within them at every instant, and wherever the
/// output's current is clear of the supplies' fades the supply it flows
/// from carries all of it.
#[test]
fn a_translated_ilimit_holds_its_limits_through_a_periodic_steady_state() {
    let deck = "\
* ilimit driven past both current limits in a periodic steady state
vpos pos 0 dc 5
vneg neg 0 dc -5
vin in 0 sin(0 1.5 1k)
a1 in pos neg o lim
rl o 0 40
.model lim ilimit(in_offset=0 gain=1 r_out_source=100 r_out_sink=50
+ i_limit_source=10m i_limit_sink=10m v_pwr_range=0.1
+ i_source_range=1m i_sink_range=1m r_out_domain=0.1)
hp hpos 0 vpos 1
hn hneg 0 vneg 1
.end
";
    let result = Engine::default()
        .run_pss(&parse(deck), PssConfig::new(1e3).with_harmonics(10))
        .unwrap_or_else(|error| panic!("PSS runs through ilimit: {error}"))
        .result;
    let wave = |name: &str| {
        &result
            .waveform(1 + node(&result.node_names, name))
            .unwrap_or_else(|| panic!("V({name})"))
            .values
    };
    let config = Engine::default().config().clone();
    let reltol = config.convergence_config.voltage_reltol;
    let vntol = if config.convergence_config.voltage_abstol > 0.0 {
        config.convergence_config.voltage_abstol
    } else {
        config.tolerance
    };
    let (load, limit, fade) = (40.0, 10e-3, 2e-3);
    let (mut sourced, mut sank, mut held) = (0, 0, 0);
    for ((&v, &pos), &neg) in wave("o").iter().zip(wave("hpos")).zip(wave("hneg")) {
        // V(o) is known to Newton's tolerance, so the load's current to that
        // over the load.
        let slack = (reltol * v.abs() + vntol) / load;
        let current = v / load;
        assert!(
            current.abs() <= limit + slack,
            "load current {current} beyond the 10 mA limits"
        );
        if (current.abs() - limit).abs() <= slack {
            held += 1;
        }
        // Each supply source's current is minus what it delivers.
        if current > fade + slack {
            assert!(
                (pos + current).abs() <= slack && neg.abs() <= slack,
                "sourcing {current}: I(vpos) {pos}, I(vneg) {neg}"
            );
            sourced += 1;
        } else if current < -fade - slack {
            assert!(
                (neg + current).abs() <= slack && pos.abs() <= slack,
                "sinking {current}: I(vpos) {pos}, I(vneg) {neg}"
            );
            sank += 1;
        }
    }
    assert!(
        sourced > 0 && sank > 0 && held > 0,
        "the swing sources ({sourced}), sinks ({sank}) and reaches a limit ({held})"
    );
}

/// A dozen translated memristors, each driven past its threshold through
/// its own resistor, run the transient their code models run, and every
/// resistance stays within Newton's tolerance on the state of its bounds.
#[test]
fn a_dozen_translated_memristors_driven_past_threshold_run_their_transient() {
    use rspice_core::engine::SimulationConfig;
    let (rmin, rmax) = (1.0e3, 1.0e4);
    let mut deck = String::from("* a dozen memristors past threshold\nvin in 0 sin(0 3 1k)\n");
    for i in 1..=12 {
        deck += &format!("r{i} in m{i} {}\na{i} m{i} 0 mem\n", 1000 + i);
    }
    deck += ".model mem memristor(rmin=1k rmax=10k rinit=7k alpha=0 beta=5e7 vt=1.6)\n.end\n";
    let result = Engine::default()
        .run_tran(&parse(&deck), 5e-3, 1e-6)
        .unwrap_or_else(|error| panic!("transient: {error}"));
    let config = SimulationConfig::default();
    let reltol = config.convergence_config.voltage_reltol;
    let vntol = if config.convergence_config.voltage_abstol > 0.0 {
        config.convergence_config.voltage_abstol
    } else {
        config.tolerance
    };
    let input = &result.voltages[node(&result.node_names, "in")];
    for i in 1..=12 {
        let across = &result.voltages[node(&result.node_names, &format!("m{i}"))];
        let series = f64::from(1000 + i);
        for (index, &v) in across.iter().enumerate() {
            let drawn = (input[index] - v) / series;
            if v.abs() < 0.5 {
                continue;
            }
            let r = v / drawn;
            for bound in [rmin, rmax] {
                let outside = if bound == rmin { bound - r } else { r - bound };
                assert!(
                    outside <= reltol * bound + vntol * rmax,
                    "m{i}: R {r} at {:e} beyond its bound {bound}",
                    result.time[index]
                );
            }
        }
    }
}

/// One `hyst` instance as the code model reads it, its smoothing half-width
/// already scaled by `fraction`.
#[derive(Clone, Copy)]
struct Hyst {
    in_low: f64,
    in_high: f64,
    hyst: f64,
    lower: f64,
    upper: f64,
    domain: f64,
}

/// The settings of `hy` in the hyst decks below.
const HY: Hyst = Hyst {
    in_low: 0.0,
    in_high: 1.0,
    hyst: 0.2,
    lower: 0.0,
    upper: 10.0,
    domain: 0.01,
};

impl Hyst {
    /// The leg its first evaluation picks, at the solver's first iterate of
    /// zero: rising (`true`) where in_high + hyst + input_domain is above it.
    fn starts_rising(self) -> bool {
        0.0 < self.in_high + self.hyst + self.domain
    }

    /// The code model's output at `x` on the leg it held, rising or not, and
    /// the leg it holds after: its branches, compared as it compares them.
    fn step(self, rising: bool, x: f64) -> (f64, bool) {
        let slope = (self.upper - self.lower) / (self.in_high - self.in_low);
        let d = self.domain;
        if rising {
            let (linear, zero) = (self.in_low + self.hyst, self.in_high + self.hyst);
            if x <= linear - d {
                (self.lower, true)
            } else if d > 0.0 && x <= linear + d {
                (smooth_corner(x, linear, self.lower, d, 0.0, slope), true)
            } else if x <= zero - d {
                ((x - linear) * slope + self.lower, true)
            } else if d > 0.0 && x <= zero + d {
                (smooth_corner(x, zero, self.upper, d, slope, 0.0), true)
            } else {
                (self.upper, false)
            }
        } else {
            let (linear, zero) = (self.in_high - self.hyst, self.in_low - self.hyst);
            if x >= linear + d {
                (self.upper, false)
            } else if d > 0.0 && x >= linear - d {
                (smooth_corner(x, linear, self.upper, d, slope, 0.0), false)
            } else if x >= zero + d {
                ((x - zero) * slope + self.lower, false)
            } else if d > 0.0 && x >= zero - d {
                (smooth_corner(x, zero, self.lower, d, 0.0, slope), false)
            } else {
                (self.lower, true)
            }
        }
    }

    /// The input past which the rising leg turns to the falling one, and the
    /// one below which the falling leg turns back.
    fn edges(self) -> (f64, f64) {
        let d = self.domain.abs();
        let on = (self.in_low + self.hyst).max(self.in_high + self.hyst) + d;
        let off = (self.in_high - self.hyst).min(self.in_low - self.hyst) - d;
        (on, off)
    }
}

/// The node a translated hyst holds its leg on: 1 V on the falling leg and
/// 2 V on the rising one.
fn hyst_leg(names: &[String], owner: &str) -> usize {
    node(names, &format!("{owner}.__leg1"))
}

/// A translated `hyst` is its code model at every accepted point of a
/// transient whose input turns back inside the band on both legs: each
/// output is the leg the code model held, at the input there, through its
/// rounded corners, with an absolute and a fractional smoothing domain, a
/// negative one, reversed thresholds and a current input; and the leg
/// changes at the point the code model's does. The outputs follow their
/// input algebraically, so each is solved to the deck's Newton bound,
/// reltol·|v| + vntol.
#[test]
fn a_translated_hyst_keeps_its_leg_through_reversals_inside_its_band() {
    let deck = "\
* hyst turned back inside its band
.options reltol=1e-6 vntol=1e-9
vin in 0 dc 0 pwl(0 0 1m 0.9 2m 0.4 3m 1.0 4m 1.5 5m 0.6 6m 1.1 7m 0.2 8m 0.7 9m -0.5 10m 0.5)
a1 in o1 hy
a2 in o2 hyf
a3 in o3 hyn
a4 in o4 hyr
rin in ic 1
a5 %i ic o5 hy
.model hy hyst (in_low=0 in_high=1 hyst=0.2 out_lower_limit=0 out_upper_limit=10
+ input_domain=0.01 fraction=false)
.model hyf hyst (in_low=0 in_high=1 hyst=0.2 out_lower_limit=0 out_upper_limit=10
+ input_domain=0.05 fraction=true)
.model hyn hyst (in_low=0 in_high=1 hyst=0.2 out_lower_limit=0 out_upper_limit=10
+ input_domain=-0.05 fraction=false)
.model hyr hyst (in_low=0.8 in_high=-0.2 hyst=0.05 out_lower_limit=0 out_upper_limit=10
+ input_domain=0.02 fraction=false)
r1 o1 0 1k
r2 o2 0 1k
r3 o3 0 1k
r4 o4 0 1k
r5 o5 0 1k
.end
";
    let (reltol, vntol) = (1e-6, 1e-9);
    let result = Engine::default()
        .run_tran(&parse(deck), 10e-3, 12e-6)
        .unwrap_or_else(|error| panic!("transient: {error}"));
    let input = &result.voltages[node(&result.node_names, "in")];
    let instances = [
        ("a1", "o1", HY),
        ("a2", "o2", Hyst { domain: 0.05, ..HY }),
        (
            "a3",
            "o3",
            Hyst {
                domain: -0.05,
                ..HY
            },
        ),
        (
            "a4",
            "o4",
            Hyst {
                in_low: 0.8,
                in_high: -0.2,
                hyst: 0.05,
                domain: 0.02,
                ..HY
            },
        ),
        ("a5", "o5", HY),
    ];
    for (owner, out, hyst) in instances {
        let output = &result.voltages[node(&result.node_names, out)];
        let leg = &result.voltages[hyst_leg(&result.node_names, owner)];
        let mut rising = hyst.starts_rising();
        let mut changes = 0;
        for (index, &x) in input.iter().enumerate() {
            let (want, after) = hyst.step(rising, x);
            let time = result.time[index];
            assert!(
                (output[index] - want).abs() <= reltol * want.abs() + vntol,
                "{owner}: V({out}) {} at {time:e}, input {x}, against {want}",
                output[index]
            );
            let held = if after { 2.0 } else { 1.0 };
            assert!(
                (leg[index] - held).abs() <= reltol * held + vntol,
                "{owner}: leg {} at {time:e}, input {x}, where the code model holds {}",
                leg[index],
                if after {
                    "the rising leg"
                } else {
                    "the falling leg"
                }
            );
            changes += usize::from(after != rising);
            rising = after;
        }
        // Up past the band at 3.5 ms and below it at 8.9 ms; o4's falling
        // leg is its first, which it leaves only below the band.
        let expected = if owner == "a4" { 1 } else { 2 };
        assert_eq!(changes, expected, "{owner}: leg changes");
    }
}

/// A translated `hyst` changes leg at the first accepted point past its
/// band's edge, as the code model does: the input is short of the edge at
/// the point before and past it at that point, so the change comes after
/// the input's exact crossing by less than that step, at most the step
/// ceiling h. The change moves nothing, so nothing dates it closer. The
/// output's edges through 5 V, on the ramps of the two legs, fall within
/// linear interpolation's error of their exact instants: h²/8·|y''| over the
/// slope |y'| across the step.
#[test]
fn a_translated_hyst_changes_leg_at_the_first_step_past_its_band() {
    let deck = "\
* hyst through its band each period
vin in 0 sin(0.5 1 1k)
a1 in o1 hy
.model hy hyst (in_low=0 in_high=1 hyst=0.2 out_lower_limit=0 out_upper_limit=10
+ input_domain=0.01 fraction=false)
r1 o1 0 1k
.end
";
    let (amplitude, omega) = (1.0, 2.0 * std::f64::consts::PI * 1e3);
    let input = |time: f64| 0.5 + amplitude * (omega * time).sin();
    let h = 2e-6;
    let result = Engine::default()
        .run_tran(&parse(deck), 2e-3, h)
        .unwrap_or_else(|error| panic!("transient: {error}"));
    let leg = &result.voltages[hyst_leg(&result.node_names, "a1")];
    let output = &result.voltages[node(&result.node_names, "o1")];
    let (on, off) = HY.edges();
    let mut changes = Vec::new();
    for index in 1..result.time.len() {
        let (before, after) = (leg[index - 1] > 1.5, leg[index] > 1.5);
        if before == after {
            continue;
        }
        let (t0, t1) = (result.time[index - 1], result.time[index]);
        let edge = if before { on } else { off };
        let (x0, x1) = (input(t0), input(t1));
        assert!(
            if before {
                x0 <= edge && x1 > edge
            } else {
                x0 >= edge && x1 < edge
            },
            "leg changed over [{t0:e}, {t1:e}], input {x0} to {x1}, not at the first point \
             past {edge}"
        );
        // The input's crossing of the edge inside the step, by bisection.
        let (mut low, mut high) = (t0, t1);
        for _ in 0..200 {
            let middle = 0.5 * (low + high);
            if (input(middle) - edge) * (input(t0) - edge) > 0.0 {
                low = middle;
            } else {
                high = middle;
            }
        }
        let crossing = 0.5 * (low + high);
        assert!(
            t1 - crossing <= t1 - t0 && t1 - t0 <= h * (1.0 + 1e-12),
            "leg changed at {t1:e}, {:e} after the input crossed {edge} at {crossing:e}, \
             in a step of {:e}",
            t1 - crossing,
            t1 - t0
        );
        changes.push(t1);
    }
    assert_eq!(changes.len(), 4, "two leg changes a period: {changes:?}");

    // The rising leg crosses 5 V at an input of 0.7, the falling one at 0.3.
    let mut edges = 0;
    for index in 1..result.time.len() {
        let (y0, y1) = (output[index - 1] - 5.0, output[index] - 5.0);
        if y0 == 0.0 || y0.signum() == y1.signum() {
            continue;
        }
        let (t0, t1) = (result.time[index - 1], result.time[index]);
        let at = t0 + (t1 - t0) * y0 / (y0 - y1);
        let level: f64 = if y1 > y0 { 0.7 } else { 0.3 };
        let phase = (level - 0.5).asin();
        let period = 1e-3;
        let base = if y1 > y0 {
            phase / omega
        } else {
            (std::f64::consts::PI - phase) / omega
        };
        let exact = base + ((at - base) / period).round() * period;
        // |y''| ≤ 10·ω²·(|sin| + ωh) and |y'| ≥ 10·ω·(|cos| − ωh) across the
        // step, from their values at its exact crossing.
        let wh = omega * (t1 - t0);
        let sine = (omega * exact).sin().abs() + wh;
        let cosine = (omega * exact).cos().abs() - wh;
        let bound = (t1 - t0).powi(2) / 8.0 * omega * sine / cosine;
        assert!(
            (at - exact).abs() <= bound,
            "V(o1) crossed 5 V at {at:e}, {:e} from its exact {exact:e}, beyond {bound:e}",
            at - exact
        );
        edges += 1;
    }
    assert_eq!(edges, 4, "two output edges a period");
}

/// A translated `hyst` runs a periodic steady state, which its code model
/// refuses: through an RC of τ = T/2π its output is the law of its legs at
/// each sample, and the filtered node is a long transient's last period.
/// The shooting certifies its orbit to the default reltol (1e-3) of the
/// 10 V span plus vntol (1e-6). The transient's trapezoid, on steps of at
/// most h, leaves (h²/12)·max|v'''|·(τ + h), since each step's error decays
/// at least as e^{-h/τ}; v' = (u - v)/τ with u the hyst's output gives
/// |v'| ≤ span/τ, |v''| ≤ (S·Aω + span/τ)/τ and |v'''| ≤ (|u''| + |v''|)/τ,
/// with |u''| ≤ S/(2d)·(Aω)² + S·Aω² in a corner of half-width d and ramp
/// slope S. Each restart at a change of leg, at most two a period and the
/// start, adds an order-one step's (h²/2)·|v''|, decayed by e^{-T/τ} a
/// period, so three in all; interpolating between samples adds (h²/8)·|v''|.
#[test]
fn a_translated_hyst_runs_a_periodic_steady_state() {
    let deck = "\
* hyst into an RC, periodic
vin in 0 sin(0.5 1 1k)
a1 in o hy
.model hy hyst (in_low=0 in_high=1 hyst=0.2 out_lower_limit=0 out_upper_limit=10
+ input_domain=0.01 fraction=false)
r1 o c 1k
c1 c 0 159.15494309189535n
.end
";
    let netlist = parse(deck);
    let engine = Engine::default();
    let frequency = 1e3;
    let period = 1.0 / frequency;
    let (amplitude, omega) = (1.0, 2.0 * std::f64::consts::PI * frequency);
    let tau = 1e3 * 159.154_943_091_895_35e-9;
    let input = |time: f64| 0.5 + amplitude * (omega * time).sin();
    let span = HY.upper - HY.lower;
    let slope = span / (HY.in_high - HY.in_low);

    let pss = engine
        .run_pss(&netlist, PssConfig::new(frequency).with_harmonics(10))
        .unwrap_or_else(|error| panic!("PSS runs through the translated hyst: {error}"))
        .result;
    let wave = |name: &str| {
        pss.waveform(1 + node(&pss.node_names, name))
            .unwrap_or_else(|| panic!("V({name})"))
            .values
            .clone()
    };
    let (out, filtered) = (wave("o"), wave("c"));
    let pss_bound = 1e-3 * span + 1e-6;
    // On the orbit the falling leg runs from the input's rise past the
    // band's upper edge to its fall below the lower one.
    let (on, off) = HY.edges();
    let rise_past = (on - 0.5).asin() / omega;
    let fall_below = (std::f64::consts::PI - (off - 0.5).asin()) / omega;
    for (&time, &got) in pss.time.iter().zip(&out) {
        let phase = time.rem_euclid(period);
        let rising = !(rise_past < phase && phase <= fall_below);
        let want = HY.step(rising, input(time)).0;
        assert!(
            (got - want).abs() <= pss_bound,
            "PSS V(o) {got} at {time:e} against {want}"
        );
    }

    let h = period / 1000.0;
    let periods = 5.0;
    let tran = engine
        .run_tran(&netlist, periods * period, h)
        .expect("transient runs");
    let node_c = &tran.voltages[node(&tran.node_names, "c")];
    let last: Vec<(f64, f64)> = tran
        .time
        .iter()
        .zip(node_c)
        .filter(|(time, _)| **time >= (periods - 1.0) * period)
        .map(|(&time, &value)| (time - (periods - 1.0) * period, value))
        .collect();
    let v1 = span / tau;
    let v2 = (slope * amplitude * omega + v1) / tau;
    let u2 =
        slope / (2.0 * HY.domain) * (amplitude * omega).powi(2) + slope * amplitude * omega * omega;
    let v3 = (u2 + v2) / tau;
    let trapezoid = h * h / 12.0 * v3 * (tau + h);
    let restarts = 3.0 * h * h / 2.0 * v2;
    let between = h * h / 8.0 * v2;
    let bound = pss_bound + trapezoid + restarts + between;
    for (&time, &got) in pss.time.iter().zip(&filtered) {
        let phase = time.rem_euclid(period);
        let after = last
            .partition_point(|&(sample, _)| sample < phase)
            .clamp(1, last.len() - 1);
        let ((t0, y0), (t1, y1)) = (last[after - 1], last[after]);
        let tran_value = y0 + (y1 - y0) * (phase - t0) / (t1 - t0);
        assert!(
            (got - tran_value).abs() <= bound,
            "PSS V(c) {got} at {time:e} against the transient's last period {tran_value}, \
             beyond {bound:e}"
        );
    }
}

/// A `delay` deck: a fixed 100 us delay `a1` of `source`, and `a2` with no
/// delay, which passes its input through.
fn delay_deck(source: &str) -> String {
    format!(
        "\
* fixed delay
vin in 0 {source}
a1 in o1 null dfix
.model dfix delay (delay=100u buffer_size=1000)
a2 in o2 null dnone
.model dnone delay (delay=0)
r1 o1 0 1k
r2 o2 0 1k
.end
"
    )
}

const DELAY: f64 = 100e-6;

fn ac_node(engine: &Engine, netlist: &Netlist, frequency: f64, name: &str) -> Complex64 {
    let point = engine
        .run_ac(netlist, &[frequency])
        .unwrap_or_else(|error| panic!("AC at {frequency:e} Hz solves: {error}"))
        .remove(0);
    point.voltages[node(&point.node_names, name)]
}

/// A translated fixed `delay` is a matched lossless line: its input at the
/// operating point, and its input times e^{-jωτ} in AC, each to the
/// rounding of a handful of unknowns and of the phase ωτ; with no delay it
/// passes the input through.
#[test]
fn a_translated_delay_is_its_input_at_dc_and_its_delay_in_ac() {
    let netlist = parse(&delay_deck("dc 0.75 ac 1"));
    let engine = Engine::default();
    let op = engine.run_dc_op(&netlist).expect("operating point solves");
    for name in ["o1", "o2"] {
        let got = op.node_voltages[node(&op.node_names, name)];
        assert!(
            (got - 0.75).abs() <= TLINE_TOLERANCE,
            "V({name}) {got} at the operating point"
        );
    }
    for frequency in [100.0, 1e3, 1e4, 1e5] {
        let omega = 2.0 * std::f64::consts::PI * frequency;
        let want = Complex64::new(0.0, -omega * DELAY).exp();
        let delayed = ac_node(&engine, &netlist, frequency, "o1");
        assert!(
            (delayed - want).norm() <= TLINE_TOLERANCE * (1.0 + omega * DELAY),
            "AC V(o1) {delayed} at {frequency} Hz against {want}"
        );
        let through = ac_node(&engine, &netlist, frequency, "o2");
        assert!(
            (through - 1.0).norm() <= TLINE_TOLERANCE,
            "AC V(o2) {through} at {frequency} Hz"
        );
    }
}

/// A translated fixed `delay` delays its input in a transient, holds the
/// input's value at time zero until the delay has passed, and runs the
/// periodic analyses its code model refuses. The line reads its history by
/// quadratic interpolation, `A(ωh)³/3` for steps of at most h, away from the
/// corner where the delayed sine starts; harmonic balance gives the
/// fundamental `A·(-j)·e^{-jωτ}` to its tolerance, and the shooting PSS the
/// waveform to its certificate, reltol (1e-3) of the amplitude plus vntol.
#[test]
fn a_translated_delay_delays_in_a_transient_and_a_periodic_steady_state() {
    let netlist = parse(&delay_deck("sin(0.5 0.5 1k)"));
    let engine = Engine::default();
    let (offset, amplitude, frequency) = (0.5, 0.5, 1e3);
    let omega = 2.0 * std::f64::consts::PI * frequency;
    let exact = |time: f64| offset + amplitude * (omega * (time - DELAY).max(0.0)).sin();

    let step = 1e-6;
    let tran = engine
        .run_tran(&netlist, 3e-3, step)
        .expect("transient runs");
    let delayed = &tran.voltages[node(&tran.node_names, "o1")];
    let bound = amplitude * (omega * step).powi(3) / 3.0 + TLINE_TOLERANCE;
    for (&time, &got) in tran.time.iter().zip(delayed) {
        if (time - DELAY).abs() <= 3.0 * step {
            continue;
        }
        assert!(
            (got - exact(time)).abs() <= bound,
            "transient V(o1) {got} at {time:e} against {}",
            exact(time)
        );
    }

    let config = HbConfig::new(frequency);
    let hb = engine
        .run_hb(&netlist, config.clone())
        .unwrap_or_else(|error| panic!("harmonic balance runs: {error}"));
    assert!(hb.converged);
    let row = hb
        .result
        .spectral_voltages
        .iter()
        .find(|row| row.node_name.eq_ignore_ascii_case("o1"))
        .expect("V(o1) solved");
    let want = amplitude * Complex64::new(0.0, -1.0) * Complex64::new(0.0, -omega * DELAY).exp();
    assert!(
        (row.coefficients[0] - offset).norm() <= config.tolerance + config.abstol
            && (row.coefficients[1] - want).norm() <= config.tolerance + config.abstol,
        "HB V(o1) DC {} and fundamental {} against {want}",
        row.coefficients[0],
        row.coefficients[1]
    );

    let pss = engine
        .run_pss(&netlist, PssConfig::new(frequency).with_harmonics(10))
        .unwrap_or_else(|error| panic!("PSS runs: {error}"))
        .result;
    let wave = pss
        .waveform(1 + node(&pss.node_names, "o1"))
        .expect("V(o1)");
    let periodic = |time: f64| offset + amplitude * (omega * (time - DELAY)).sin();
    let pss_bound = 1e-3 * amplitude + 1e-6;
    for (&time, &got) in pss.time.iter().zip(&wave.values) {
        assert!(
            (got - periodic(time)).abs() <= pss_bound,
            "PSS V(o1) {got} at {time:e} against {}",
            periodic(time)
        );
    }
}

/// A virtual data file a test registers, unregistered when the test ends.
/// Every XSPICE test shares this executable's registry, so each test
/// registers a path of its own.
struct VirtualDataFile(&'static str);

impl VirtualDataFile {
    fn new(path: &'static str, contents: &str) -> Self {
        register_data_file(path, contents).expect("data file registers");
        Self(path)
    }
}

impl Drop for VirtualDataFile {
    fn drop(&mut self) {
        let _ = unregister_data_file(self.0);
    }
}

/// The file the translated filesource plays: a time and three columns a
/// row, and a fourth column its three outputs do not read.
const FILE_ROWS: &str = "\
* time a b c (unread)
1 0.5 2 1 9
2 1.5 -1 3 9
4 1.0 0.5 2 9
5 -0.5 0 0 9
";

/// FILE_ROWS as the deck's transforms read them, computed as the code model
/// computes them: times scaled by 1e-4 and offset by -1.5e-4, so the first
/// row comes before zero, the first column doubled and raised by 0.25, the
/// third scaled by 1e-3.
fn file_rows() -> Vec<(f64, [f64; 3])> {
    [
        (1.0, [0.5, 2.0, 1.0]),
        (2.0, [1.5, -1.0, 3.0]),
        (4.0, [1.0, 0.5, 2.0]),
        (5.0, [-0.5, 0.0, 0.0]),
    ]
    .into_iter()
    .map(|(time, [a, b, c])| {
        (
            -1.5e-4 + time * 1e-4,
            [a * 2.0 + 0.25, b * 1.0 + 0.0, c * 1e-3 + 0.0],
        )
    })
    .collect()
}

/// What the code model plays at `time` from zero on, for rows whose first
/// time is before zero: the line through the rows either side, and after
/// the last row that row.
fn file_law(rows: &[(f64, [f64; 3])], time: f64) -> [f64; 3] {
    match rows.windows(2).find(|pair| time < pair[1].0) {
        Some(pair) => {
            let ((t0, v0), (t1, v1)) = (pair[0], pair[1]);
            let alpha = (time - t0) / (t1 - t0);
            std::array::from_fn(|column| v0[column] + alpha * (v1[column] - v0[column]))
        }
        None => rows[rows.len() - 1].1,
    }
}

/// The three outputs of the filesource deck at one solution: V(oa), the
/// differential V(ob) - V(obn), and V(oc), which the current output drives
/// through 1 kΩ; with the Newton bound on each, reltol·|v| + vntol per node
/// read (reltol 1e-6 and vntol 1e-9 in the deck).
fn file_outputs(names: &[String], voltages: impl Fn(usize) -> f64) -> [(f64, f64); 3] {
    let read = |name: &str| voltages(node(names, name));
    let (b_pos, b_neg) = (read("ob"), read("obn"));
    [
        (read("oa"), 1e-6 * read("oa").abs() + 1e-9),
        (b_pos - b_neg, 1e-6 * (b_pos.abs() + b_neg.abs()) + 2e-9),
        (read("oc"), 1e-6 * read("oc").abs() + 1e-9),
    ]
}

/// The file's values as the deck's outputs read them: the current output's
/// column drives -1 kΩ times itself onto oc.
fn file_readings(values: [f64; 3]) -> [f64; 3] {
    [values[0], values[1], -1e3 * values[2]]
}

/// A translated filesource plays each column of its file onto its output's
/// element, a voltage, a differential voltage and a current, exactly as the
/// code model does: at the operating point the line through the rows either
/// side of zero, then the line between rows at every instant, each row's
/// time landed on; AC sees no input.
#[test]
fn a_translated_filesource_plays_its_rows_exactly() {
    let _file = VirtualDataFile::new("virtual://translations/filesource-rows", FILE_ROWS);
    let netlist = parse(
        "\
* translated filesource
.options reltol=1e-6 vntol=1e-9
a1 [%v(oa) %vd(ob obn) %i(oc)] fs
.model fs filesource (file=\"virtual://translations/filesource-rows\" timescale=1e-4
+ timeoffset=-1.5e-4 amplscale=[2 1 1e-3] amploffset=[0.25 0 0])
ra oa 0 1k
rb ob 0 1k
rbn obn 0 1k
rc oc 0 1k
vac x 0 dc 0 ac 1
rx x 0 1k
.end
",
    );
    let engine = Engine::default();
    let rows = file_rows();
    let check = |what: &str, time: f64, outputs: [(f64, f64); 3]| {
        let want = file_readings(file_law(&rows, time));
        for (column, ((got, bound), want)) in outputs.into_iter().zip(want).enumerate() {
            assert!(
                (got - want).abs() <= bound,
                "{what} output {column} {got} at {time:e} against {want}"
            );
        }
    };

    let op = engine.run_dc_op(&netlist).expect("operating point solves");
    check(
        "operating point",
        0.0,
        file_outputs(&op.node_names, |index| op.node_voltages[index]),
    );

    let tran = engine
        .run_tran(&netlist, 7e-4, 1e-5)
        .expect("transient runs");
    for (index, &time) in tran.time.iter().enumerate() {
        check(
            "transient",
            time,
            file_outputs(&tran.node_names, |node| tran.voltages[node][index]),
        );
    }
    for (time, _) in rows.iter().filter(|(time, _)| *time > 0.0) {
        assert!(
            tran.time.contains(time),
            "the transient lands on the row at {time:e}: {:?}",
            tran.time
        );
    }

    let point = engine
        .run_ac(&netlist, &[1e3])
        .expect("AC solves")
        .remove(0);
    for name in ["oa", "ob", "obn", "oc"] {
        let got = point.voltages[node(&point.node_names, name)];
        assert_eq!(got.norm(), 0.0, "AC V({name}) {got}");
    }
}

/// A translated filesource whose table holds one value runs the periodic
/// steady state its code model refuses. Its 1 V and a 1 kHz sine drive one
/// node through 1 kΩ each with C to ground, a pole at ω: V(c) settles to
/// 0.5 + 0.5·Im(e^{jωt}/(1 + j)), which the shooting PSS gives to its
/// certificate, reltol (1e-3) of the largest |V| plus vntol, with the 1 V to
/// reltol·|V| plus vntol. A table that changes is no drive periodic from the
/// time origin, which PSS asks of every source, and harmonic balance takes
/// no PWL source.
#[test]
fn a_translated_filesource_runs_a_periodic_steady_state() {
    let _file = VirtualDataFile::new("virtual://translations/filesource-level", "0 1\n1 1\n");
    let frequency = 1e3;
    let omega = 2.0 * std::f64::consts::PI * frequency;
    let capacitance = 2.0 / (omega * 1e3);
    let netlist = parse(&format!(
        "\
* translated filesource beside a sine
a1 o fs
.model fs filesource (file=\"virtual://translations/filesource-level\" timescale=1e-4)
vs s 0 sin(0 1 1k)
r1 o c 1k
r2 s c 1k
c1 c 0 {capacitance:.17e}
.end
"
    ));
    let engine = Engine::default();
    let response = Complex64::new(1.0, 0.0) / Complex64::new(1.0, 1.0);
    let settled = |time: f64| 0.5 + 0.5 * (response * Complex64::new(0.0, omega * time).exp()).im;

    let pss = engine
        .run_pss(&netlist, PssConfig::new(frequency).with_harmonics(10))
        .unwrap_or_else(|error| panic!("PSS runs: {error}"))
        .result;
    let held = pss.waveform(1 + node(&pss.node_names, "o")).expect("V(o)");
    let wave = pss.waveform(1 + node(&pss.node_names, "c")).expect("V(c)");
    let pss_bound = 1e-3 * (0.5 + 0.5 * response.norm()) + 1e-6;
    for ((&time, &o), &c) in pss.time.iter().zip(&held.values).zip(&wave.values) {
        assert!((o - 1.0).abs() <= 1e-3 + 1e-6, "PSS V(o) {o} at {time:e}");
        assert!(
            (c - settled(time)).abs() <= pss_bound,
            "PSS V(c) {c} at {time:e} against {}",
            settled(time)
        );
    }
}

/// A filesource whose table jumps stays on the code model, which refuses the
/// periodic steady state: one held a row at a time, and one whose first row
/// comes after zero and differs from its second.
#[test]
fn a_filesource_whose_table_jumps_stays_on_the_code_model() {
    let _file = VirtualDataFile::new("virtual://translations/filesource-jumps", "0 0\n1 1\n");
    for settings in ["amplstep=true", "timeoffset=1"] {
        let netlist = parse(&format!(
            "\
* filesource that jumps
a1 o fs
.model fs filesource (file=\"virtual://translations/filesource-jumps\" {settings})
vs s 0 sin(0 1 1k)
r1 o s 1k
.end
"
        ));
        assert!(
            Engine::default()
                .run_pss(&netlist, PssConfig::new(1e3).with_harmonics(10))
                .is_err(),
            "PSS of a filesource with {settings} runs, so it was translated"
        );
    }
}

/// A coupled pair without loss, its even and odd modes 60 Ω and 40 Ω with
/// different permittivities: p1 driven by `source` through 50 Ω, and the
/// other three ports terminated in 50 Ω.
fn cpline_deck(source: &str) -> String {
    format!(
        "\
* coupled pair
vin in 0 {source}
rs in p1 50
a1 p1 0 p2 0 p3 0 p4 0 p1 0 p2 0 p3 0 p4 0 cpl
.model cpl cpline (l=0.5 ze=60 zo=40 ere=4 ero=3)
rl p2 0 50
rf p3 0 50
rn p4 0 50
.end
"
    )
}

/// The pair's modes: impedance and time of flight l·√εr/c0.
const CPLINE_MODES: [(f64, f64); 2] = [
    (60.0, 0.5 * 2.0 / 299_792_458.0),
    (40.0, 0.5 * 1.732_050_807_568_877_2 / 299_792_458.0),
];

/// The voltages at p1, p2, p3 and p4 per volt of the source at `omega`,
/// from the impedance matrix ngspice's AC builds. With every end at 50 Ω the
/// modes part: each is one line of its impedance and delay, driven by half
/// the source through 50 Ω and loaded by 50 Ω at its far end, and line one's
/// ports read the sum of the modes, line two's the difference.
fn cpline_response(omega: f64) -> [Complex64; 4] {
    let ends = CPLINE_MODES.map(|(impedance, delay)| {
        let theta = omega * delay;
        let a = Complex64::new(theta.cos(), 0.0);
        let b = Complex64::new(0.0, impedance * theta.sin());
        let c = Complex64::new(0.0, theta.sin() / impedance);
        let far = 0.5 / (a + b / 50.0 + 50.0 * (c + a / 50.0));
        (far * (a + b / 50.0), far)
    });
    let [(even_near, even_far), (odd_near, odd_far)] = ends;
    [
        even_near + odd_near,
        even_far + odd_far,
        even_far - odd_far,
        even_near - odd_near,
    ]
}

/// A translated lossless cpline is the coupled pair ngspice's AC builds: at
/// the operating point each line a short, in AC the pair's impedance matrix,
/// to the rounding of the native lines' phase ωτ and a few dozen unknowns,
/// and at the operating point to the drop of the pair's 10 mA, half of it in
/// each mode, on the lines' DC resistance, 1e-12 of 2·ze and of 2·zo.
#[test]
fn a_translated_cpline_is_its_coupled_pair_at_dc_and_in_ac() {
    let engine = Engine::default();
    // Line two's returns are line one's, or a node of their own.
    let shared = cpline_deck("dc 1 ac 1");
    let split = shared
        .replace("p3 0 p4 0", "p3 g p4 g")
        .replace("vin in", "vg g 0 0\nvin in");
    for deck in [shared, split] {
        let netlist = parse(&deck);
        let op = engine.run_dc_op(&netlist).expect("operating point solves");
        for (name, want) in [("p1", 0.5), ("p2", 0.5), ("p3", 0.0), ("p4", 0.0)] {
            let got = op.node_voltages[node(&op.node_names, name)];
            assert!(
                (got - want).abs() <= TLINE_TOLERANCE + 1e-12 * (120.0 + 80.0) * 5e-3,
                "V({name}) {got} at the operating point against {want}"
            );
        }
        for frequency in [1e6, 3e7, 1e8, 4e8] {
            let omega = 2.0 * std::f64::consts::PI * frequency;
            let longest = CPLINE_MODES[0].1;
            let point = engine
                .run_ac(&netlist, &[frequency])
                .unwrap_or_else(|error| panic!("AC at {frequency:e} Hz solves: {error}"))
                .remove(0);
            for (name, want) in ["p1", "p2", "p3", "p4"]
                .into_iter()
                .zip(cpline_response(omega))
            {
                let got = point.voltages[node(&point.node_names, name)];
                assert!(
                    (got - want).norm() <= TLINE_TOLERANCE * (1.0 + omega * longest),
                    "AC V({name}) {got} at {frequency:e} Hz against {want}"
                );
            }
        }
    }
}

/// With its second conductor grounded at both ends a translated cpline's two
/// modal lines join the same nodes, a loop at DC: line one is still a short,
/// to the same bound.
#[test]
fn a_translated_cpline_with_a_grounded_line_solves_its_operating_point() {
    let deck = cpline_deck("dc 1")
        .replace("p3 0 p4 0", "0 0 0 0")
        .replace("rf p3 0 50\nrn p4 0 50\n", "");
    let op = Engine::default()
        .run_dc_op(&parse(&deck))
        .expect("operating point solves");
    for name in ["p1", "p2"] {
        let got = op.node_voltages[node(&op.node_names, name)];
        assert!(
            (got - 0.5).abs() <= TLINE_TOLERANCE + 1e-12 * (120.0 + 80.0) * 5e-3,
            "V({name}) {got} at the operating point"
        );
    }
}

/// A translated lossless cpline runs the periodic analyses its code model
/// refuses: driven by a 50 MHz sine, harmonic balance gives each port the
/// AC response times the sine, `A·(-j)·H(ω)`, to its tolerance, and the
/// shooting PSS the waveform to its certificate, reltol (1e-3) of the
/// amplitude plus vntol.
#[test]
fn a_translated_cpline_runs_a_periodic_steady_state() {
    let frequency = 5e7;
    let omega = 2.0 * std::f64::consts::PI * frequency;
    let netlist = parse(&cpline_deck("sin(0 1 50meg)"));
    let engine = Engine::default();
    let response = cpline_response(omega);

    let config = HbConfig::new(frequency);
    let hb = engine
        .run_hb(&netlist, config.clone())
        .unwrap_or_else(|error| panic!("harmonic balance runs: {error}"));
    assert!(hb.converged);
    for (name, h) in ["p1", "p2", "p3", "p4"].into_iter().zip(response) {
        let row = hb
            .result
            .spectral_voltages
            .iter()
            .find(|row| row.node_name.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("V({name}) solved"));
        let want = Complex64::new(0.0, -1.0) * h;
        assert!(
            row.coefficients[0].norm() <= config.tolerance + config.abstol
                && (row.coefficients[1] - want).norm() <= config.tolerance + config.abstol,
            "HB V({name}) DC {} and fundamental {} against {want}",
            row.coefficients[0],
            row.coefficients[1]
        );
    }

    let pss = engine
        .run_pss(&netlist, PssConfig::new(frequency).with_harmonics(10))
        .unwrap_or_else(|error| panic!("PSS runs: {error}"))
        .result;
    for (name, h) in ["p1", "p2", "p3", "p4"].into_iter().zip(response) {
        let wave = pss
            .waveform(1 + node(&pss.node_names, name))
            .unwrap_or_else(|| panic!("V({name})"));
        let bound = 1e-3 * h.norm() + 1e-6;
        for (&time, &got) in pss.time.iter().zip(&wave.values) {
            let want = (h * Complex64::new(0.0, omega * time).exp()).im;
            assert!(
                (got - want).abs() <= bound,
                "PSS V({name}) {got} at {time:e} against {want}"
            );
        }
    }
}
