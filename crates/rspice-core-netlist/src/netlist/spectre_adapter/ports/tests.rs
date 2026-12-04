use std::path::Path;

use super::super::adapt_spectre_model_library;
use crate::netlist::lexer::parse_spice_value_complete;

/// The deck's statements as the adapter lowers them, one line for each.
fn lowered(deck: &str) -> Vec<String> {
    adapt_spectre_model_library(
        Path::new("ports.scs"),
        &format!("simulator lang=spectre\n{deck}\n"),
    )
    .unwrap_or_else(|error| panic!("{deck}: {error}"))
    .lines()
    .skip(1)
    .map(|line| line.trim().to_owned())
    .collect()
}

fn refusal(deck: &str) -> String {
    adapt_spectre_model_library(
        Path::new("ports.scs"),
        &format!("simulator lang=spectre\n{deck}\n"),
    )
    .err()
    .unwrap_or_else(|| panic!("{deck} must be refused"))
    .to_string()
}

/// Assert that each statement of `deck` lowers to the card beside it.
fn assert_cards(deck: &[(&str, &str)]) {
    let statements = deck
        .iter()
        .map(|(statement, _)| *statement)
        .collect::<Vec<_>>()
        .join("\n");
    let lines = lowered(&statements);
    for ((statement, card), line) in deck.iter().zip(&lines) {
        if !card.is_empty() {
            assert_eq!(line, card, "{statement}");
        }
    }
}

/// An `sp` that reads every port by its `num=`, so the ports carry numbers.
const SP: &str = "sp1 sp start=1e6 stop=1e9 dec=10";

#[test]
fn a_port_is_a_source_of_twice_its_levels_behind_its_reference_resistance() {
    // Unsaid, a port is 50 Ohm and silent.
    assert_cards(&[
        (
            "P1 (in 0) port num=1",
            "PP1 in 0 PORT=1 Z0=50 NOISETEMP=290 DC 0",
        ),
        ("R1 (in 0) resistor r=50", ""),
        (SP, ".SP DEC 10 1e6 1e9"),
    ]);
    // Each level is what the port puts across a matched load.
    assert_cards(&[
        (
            "P1 (in 0) port r=75 ro=75 num=1 dc=0.5 mag=1 phase=30",
            "PP1 in 0 PORT=1 Z0=75 NOISETEMP=290 DC 1 AC 2 30",
        ),
        (SP, ".SP DEC 10 1e6 1e9"),
    ]);
    assert_cards(&[
        (
            "P1 (in 0) port num=1 type=sine sinedc=0.1 ampl=0.25 freq=1e9 delay=1n damp=0 \
             sinephase=90",
            "PP1 in 0 PORT=1 Z0=50 NOISETEMP=290 SIN(0.2 0.5 1e9 1n 0 90)",
        ),
        (SP, ""),
    ]);
    assert_cards(&[
        (
            "P1 (in 0) port num=1 type=pulse val0=0 val1=1 rise=1n fall=1n width=5n period=10n",
            "PP1 in 0 PORT=1 Z0=50 NOISETEMP=290 PULSE(0 2 0 1n 1n 5n 10n)",
        ),
        (SP, ""),
    ]);
    // A level given as a parameter is doubled as an expression.
    assert_cards(&[
        ("parameters lev=0.3", ""),
        (
            "P1 (in 0) port num=1 dc=lev",
            "PP1 in 0 PORT=1 Z0=50 NOISETEMP=290 DC {2*(lev)}",
        ),
        (SP, ""),
    ]);
    // Without an S-parameter analysis the number means nothing.
    assert_cards(&[
        (
            "P1 (in 0) port num=3 dc=1",
            "PP1 in 0 Z0=50 NOISETEMP=290 DC 2",
        ),
        ("tran1 tran stop=1u", ""),
    ]);
    // ro= equal to r= is the one resistance, and noisetemp= in degrees
    // Celsius is the noise temperature in kelvin.
    assert_cards(&[
        (
            "P1 (in 0) port num=1 r=50 ro=50 isnoisy=yes noisetemp=290 x=0 m=1",
            "PP1 in 0 PORT=1 Z0=50 NOISETEMP=563.15 DC 0",
        ),
        (SP, ""),
    ]);
}

#[test]
fn a_port_drives_the_power_its_dbm_names_into_a_matched_load() {
    for (r, dbm) in [(50.0, 0.0), (50.0, -10.0), (75.0, 7.0)] {
        let lines = lowered(&format!(
            "P1 (in 0) port num=1 r={r} ro={r} type=sine dbm={dbm} freq=1e9\n{SP}"
        ));
        let amplitude = lines[0]
            .split_once("SIN(")
            .and_then(|(_, waveform)| waveform.split_whitespace().nth(1))
            .unwrap_or_else(|| panic!("{}", lines[0]));
        let amplitude = parse_spice_value_complete(amplitude).expect("a number");
        // A matched load takes v²/(2r) from the level v across it, and the
        // source behind the resistance is twice that level.
        let level = (2.0 * r * 1e-3 * 10f64.powf(dbm / 10.0)).sqrt();
        let relative = (amplitude - 2.0 * level).abs() / (2.0 * level);
        assert!(relative < 1e-12, "r={r} dbm={dbm}: {}", lines[0]);
    }
}

