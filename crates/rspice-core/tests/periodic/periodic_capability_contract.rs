//! Deck-level behaviour of the periodic-analysis capability declarations.
//!
//! The declaration table itself is checked family by family in the engine's
//! unit tests. These cases prove the queries over it reach the analyses: a
//! family the table admits is not refused, a family it refuses is refused
//! before any solver work, and the refusal names the missing capability rather
//! than only the device.

use rspice_core::analysis::PssConfig;
use rspice_core::analysis::harmonic_balance::HbConfig;
use rspice_core::engine::{Engine, SimulationConfig, SimulationError};
use rspice_core::netlist::Netlist;

const F0: f64 = 1.0e6;

fn engine() -> Engine {
    Engine::new(SimulationConfig::default())
}

fn parse(deck: &str) -> Netlist {
    Netlist::parse(deck).expect("capability fixture deck parses")
}

fn hb_error(deck: &str) -> String {
    engine()
        .run_hb(&parse(deck), HbConfig::new(F0).with_harmonics(2))
        .expect_err("this deck must be refused before exact HB solving")
        .to_string()
}

/// Whether a message is one of the capability preflights rather than a solver
/// or convergence outcome. Admission tests assert the absence of these.
fn is_capability_rejection(message: &str) -> bool {
    message.contains("HB runtime does not yet support")
        || message.contains("MNA is unavailable")
        || message.contains("Pole-zero analysis does not yet support")
        || message.contains("PSS state evolution is unavailable")
        || message.contains("HB Envelope continuation is unavailable")
        || message.contains("cyclostationary colored-noise folding")
}

fn assert_admitted<T>(outcome: Result<T, SimulationError>, what: &str) {
    if let Err(error) = outcome {
        let message = error.to_string();
        assert!(
            !is_capability_rejection(&message),
            "{what} is declared supported and must not hit a capability preflight: {message}"
        );
    }
}

#[test]
fn harmonic_balance_admits_every_family_the_table_declares_supported() {
    let cases = [
        (
            "linear R/L/C with independent and controlled sources",
            "\
* declared-complete linear families
vin in 0 sin(0 1 1meg)
r1 in mid 1k
l1 mid out 1u
c1 out 0 100p
e1 buf 0 out 0 2.0
g1 0 sink out 0 1m
rsink sink 0 1k
i1 0 mid dc 0
.end
",
        ),
        (
            "LEVEL=1 diode inside its declared restriction",
            "\
* declared-restricted diode, inside the restriction
vin in 0 sin(0 0.4 1meg)
r1 in a 1k
d1 a 0 dmod
.model dmod d(is=1e-14 cjo=1p)
.end
",
        ),
        (
            "LEVEL=1 MOSFET inside its declared restriction",
            "\
* declared-restricted classic MOS, inside the restriction
vd d 0 dc 1
vg g 0 sin(0 0.2 1meg)
m1 d g 0 0 mmod l=1u w=10u
.model mmod nmos (level=1 vto=0.5 kp=1m)
rl d 0 10k
.end
",
        ),
        (
            "legacy GP BJT with a PTF excess phase and an inert TD",
            "\
* the PTF delay is exact in HB; TD is VBIC's and does nothing here
vin in 0 sin(0 0.2 1meg)
r1 in b 10k
q1 c b 0 qmod
vcc c 0 dc 5
.model qmod npn (level=1 is=1e-16 bf=100 tf=1n ptf=21 td=1n)
.end
",
        ),
        (
            "non-hysteretic voltage switch inside its declared restriction",
            "\
* declared-restricted switch, inside the restriction
v1 out 0 sin(0 1 1meg)
vc ctrl 0 dc 1
s1 out mid ctrl 0 smod
r1 mid 0 1k
.model smod sw (vt=0 vh=0 ron=1 roff=1meg)
.end
",
        ),
        (
            "VDMOS whose charges are functions of its bias",
            "\
* a VDMOS card's gate, drain and body-diode charges are functions of its bias
vd d 0 dc 10
vg g 0 sin(3 0.2 1meg)
rl d x 100
m1 x g 0 0 vmod
.model vmod vdmos (vto=2.5 kp=1 rg=1 rb=10m cgs=1n cgdmax=1n cgdmin=50p cjo=100p tt=10n)
.end
",
        ),
        (
            "hysteretic voltage switch that holds one state through the period",
            "\
* a hysteretic switch whose control stays inside its band holds its state
v1 out 0 sin(0 1 1meg)
vc ctrl 0 dc 0
s1 out mid ctrl 0 smod
r1 mid 0 1k
.model smod sw (vt=0 vh=0.1 ron=1 roff=1meg)
.end
",
        ),
    ];

    for (what, deck) in cases {
        let outcome = engine().run_hb(&parse(deck), HbConfig::new(F0).with_harmonics(2));
        assert_admitted(outcome, what);
    }
}