#[test]
fn a_port_carries_its_periodic_drive_doubled() {
    assert_cards(&[
        (
            "P1 (in 0) port num=1 pacmag=0.5",
            "PP1 in 0 Z0=50 NOISETEMP=290 DC 0",
        ),
        ("R1 (in 0) resistor r=50", ""),
        ("pss1 pss fund=1e9", ".PSS FUND=1e9"),
        (
            "pac1 pac start=1e3 stop=1e6 dec=5",
            ".PAC DEC 5 1e3 1e6 INPUT=PP1 PACMAG=1 MAXSIDEBAND=7 FROM=PSS",
        ),
    ]);
}

#[test]
fn a_port_makes_its_noise_at_its_noise_temperature() {
    // 290 K unsaid; noiseless for isnoisy=no or at absolute zero or below.
    for (port, temperature) in [
        ("P1 (in 0) port", "290"),
        ("P1 (in 0) port noisetemp=16.85", "290"),
        ("P1 (in 0) port isnoisy=no noisetemp=100", "0"),
        ("P1 (in 0) port noisetemp=-300", "0"),
        ("P1 (in 0) port noisetemp=tport", "{max(0,(tport)+273.15)}"),
    ] {
        let lines = lowered(&format!(
            "parameters tport=27\nV1 (a 0) vsource mag=1\nR2 (a in) resistor r=50\n\
             {port}\nR1 (in 0) resistor r=1k\nn1 (in 0) noise start=1 stop=1e6 dec=5 iprobe=V1"
        ));
        let card = lines
            .iter()
            .find(|line| line.starts_with("PP1 "))
            .unwrap_or_else(|| panic!("{port}: {lines:?}"));
        assert_eq!(
            card,
            &format!("PP1 in 0 Z0=50 NOISETEMP={temperature} DC 0"),
            "{port}"
        );
    }
    let message = refusal("P1 (in 0) port isnoisy=maybe");
    assert!(
        message.contains("gives isnoisy=maybe; Spectre reads isnoisy= as yes or no"),
        "{message}"
    );
}

#[test]
fn an_sp_computes_port_noise_for_donoise_or_an_output_probe() {
    let two_port = "P1 (in 0) port num=1\nP2 (out 0) port num=2\nR1 (in out) resistor r=100";
    for (statement, card) in [
        ("sp1 sp start=1e6 stop=1e9 dec=10", ".SP DEC 10 1e6 1e9"),
        (
            "sp1 sp start=1e6 stop=1e9 dec=10 donoise=no iprobe=P1",
            ".SP DEC 10 1e6 1e9",
        ),
        (
            "sp1 sp start=1e6 stop=1e9 dec=10 donoise=yes",
            ".SP DEC 10 1e6 1e9 DONOISE",
        ),
        (
            "sp1 sp start=1e6 stop=1e9 dec=10 oprobe=P2 iprobe=P1",
            ".SP DEC 10 1e6 1e9 DONOISE",
        ),
    ] {
        let lines = lowered(&format!("{two_port}\n{statement}"));
        assert_eq!(lines[3], card, "{statement}");
    }
    // The list's order numbers the ports, so it can put the probes at 1 and 2.
    let lines = lowered(&format!(
        "{two_port}\nsp1 sp start=1e6 stop=1e9 dec=10 ports=[P2 P1] oprobe=P1 iprobe=P2"
    ));
    assert_eq!(lines[3], ".SP DEC 10 1e6 1e9 DONOISE");
    // The port noise stays with the run's results, never in a file.
    let message = refusal(&format!(
        "{two_port}\nsp1 sp start=1e6 stop=1e9 dec=10 donoise=yes noisedata=twoport"
    ));
    assert!(
        message.contains(
            "writes port noise to its S-parameter file with noisedata=twoport; RSpice keeps the \
             port noise with the run's results, so remove noisedata="
        ),
        "{message}"
    );
}

#[test]
fn an_sp_numbers_the_ports_by_its_list_or_else_by_num() {
    // The list's order is the ports' numbering.
    assert_cards(&[
        (
            "P1 (in 0) port num=1",
            "PP1 in 0 PORT=2 Z0=50 NOISETEMP=290 DC 0",
        ),
        (
            "P2 (out 0) port num=2",
            "PP2 out 0 PORT=1 Z0=50 NOISETEMP=290 DC 0",
        ),
        ("R1 (in out) resistor r=100", ""),
        (
            "sp1 sp start=1e6 stop=1e9 dec=10 ports=[P2 P1]",
            ".SP DEC 10 1e6 1e9",
        ),
        (
            "sp2 sp start=1e3 stop=1e6 lin=10 ports=[P2 P1]",
            ".SP LIN 11 1e3 1e6",
        ),
    ]);
    // Without a list, by num=.
    assert_cards(&[
        (
            "P1 (in 0) port num=2",
            "PP1 in 0 PORT=2 Z0=50 NOISETEMP=290 DC 0",
        ),
        (
            "P2 (out 0) port num=1",
            "PP2 out 0 PORT=1 Z0=50 NOISETEMP=290 DC 0",
        ),
        ("R1 (in out) resistor r=100", ""),
        (
            "sp1 sp start=1e6 stop=1e9 dec=10 donoise=no mode=ss paramtype=s datafmt=touchstone",
            ".SP DEC 10 1e6 1e9",
        ),
    ]);
}