#[test]
fn harmonic_balance_names_the_missing_residual_capability() {
    let cases = [
        (
            "\
* a current-controlled switch needs its control-branch spectrum
iin 0 out dc 0
vctrl ctrl 0 dc 0
w1 out 0 vctrl csw
.model csw iswitch (ron=1 roff=1meg ion=1 ioff=0)
r1 out 0 1k
.end
",
            "current-controlled switches requiring exact control-branch current spectra",
        ),
        (
            "\
* a Xyce LEVEL=18 VDMOS integrates Meyer capacitances, which are not charges
vd d 0 dc 10
vg g 0 sin(3 0.2 1meg)
rl d x 100
m1 x g 0 0 vmod
.model vmod vdmos (level=18 vto=2.5)
.end
",
            "Xyce LEVEL=18 VDMOS Meyer capacitances, which are not charges",
        ),
    ];

    for (deck, expected) in cases {
        let message = hb_error(deck);
        assert!(
            message.contains("HB runtime does not yet support"),
            "the residual/Jacobian preflight must own this rejection: {message}"
        );
        assert!(
            message.contains(expected),
            "the rejection must name the missing capability '{expected}': {message}"
        );
    }
}

/// A switch that changes state within the period is refused before the
/// solve, by name, with the shooting card that solves the circuit; with or
/// without hysteresis, since harmonic balance can change an ideal switch's
/// state only at a sample.
#[test]
fn harmonic_balance_refuses_a_switch_that_changes_state_within_the_period() {
    for vh in ["0", "0.1"] {
        let deck = format!(
            "\
* a switch whose control swings through its threshold every period
v1 out 0 sin(0 1 1meg)
vc ctrl 0 sin(0 1 1meg)
s1 out mid ctrl 0 smod
r1 mid 0 1k
.model smod sw (vt=0 vh={vh} ron=1 roff=1meg)
.end
"
        );
        let error = engine()
            .run_hb(&parse(&deck), HbConfig::new(F0).with_harmonics(2))
            .expect_err("a switch that toggles is refused");
        let SimulationError::UnsupportedCapability(refusal) = &error else {
            panic!("VH={vh}: a capability refusal, not {error}");
        };
        assert_eq!(refusal.capability, "analysis.hb.switching", "VH={vh}");
        assert!(
            refusal
                .detail
                .to_ascii_lowercase()
                .contains("switch s1 turns on and off within each period"),
            "VH={vh}: {error}"
        );
        assert_eq!(
            refusal.suggestion.as_deref(),
            Some(".PSS FUND=1Meg"),
            "VH={vh}"
        );
    }
}

#[test]
fn harmonic_balance_accepts_capacitor_integral_descriptor() {
    let deck = "\
* capacitor memory is part of the periodic descriptor
iin 0 out dc 0
vctrl ctrl 0 sin(0 0.5 1meg)
c1 out 0 C={1p*(1+SDT(V(ctrl)))}
r1 out 0 1k
.end
";
    let result = engine()
        .run_hb(&parse(deck), HbConfig::new(F0).with_harmonics(2))
        .unwrap();
    assert!(
        result
            .operating_point
            .integral_spectra()
            .iter()
            .any(|row| row.name == "C:C1:sdt:0")
    );
}

#[test]
fn pss_continuation_state_follows_the_declared_period_map_capability() {
    let supported = "\
* ordinary R/L/C companion history crosses the period map
vin in 0 sin(0 1 1meg)
r1 in mid 1k
l1 mid out 1u
c1 out 0 100p
.end
";
    let config = PssConfig::new(F0)
        .with_harmonics(2)
        .with_points_per_period(16)
        .with_tstab_periods(0)
        .with_tolerance(1.0e-6);
    assert_admitted(
        engine().run_pss_with_continuation_state_abort(
            &parse(supported),
            config.clone(),
            &rspice_core::NoAbort,
        ),
        "an R/L/C deck",
    );

    let diode = "charged diode continuation\nvin in 0 sin(0 0.4 1meg)\nr1 in out 1k\nc1 out 0 100p\nd1 out 0 dmod\n.model dmod d(cjo=1p)\n.end\n";
    assert_admitted(
        engine().run_pss_with_continuation_state_abort(
            &parse(diode),
            config.clone(),
            &rspice_core::NoAbort,
        ),
        "a diode charge deck",
    );

    let cases = [
        (
            "\
* a Xyce LEVEL=2 resistor carries an accepted temperature state
vin in 0 sin(0 1 1meg)
r1 in out rmod l=1u a=1u
c1 out 0 100p
.model rmod R (LEVEL=2 RESISTIVITY=1 HEATCAPACITY=1)
.end
",
            "thermal resistor accepted temperature state",
        ),
        (
            "\
* a Xyce LEVEL=18 VDMOS integrates Meyer capacitances, which are not charges
vd d 0 dc 10
vg g 0 sin(3 0.2 1meg)
rl d x 100
m1 x g 0 0 vmod
.model vmod vdmos (level=18 vto=2.5)
.end
",
            "Xyce LEVEL=18 VDMOS Meyer capacitances, which are not charges",
        ),
    ];
    for (deck, expected) in cases {
        let message = engine()
            .run_pss_with_continuation_state_abort(
                &parse(deck),
                config.clone(),
                &rspice_core::NoAbort,
            )
            .expect_err("an uncaptured period-map state must fail before the periodic solve")
            .to_string();
        assert!(
            message.contains("PSS state evolution is unavailable"),
            "the period-map preflight must own this rejection: {message}"
        );
        assert!(
            message.contains(expected),
            "the rejection must name the uncaptured state '{expected}': {message}"
        );
    }
}

/// TD is VBIC's excess-phase delay and does nothing in a Gummel-Poon card, so
/// PSS runs such a card to the bit of the card without it. A negative PTF
/// asks for a current before its cause, and PSS refuses it by name.
#[test]
fn pss_runs_a_gummel_poon_card_whose_td_is_inert_and_refuses_a_negative_ptf() {
    let deck = |extra: &str| {
        parse(&format!(
            "GP amplifier\nvin in 0 sin(0.76 0.01 1meg)\nrb in b 1k\nq1 c b 0 qmod\n\
             rc vcc c 2k\nvcc vcc 0 dc 5\n\
             .model qmod npn (level=1 is=1e-16 bf=100 tf=1n cje=1p cjc=0.5p{extra})\n.end\n"
        ))
    };
    let config = PssConfig::new(F0)
        .with_harmonics(4)
        .with_points_per_period(32)
        .with_tstab_periods(2)
        .with_tolerance(1.0e-9);
    let plain = engine().run_pss(&deck(""), config.clone()).unwrap().result;
    let inert = engine()
        .run_pss(&deck(" td=1n"), config.clone())
        .expect("a GP card's TD is inert and PSS runs it")
        .result;
    assert_eq!(inert.time, plain.time);
    for (with_td, without) in inert.waveforms.iter().zip(&plain.waveforms) {
        assert_eq!(with_td.values, without.values);
    }
    let message = engine()
        .run_pss(&deck(" ptf=-21"), config)
        .expect_err("a negative PTF has no periodic states")
        .to_string();
    assert!(
        message.contains("PSS state evolution is unavailable")
            && message.contains("BJT 'q1', whose negative PTF"),
        "{message}"
    );
}