#[test]
fn an_iprobe_is_a_zero_volt_source_a_loop_gain_breaks_at() {
    assert_cards(&[
        ("IPRB0 (a b) iprobe", "VIPRB0 a b 0"),
        ("R1 (a 0) resistor r=1k", ""),
        ("R2 (b 0) resistor r=1k", ""),
        (
            "stb1 stb start=1 stop=1e9 dec=10 probe=IPRB0 localgnd=0",
            ".STB DEC 10 1 1e9 PROBE=VIPRB0 LOOPGAIN=TRANSMISSION",
        ),
    ]);
    // A voltage source in the loop breaks it as well.
    assert_cards(&[
        ("V1 (a b) vsource dc=0", ""),
        ("R1 (a 0) resistor r=1k", ""),
        ("R2 (b 0) resistor r=1k", ""),
        (
            "stb1 stb start=1 stop=1e9 dec=10 probe=V1",
            ".STB DEC 10 1 1e9 PROBE=VV1 LOOPGAIN=TRANSMISSION",
        ),
    ]);
    // Around a one-tone hb, the loop gain of its steady state.
    assert_cards(&[
        (
            "VRF (in 0) vsource type=sine ampl=0.1 freq=1e9 fundname=\"frf\"",
            "",
        ),
        ("IPRB0 (in a) iprobe", "VIPRB0 in a 0"),
        ("R1 (a 0) resistor r=1k", ""),
        (
            "hb1 hb funds=[\"frf\"] maxharms=[5]",
            ".HB 1e9 HARMS=5 SOURCE1=VVRF",
        ),
        (
            "hs1 hbstb start=1 stop=1e6 dec=5 probe=IPRB0",
            ".STB DEC 5 1 1e6 PROBE=VIPRB0 FROM=HB LOOPGAIN=TRANSMISSION",
        ),
    ]);
    // Around a driven pss, the loop gain of its steady state.
    assert_cards(&[
        ("VRF (in 0) vsource type=sine ampl=0.1 freq=1e6", ""),
        ("IPRB0 (in a) iprobe", "VIPRB0 in a 0"),
        ("R1 (a 0) resistor r=1k", ""),
        ("pss1 pss fund=1M", ".PSS FUND=1e6"),
        (
            "ps1 pstb start=1 stop=1e5 dec=5 probe=IPRB0",
            ".STB DEC 5 1 1e5 PROBE=VIPRB0 FROM=PSS LOOPGAIN=TRANSMISSION",
        ),
    ]);
}

#[test]
fn a_qpsp_reads_its_ports_in_its_order_at_the_swept_frequency() {
    let circuit = "VRF (in 0) vsource type=sine ampl=0.1 freq=1e9 fundname=\"frf\"\n\
                   VLO (lo 0) vsource type=sine ampl=1 freq=1.1e9 fundname=\"flo\"\n\
                   P1 (in 0) port num=1\n\
                   P2 (out 0) port num=2\n\
                   R1 (in out) resistor r=100\n\
                   R2 (lo out) resistor r=1k\n\
                   qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[3 2]";
    let lines = lowered(&format!(
        "{circuit}\nqs1 qpsp start=1e6 stop=1e8 dec=5 donoise=no ports=[P1 P2] \
         portharmsvec=[0 0 0 0]"
    ));
    assert_eq!(lines[2], "PP1 in 0 PORT=1 Z0=50 NOISETEMP=290 DC 0");
    assert_eq!(lines[6], ".QPSS 1e9 1.1e9 HARMS=(3,2) HARMSTOL=1e-3");
    assert_eq!(lines[7], ".QPSP DEC 5 1e6 1e8 PORTS=(1,2) FROM=QPSS");
    let lines = lowered(&format!(
        "{circuit}\nqs1 qpsp start=1e6 stop=1e8 dec=5 donoise=no ports=[P2 P1] \
         portharmsvec=[0 0 0 0] freqaxis=out sweeptype=absolute clockmaxharm=3"
    ));
    assert_eq!(lines[7], ".QPSP DEC 5 1e6 1e8 PORTS=(2,1) FROM=QPSS");

    // Unless donoise=no, port noise between its port 1 and port 2, or the
    // oprobe= port, its source at port 1's noise temperature; the large tone
    // is kept out to clockmaxharm=, 7 unsaid.
    let warm = circuit.replace(
        "P2 (out 0) port num=2",
        "P2 (out 0) port num=2 noisetemp=27",
    );
    let lines = lowered(&format!(
        "{warm}\nqs1 qpsp start=1e6 stop=1e8 dec=5 ports=[P1 P2] portharmsvec=[0 0 0 0]"
    ));
    assert_eq!(lines[6], ".QPSS 1e9 1.1e9 HARMS=(7,2) HARMSTOL=1e-3");
    assert_eq!(
        lines[7],
        ".QPSP DEC 5 1e6 1e8 PORTS=(1,2) DONOISE=YES NOISEIN=1 NOISEOUT=2 TREF=290 \
         TUNUSED=PORTS FROM=QPSS"
    );
    let lines = lowered(&format!(
        "{warm}\nqs1 qpsp start=1e6 stop=1e8 dec=5 donoise=no oprobe=P1 ports=[P2 P1] \
         portharmsvec=[0 0 0 0] clockmaxharm=4"
    ));
    assert_eq!(lines[6], ".QPSS 1e9 1.1e9 HARMS=(4,2) HARMSTOL=1e-3");
    assert_eq!(
        lines[7],
        ".QPSP DEC 5 1e6 1e8 PORTS=(2,1) DONOISE=YES NOISEIN=1 NOISEOUT=2 TREF=300.15 \
         TUNUSED=PORTS FROM=QPSS"
    );
    let message = refusal(&format!(
        "{}\nqs1 qpsp start=1e6 stop=1e8 dec=5 ports=[P1 P2] portharmsvec=[0 0 0 0]",
        circuit.replace("P1 (in 0) port num=1", "P1 (in 0) port num=1 isnoisy=no")
    ));
    assert!(
        message.contains(
            "reads port 'P1' as the source of its noise figure, and it is noiseless; give it a \
             noisetemp= above absolute zero, or donoise=no"
        ),
        "{message}"
    );

    for (statement, expected) in [
        (
            "qs1 qpsp start=1e6 stop=1e8 dec=5 ports=[P1 P2] portharmsvec=[0 0 0 0] iprobe=P1",
            "gives iprobe=P1; Spectre's qpsp reference names no iprobe= and reads port 1 as the \
             input of its noise figure, so remove iprobe=",
        ),
        (
            "qs1 qpsp start=1e6 stop=1e8 dec=5 ports=[P1 P2] portharmsvec=[0 0 0 0] oprobe=P1",
            "gives oprobe=P1, its port 1, which is the input of its noise figure; name another \
             of its ports",
        ),
        (
            "qs1 qpsp start=1e6 stop=1e8 dec=5 ports=[P1 P2] portharmsvec=[0 0 0 0] oprobe=R1",
            "gives oprobe=R1, which is not one of its ports",
        ),
        (
            "qs1 qpsp start=1e6 stop=1e8 dec=5 ports=[P2] portharmsvec=[0 0]",
            "computes port noise over one port, and its noise figure reads port 1 in and port 2 \
             out; give it two ports, or donoise=no",
        ),
        (
            "qs1 qpsp start=1e6 stop=1e8 dec=5 donoise=no noisedata=twoport",
            "writes port noise to its S-parameter file with noisedata=twoport",
        ),
        (
            "qs1 qpsp start=1e6 stop=1e8 dec=5 donoise=no mode=mm",
            "gives mode=mm, the mixed-mode S-parameters; RSpice reads single-ended S-parameters \
             from a Spectre qpsp",
        ),
        (
            "qs1 qpsp start=1e6 stop=1e8 dec=5 donoise=no ports=[P1 P2] portharmsvec=[1 0 0 0]",
            "reads its ports at the sidebands portharmsvec=[1 0 0 0] names; RSpice's .QPSP reads \
             every port at the swept frequency, sideband zero, so give portharmsvec= zeros",
        ),
        (
            "qs1 qpsp start=1e6 stop=1e8 dec=5 donoise=no ports=[P1 P2]",
            "gives no portharmsvec=, and Spectre's documentation does not say which sideband a \
             qpsp reads its ports at without one; RSpice's .QPSP reads every port at the swept \
             frequency, so list the ports in ports= and give portharmsvec= a zero for each tone \
             at each port",
        ),
        (
            "qs1 qpsp start=1e6 stop=1e8 dec=5 donoise=no harmsvec=[1 0]",
            "adds the sidebands harmsvec=[1 0] to its ports",
        ),
        (
            "qs1 qpsp start=1e6 stop=1e8 dec=5 donoise=no ports=[P1 P2] portharmsvec=[0 0 0 0] \
             file=\"s.s2p\"",
            "writes its S-parameters to file=\"s.s2p\"; RSpice keeps them with the run's results",
        ),
    ] {
        let message = refusal(&format!("{circuit}\n{statement}"));
        assert!(message.contains(expected), "{statement}: {message}");
    }
    let message = refusal(
        "P1 (in 0) port num=1\nR1 (in 0) resistor r=50\n\
         qs1 qpsp start=1e6 stop=1e8 dec=5 donoise=no",
    );
    assert!(
        message.contains("Spectre qpsp analysis 'qs1' follows no qpss analysis in this file"),
        "{message}"
    );
}