#[test]
fn hb_envelope_continuation_names_every_family_without_a_state_initializer() {
    let supported = "\
* Linear R/L/C and independent or controlled sources support exact projection
Vcarrier carrier 0 SIN(0 1 1meg)
Vmod mod 0 PULSE(0 1 250n 20n 20n 2u 10u)
Rcarrier carrier out 1k
Rmod mod out 2k
Cout out 0 160p
.end
";
    assert_admitted(
        engine().run_hb_envelope_continuation_state_with_abort(
            &parse(supported),
            HbConfig::new(F0).with_harmonics(2),
            &["Vmod".to_string()],
            &rspice_core::NoAbort,
        ),
        "an R/C envelope deck",
    );

    let with_inductor = supported.replace("Cout out 0 160p", "Cout out 0 160p\nLout out 0 1u");
    assert_admitted(
        engine().run_hb_envelope_continuation_state_with_abort(
            &parse(&with_inductor),
            HbConfig::new(F0).with_harmonics(2),
            &["Vmod".to_string()],
            &rspice_core::NoAbort,
        ),
        "a linear R/L/C envelope deck",
    );
    let with_diode = supported.replace(
        "Cout out 0 160p",
        "Cout out 0 160p\nDout out 0 DM\n.model DM D",
    );
    assert_admitted(
        engine().run_hb_envelope_continuation_state_with_abort(
            &parse(&with_diode),
            HbConfig::new(F0).with_harmonics(2),
            &["Vmod".to_string()],
            &rspice_core::NoAbort,
        ),
        "a diode envelope deck",
    );
    let with_mos = supported.replace(
        "Cout out 0 160p",
        "Cout out 0 160p\nMout out carrier 0 0 MM\n.model MM NMOS",
    );
    assert_admitted(
        engine().run_hb_envelope_continuation_state_with_abort(
            &parse(&with_mos),
            HbConfig::new(F0).with_harmonics(2),
            &["Vmod".to_string()],
            &rspice_core::NoAbort,
        ),
        "a classic MOS envelope deck",
    );
    let with_switch = supported.replace(
        "Cout out 0 160p",
        "Cout out 0 160p\nSout out 0 carrier 0 SM\n.model SM SW(VT=0 VH=0.1 RON=1 ROFF=1meg)",
    );
    let message = engine()
        .run_hb_envelope_continuation_state_with_abort(
            &parse(&with_switch),
            HbConfig::new(F0).with_harmonics(2),
            &["Vmod".to_string()],
            &rspice_core::NoAbort,
        )
        .unwrap_err()
        .to_string();
    assert!(
        message.contains("HB Envelope continuation is unavailable"),
        "the envelope preflight must own this rejection: {message}"
    );
    assert!(
        message.contains("voltage-controlled switches"),
        "the rejection must name the family outside the subset: {message}"
    );
}

#[test]
fn pole_zero_follows_the_declared_dynamic_state_descriptor_capability() {
    let supported = "\
* an R/C ladder exports every dynamic state as an explicit descriptor state
vin in 0 ac 1
r1 in out 1k
c1 out 0 100p
r2 out 0 10k
.end
";
    let netlist = parse(supported);
    let circuit = engine().build_circuit(&netlist).expect("circuit builds");
    let input = circuit.get_node_by_name("in").expect("input node");
    let output = circuit.get_node_by_name("out").expect("output node");
    assert_admitted(engine().run_pz(&netlist, input, output), "an R/C ladder");

    let with_line = "\
* a delay line's descriptor is irrational
vin in 0 ac 1
r1 in a 50
t1 a 0 out 0 z0=50 td=1n
r2 out 0 50
.end
";
    let netlist = parse(with_line);
    let circuit = engine()
        .build_circuit(&netlist)
        .expect("line circuit builds");
    let input = circuit.get_node_by_name("in").expect("input node");
    let output = circuit.get_node_by_name("out").expect("output node");
    let message = engine()
        .run_pz(&netlist, input, output)
        .expect_err("a transmission line has no finite explicit descriptor state")
        .to_string();
    assert!(
        message.contains("Pole-zero analysis does not yet support"),
        "the dynamic-state preflight must own this rejection: {message}"
    );
    assert!(
        message.contains("irrational") && message.contains("transmission line 'T1'"),
        "the rejection must name the missing dynamic-state capability: {message}"
    );
}

#[test]
fn pnoise_follows_the_declared_noise_source_capability() {
    let stationary = "\
* thermal noise alone is a declared-complete periodic noise source
r1 out 0 1k
.end
";
    assert_admitted(
        engine().run_pnoise(&parse(stationary), F0, &[1.0e4], "out", None, None, 0),
        "a thermal-noise-only deck",
    );

    let colored = "\
* an authored flicker coefficient modulates with the periodic current
r1 out 0 1k noisy=1
.model rmod r (kf=1e-15 af=1 ef=1)
r2 out 0 rmod 1k
.end
";
    let message = engine()
        .run_pnoise(&parse(colored), F0, &[1.0e4], "out", None, None, 0)
        .expect_err("a modulated flicker source needs cyclostationary folding")
        .to_string();
    assert!(
        message.contains("cyclostationary colored-noise folding"),
        "the noise-source preflight must own this rejection: {message}"
    );
    assert!(
        message.contains("flicker noise"),
        "the rejection must name the mechanism it cannot fold: {message}"
    );
}