#[test]
fn a_psp_or_hbsp_reads_every_sideband_of_its_ports() {
    let circuit = |carrier: &str| {
        format!(
            "VLO (lo 0) vsource type=sine sinedc=0.6 ampl=0.3 freq=1e6 fundname=\"flo\"\n\
             P1 (in 0) port num=1\n\
             P2 (out 0) port num=2\n\
             R1 (in out) resistor r=100\n\
             R2 (lo out) resistor r=1k\n\
             {carrier}"
        )
    };
    let shooting = circuit("pss1 pss fund=1e6");
    let harmonic_balance = circuit("hb1 hb funds=[\"flo\"] maxharms=[8]");
    for (deck, card) in [
        (
            format!(
                "{shooting}\npsp1 psp start=1e4 stop=1e5 lin=3 donoise=no ports=[P2 P1] \
                 portharmsvec=[0 0] maxsideband=2"
            ),
            ".PSP LIN 4 1e4 1e5 PORTS=(2,1) MAXSIDEBAND=2 FROM=PSS",
        ),
        // Spectre's default bound around a pss, and psp's default sweep,
        // relative to each port's harmonic, which is the offset .PSP sweeps.
        (
            format!("{shooting}\npsp1 psp start=1e4 stop=1e5 dec=5 donoise=no portharmsvec=[1 0]"),
            ".PSP DEC 5 1e4 1e5 MAXSIDEBAND=7 FROM=PSS",
        ),
        (
            format!(
                "{shooting}\npsp1 psp start=1e4 stop=1e5 dec=5 donoise=no harmsvec=[0 1] \
                 sweeptype=unspecified"
            ),
            ".PSP DEC 5 1e4 1e5 MAXSIDEBAND=7 FROM=PSS",
        ),
        (
            format!(
                "{shooting}\npsp1 psp start=1e4 stop=1e5 dec=5 donoise=no harmsvec=[0 1] \
                 sweeptype=relative maxsideband=1 freqaxis=out"
            ),
            ".PSP DEC 5 1e4 1e5 MAXSIDEBAND=1 FROM=PSS",
        ),
        (
            format!(
                "{harmonic_balance}\nhsp1 hbsp start=1e4 stop=1e5 dec=5 donoise=no \
                 sweeptype=relative harmsvec=[1] maxsideband=3"
            ),
            ".HBSP DEC 5 1e4 1e5 MAXSIDEBAND=3 FROM=HB",
        ),
        // Spectre's maxsideband= bounds its noise alone, so the window widens
        // to hold each harmonic a deck names.
        (
            format!(
                "{shooting}\npsp1 psp start=1e4 stop=1e5 dec=5 donoise=no portharmsvec=[3 0] \
                 maxsideband=2"
            ),
            ".PSP DEC 5 1e4 1e5 MAXSIDEBAND=3 FROM=PSS",
        ),
        // One harmonic for each port: Spectre's down-converting mixer, its
        // port 1 at harmonic -9 and its port 2 at harmonic 1.
        (
            format!(
                "{shooting}\npsp1 psp start=1e4 stop=1e5 dec=5 donoise=no ports=[P1 P2] \
                 portharmsvec=[-9 1]"
            ),
            ".PSP DEC 5 1e4 1e5 PORTS=(1,2) MAXSIDEBAND=9 FROM=PSS",
        ),
        (
            format!("{shooting}\npsp1 psp start=1e4 stop=1e5 dec=5 donoise=no harmsvec=[0 -9]"),
            ".PSP DEC 5 1e4 1e5 MAXSIDEBAND=9 FROM=PSS",
        ),
        (
            format!(
                "{harmonic_balance}\nhsp1 hbsp start=1e4 stop=1e5 dec=5 donoise=no \
                 sweeptype=relative harmsvec=[0 5] maxsideband=3"
            ),
            ".HBSP DEC 5 1e4 1e5 MAXSIDEBAND=5 FROM=HB",
        ),
    ] {
        let lines = lowered(&deck);
        assert_eq!(lines[6], card, "{deck}");
    }
    // An hbsp that gives no bound reads as many sidebands as the hb keeps
    // harmonics, and the hb keeps twice as many for it.
    let lines = lowered(&format!(
        "{harmonic_balance}\nhsp1 hbsp start=1e4 stop=1e5 dec=5 donoise=no \
         portharmsvec=[0 0]"
    ));
    assert_eq!(lines[6], ".HBSP DEC 5 1e4 1e5 MAXSIDEBAND=8 FROM=HB");
    assert!(lines[5].contains("HARMS=16"), "{}", lines[5]);
    let lines = lowered(&format!(
        "{harmonic_balance}\nhsp1 hbsp start=1e4 stop=1e5 dec=5 donoise=no sweeptype=relative \
         harmsvec=[1] maxsideband=3"
    ));
    assert!(lines[5].contains("HARMS=8"), "{}", lines[5]);
    // Past the hb's own harmonics there is no sideband to read.
    let message = refusal(&format!(
        "{harmonic_balance}\nhsp1 hbsp start=1e4 stop=1e5 dec=5 donoise=no sweeptype=relative \
         harmsvec=[0 -9]"
    ));
    assert!(
        message.contains(
            "places a port at harmonic -9 with harmsvec=[0 -9], beyond the 8 harmonics the hb \
             before it keeps; give that hb maxharms=[9] or more"
        ),
        "{message}"
    );

    // Unless donoise=no, port noise from port 1 to port 2, or the oprobe=
    // port, each at the sideband of its harmonic, with the image across the
    // output's harmonic from the input's.
    for (deck, card) in [
        (
            format!("{shooting}\npsp1 psp start=1e4 stop=1e5 dec=5 portharmsvec=[0 0]"),
            ".PSP DEC 5 1e4 1e5 MAXSIDEBAND=7 DONOISE=YES NOISEIN=1 NOISEOUT=2 TREF=290 \
             TUNUSED=PORTS FROM=PSS",
        ),
        (
            format!(
                "{shooting}\npsp1 psp start=1e4 stop=1e5 dec=5 donoise=no oprobe=P1 \
                 ports=[P2 P1] portharmsvec=[0 0]"
            ),
            ".PSP DEC 5 1e4 1e5 PORTS=(2,1) MAXSIDEBAND=7 DONOISE=YES NOISEIN=1 NOISEOUT=2 \
             TREF=290 TUNUSED=PORTS FROM=PSS",
        ),
        // The down-converting mixer: its image, at sideband 11, widens the
        // window past the input's harmonic.
        (
            format!(
                "{shooting}\npsp1 psp start=1e4 stop=1e5 dec=5 donoise=yes ports=[P1 P2] \
                 portharmsvec=[-9 1]"
            ),
            ".PSP DEC 5 1e4 1e5 PORTS=(1,2) MAXSIDEBAND=11 DONOISE=YES NOISEIN=1 NOISEOUT=2 \
             NOISEINSIDEBAND=-9 NOISEOUTSIDEBAND=1 IMAGESIDEBAND=11 TREF=290 TUNUSED=PORTS \
             FROM=PSS",
        ),
        // An output at baseband has no image.
        (
            format!(
                "{harmonic_balance}\nhsp1 hbsp start=1e4 stop=1e5 dec=5 sweeptype=relative \
                 portharmsvec=[1 0]"
            ),
            ".HBSP DEC 5 1e4 1e5 MAXSIDEBAND=8 DONOISE=YES NOISEIN=1 NOISEOUT=2 \
             NOISEINSIDEBAND=1 TREF=290 TUNUSED=PORTS FROM=HB",
        ),
        // An image past the hb's harmonics is left unread.
        (
            format!(
                "{harmonic_balance}\nhsp1 hbsp start=1e4 stop=1e5 dec=5 sweeptype=relative \
                 portharmsvec=[-7 1]"
            ),
            ".HBSP DEC 5 1e4 1e5 MAXSIDEBAND=8 DONOISE=YES NOISEIN=1 NOISEOUT=2 \
             NOISEINSIDEBAND=-7 NOISEOUTSIDEBAND=1 TREF=290 TUNUSED=PORTS FROM=HB",
        ),
    ] {
        let lines = lowered(&deck);
        assert_eq!(lines[6], card, "{deck}");
    }

    for (statement, expected) in [
        (
            "psp1 psp start=1e4 stop=1e5 dec=5 harmsvec=[0 1]",
            "computes port noise, whose figure reads port 1 and port 2 at the harmonics \
             portharmsvec= gives them, and it places its ports with harmsvec=[0 1]; give \
             portharmsvec= a harmonic for each port, or donoise=no",
        ),
        (
            "psp1 psp start=1e4 stop=1e5 dec=5 portharmsvec=[0 0] iprobe=P1",
            "gives iprobe=P1; Spectre's psp reference names no iprobe= and reads port 1 as the \
             input of its noise figure, so remove iprobe=",
        ),
        (
            "psp1 psp start=1e4 stop=1e5 dec=5 ports=[P2] portharmsvec=[0]",
            "computes port noise over one port",
        ),
        (
            "psp1 psp start=1e4 stop=1e5 dec=5 portharmsvec=[0 0] noisedata=twoport",
            "writes port noise to its S-parameter file with noisedata=twoport; RSpice keeps the \
             port noise with the run's results, so remove noisedata=",
        ),
        (
            "psp1 psp start=1e4 stop=1e5 dec=5 donoise=no portharmsvec=[0 0] mode=mm",
            "gives mode=mm, the mixed-mode S-parameters",
        ),
        (
            "psp1 psp start=1e4 stop=1e5 dec=5 donoise=no",
            "gives no portharmsvec= or harmsvec=, and Spectre's psp needs one of them to relate \
             its ports to harmonics; give portharmsvec= with a harmonic for each port, or \
             harmsvec=",
        ),
        (
            "psp1 psp start=1e4 stop=1e5 dec=5 donoise=no portharmsvec=[1 0] \
             sweeptype=absolute",
            "sweeps the absolute frequency at ports it places off harmonic zero with \
             portharmsvec=[1 0]; RSpice sweeps the offset from each port's harmonic, so give \
             sweeptype=relative",
        ),
        (
            "psp1 psp start=1e4 stop=1e5 dec=5 donoise=no portharmsvec=[1 0 2]",
            "lists 3 harmonics in portharmsvec=[1 0 2] for its 2 ports; give one harmonic for \
             each port, in the order it numbers them",
        ),
        (
            "psp1 psp start=1e4 stop=1e5 dec=5 donoise=no portharmsvec=[0 0] harmsvec=[0 0]",
            "gives both portharmsvec= and harmsvec=",
        ),
    ] {
        let message = refusal(&format!("{shooting}\n{statement}"));
        assert!(message.contains(expected), "{statement}: {message}");
    }
    // Unspecified, an hbsp sweeps the absolute frequency.
    let message = refusal(&format!(
        "{harmonic_balance}\nhsp1 hbsp start=1e4 stop=1e5 dec=5 donoise=no \
         portharmsvec=[1 0]"
    ));
    assert!(
        message.contains(
            "Spectre hbsp analysis 'hsp1' sweeps the absolute frequency at ports it places off \
             harmonic zero with portharmsvec=[1 0]"
        ),
        "{message}"
    );
    // A port the report leaves out still terminates the network, and its
    // noise is read only while it is reported.
    let three_ports = shooting.replace(
        "P2 (out 0) port num=2\n",
        "P2 (out 0) port num=2\nP3 (lo 0) port num=3\n",
    );
    let message = refusal(&format!(
        "{three_ports}\npsp1 psp start=1e4 stop=1e5 dec=5 ports=[P1 P2] portharmsvec=[0 0]"
    ));
    assert!(
        message.contains(
            "computes port noise and lists 2 of the circuit's 3 ports in ports=; RSpice's .PSP \
             reads port noise with every port listed, so list every port, or give donoise=no"
        ),
        "{message}"
    );
    let lines = lowered(&format!(
        "{three_ports}\npsp1 psp start=1e4 stop=1e5 dec=5 donoise=no ports=[P1 P2] \
         portharmsvec=[0 0]"
    ));
    assert_eq!(
        lines[7],
        ".PSP DEC 5 1e4 1e5 PORTS=(1,2) MAXSIDEBAND=7 FROM=PSS"
    );
    let two_tones = "VA (a 0) vsource type=sine ampl=1 freq=1e9 fundname=\"fa\"\n\
                     VB (b 0) vsource type=sine ampl=1 freq=1.1e9 fundname=\"fb\"\n\
                     P1 (a b) port num=1\n\
                     hb1 hb funds=[\"fa\" \"fb\"]\n\
                     hsp1 hbsp start=1 stop=1e6 dec=5 donoise=no sweeptype=relative";
    let message = refusal(two_tones);
    assert!(
        message.contains(
            "follows an hb of 2 tones; RSpice's .HBSP reads around one tone, so give that hb one \
             tone, or state the tones in a qpss and read the S-parameters with a qpsp"
        ),
        "{message}"
    );
    let message = refusal(
        "P1 (in 0) port num=1\nR1 (in 0) resistor r=50\n\
         psp1 psp start=1e4 stop=1e5 dec=5 donoise=no sweeptype=relative",
    );
    assert!(
        message.contains("Spectre psp analysis 'psp1' follows no pss analysis in this file"),
        "{message}"
    );
}

#[test]
fn a_port_rspice_cannot_read_as_spectre_means_it_is_refused_by_name() {
    for (deck, expected) in [
        (
            "P1 (in out 0) port num=1",
            "Spectre port 'P1' names 3 nodes; RSpice's port has two terminals",
        ),
        (
            "subckt cell (a)\nP1 (a 0) port num=1\nends cell\nX1 (in) cell\nR1 (in 0) resistor r=1",
            "Spectre port 'P1' is declared inside subcircuit 'cell'; RSpice reads a Spectre port \
             at the top of the deck",
        ),
        (
            "P1 (in 0) port r=75",
            "Spectre port 'P1' gives r=75 and no ro=; Spectre's documentation gives ro=",
        ),
        (
            "P1 (in 0) port r=75 ro=50",
            "gives r=75 and ro=50; Spectre refers the S-parameters to r= and terminates its \
             transient, shooting and AC analyses in ro=",
        ),
        (
            "P1 (in 0) port x=10",
            "gives x=10, a reactance in its reference impedance; RSpice's port refers to a \
             resistance, so remove x=",
        ),
        (
            "P1 (in 0) port rvec=[1 50 2 75]",
            "sets its impedance harmonic by harmonic with rvec=",
        ),
        (
            "P1 (in 0) port m=2",
            "gives m=2; RSpice's port has no multiplicity",
        ),
        (
            "P1 (in 0) port pacdbm=-10",
            "gives its periodic AC drive as pacdbm=; RSpice reads that drive as a voltage, so \
             give it as pacmag=",
        ),
        (
            "P1 (in 0) port type=sine ampl=1 dbm=0 freq=1e9",
            "gives both ampl= and dbm=, which state one amplitude; give one",
        ),
        ("P1 (in 0) port phase=30", "declares phase= without mag="),
        (
            "P1 (in 0) port fundname=\"frf\" type=sine ampl=1 freq=1e9 tc1=1",
            "Spectre port statement 'P1' has unsupported parameters: tc1",
        ),
        (
            "IPRB0 (a b c) iprobe",
            "Spectre iprobe 'IPRB0' names 3 nodes; a current probe sits between two",
        ),
        (
            "IPRB0 (a b) iprobe m=2",
            "Spectre iprobe 'IPRB0' gives m=; a current probe takes no parameters",
        ),
    ] {
        let message = refusal(deck);
        assert!(message.contains(expected), "{deck}: {message}");
    }
}

#[test]
fn an_sp_or_stb_rspice_cannot_read_as_spectre_means_it_is_refused_by_name() {
    let two_port = "P1 (in 0) port num=1\nP2 (out 0) port num=2\nR1 (in out) resistor r=100\n";
    for (deck, expected) in [
        (
            "R1 (in 0) resistor r=50\nsp1 sp start=1e6 stop=1e9 dec=10".to_owned(),
            "Spectre sp analysis 'sp1' reads the ports of the circuit, and this file declares \
             none at its top; add a port component at each port",
        ),
        (
            "P1 (in 0) port\nP2 (out 0) port num=2\nR1 (in out) resistor r=100\n\
             sp1 sp start=1e6 stop=1e9 dec=10"
                .to_owned(),
            "lists no ports=, so it reads every port by its num=, and port 'P1' gives no num=; \
             give each port its number, or list the ports in ports=",
        ),
        (
            "P1 (in 0) port num=1\nP2 (out 0) port num=3\nR1 (in out) resistor r=100\n\
             sp1 sp start=1e6 stop=1e9 dec=10"
                .to_owned(),
            "reads every port by its num=, and they are num=1, num=3; RSpice numbers ports from \
             1 with none missed or repeated, so renumber them",
        ),
        (
            format!(
                "{two_port}sp1 sp start=1e6 stop=1e9 dec=10 ports=[P1 P2]\n\
                 sp2 sp start=1e6 stop=1e9 dec=10 ports=[P2 P1]"
            ),
            "Spectre sp analysis 'sp2' numbers the ports otherwise than Spectre sp analysis \
             'sp1'; RSpice numbers a deck's ports once, on its port elements, so give every sp \
             the same ports= list",
        ),
        (
            format!("{two_port}sp1 sp start=1e6 stop=1e9 dec=10 ports=[P1 P3]"),
            "lists 'P3' in ports=, which is not a port declared at the top of this file",
        ),
        (
            format!("{two_port}sp1 sp start=1e6 stop=1e9 dec=10 ports=[P1 P1]"),
            "lists port 'P1' twice in ports=; list each port once",
        ),
        (
            format!(
                "{two_port}P3 (out 0) port num=3\nsp1 sp start=1e6 stop=1e9 dec=10 donoise=yes"
            ),
            "Spectre sp analysis 'sp1' computes port noise over 3 ports; RSpice's .SP gives the \
             noise figure of a two-port, port 1 in and port 2 out, so give the sp two ports",
        ),
        (
            format!("{two_port}sp1 sp start=1e6 stop=1e9 dec=10 oprobe=P1"),
            "gives oprobe=P1, port 1, as its noise output; RSpice's .SP reads port 1 as the \
             input of the noise figure and port 2 as its output, so number P1 as port 2",
        ),
        (
            format!("{two_port}sp1 sp start=1e6 stop=1e9 dec=10 donoise=yes iprobe=R1"),
            "gives iprobe=R1, which is not one of its ports; RSpice's .SP reads the noise \
             input at a port, so name one",
        ),
        (
            format!("{two_port}sp1 sp start=1e6 stop=1e9 dec=10 mode=mm"),
            "gives mode=mm, the mixed-mode S-parameters",
        ),
        (
            format!("{two_port}sp1 sp start=1e6 stop=1e9 dec=10 paramtype=y"),
            "gives paramtype=y; RSpice reads S-parameters from a Spectre sp",
        ),
        (
            format!("{two_port}sp1 sp start=1e6 stop=1e9 dec=10 file=\"out.s2p\""),
            "writes its S-parameters to file=\"out.s2p\"",
        ),
        (
            "R1 (a 0) resistor r=1\nstb1 stb start=1 stop=1e6 dec=5".to_owned(),
            "Spectre stb analysis 'stb1' names no probe=; it breaks its loop at a probe",
        ),
        (
            "R1 (a 0) resistor r=1\nstb1 stb start=1 stop=1e6 dec=5 probe=R1".to_owned(),
            "names probe=R1, which is not an iprobe or a vsource declared in this file",
        ),
        (
            "R1 (a 0) resistor r=1\nstb1 stb start=1 stop=1e6 dec=5 probe=R1:1".to_owned(),
            "breaks its loop at the terminal probe=R1:1",
        ),
        (
            "IPRB0 (a b) iprobe\nstb1 stb start=1 stop=1e6 dec=5 diffprobe=D1".to_owned(),
            "breaks its loop at the differential probe diffprobe=D1",
        ),
        (
            "IPRB0 (a b) iprobe\nstb1 stb start=1 stop=1e6 dec=5 probe=IPRB0 localgnd=vss"
                .to_owned(),
            "refers its probe to the local ground localgnd=vss",
        ),
        (
            "IPRB0 (a b) iprobe\nhs1 hbstb start=1 stop=1e6 dec=5 probe=IPRB0".to_owned(),
            "Spectre hbstb analysis 'hs1' follows no hb analysis in this file",
        ),
        (
            "VA (a 0) vsource type=sine ampl=1 freq=1e9 fundname=\"fa\"\n\
             VB (b 0) vsource type=sine ampl=1 freq=1.1e9 fundname=\"fb\"\n\
             IPRB0 (a b) iprobe\nhb1 hb funds=[\"fa\" \"fb\"]\n\
             hs1 hbstb start=1 stop=1e6 dec=5 probe=IPRB0"
                .to_owned(),
            "follows an hb of 2 tones; RSpice reads a loop gain around the steady state of a \
             one-tone hb",
        ),
        (
            "IPRB0 (a b) iprobe\nps1 pstb start=1 stop=1e6 dec=5 probe=IPRB0".to_owned(),
            "Spectre pstb analysis 'ps1' follows no pss analysis in this file; it is solved \
             around the periodic steady state of the pss before it",
        ),
        (
            "IPRB0 (a b) iprobe\nR1 (a 0) resistor r=1k\npss1 (a 0) pss fund=1M\n\
             ps1 pstb start=1 stop=1e6 dec=5 probe=IPRB0"
                .to_owned(),
            "RSpice reads a loop gain around the steady state of a driven circuit, so drive the \
             circuit and remove the oscillator nodes from that pss",
        ),
    ] {
        let message = refusal(&deck);
        assert!(message.contains(expected), "{deck}: {message}");
    }
}

#[test]
fn a_periodic_analysis_rspice_has_no_card_for_names_what_to_write_instead() {
    for (statement, expected) in [
        (
            "env1 envlp clockname=\"frf\" stop=1u",
            "state the envelope in SPICE as .HB and .ENVELOPE FREEZE= naming the slow sources",
        ),
        (
            "pd1 pdisto funds=[\"frf\" \"flo\"]",
            "solve the tones together with a several-tone hb and read the intermodulation \
             products from its spectrum",
        ),
    ] {
        let message = refusal(&format!(
            "IPRB0 (a 0) iprobe\nR1 (a 0) resistor r=1\n{statement}"
        ));
        assert!(message.contains(expected), "{statement}: {message}");
    }
}
