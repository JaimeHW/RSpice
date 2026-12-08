use std::path::Path;

use super::super::adapt_spectre_model_library;
use crate::netlist::lexer::parse_spice_value_complete;
use crate::netlist::{AnalysisCommand, Netlist};

/// The deck's statements as the adapter lowers them, one line for each.
fn lowered(deck: &str) -> Vec<String> {
    adapt_spectre_model_library(
        Path::new("sine.scs"),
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
        Path::new("sine.scs"),
        &format!("simulator lang=spectre\n{deck}\n"),
    )
    .err()
    .unwrap_or_else(|| panic!("{deck} must be refused"))
    .to_string()
}

#[test]
fn each_tone_after_the_first_is_written_as_a_tone_group() {
    for (statement, card) in [
        (
            "V1 (in 0) vsource type=sine sinedc=0.5 ampl=0.1 freq=1e6 sinephase=90 ampl2=0.2 \
             freq2=1.01e6 sinephase2=45 delay=1u damp=1k",
            "VV1 in 0 SIN(0.5 0.1 1e6 1u 1k 90) TONE(0.2 1.01e6 45)",
        ),
        (
            "V1 (in 0) vsource type=sine ampl=1 freq=1e6 freqvec=[2e6 3e6] amplvec=[0.5 0.25] \
             phasevec=[30 60]",
            "VV1 in 0 SIN(0 1 1e6 0 0 0) TONE(0.5 2e6 30) TONE(0.25 3e6 60)",
        ),
        (
            "V1 (in 0) vsource type=sine ampl=1 freq=1e6 ampl2=0.5 freq2=2e6 freqvec=[3e6] \
             amplvec=[0.25]",
            "VV1 in 0 SIN(0 1 1e6 0 0 0) TONE(0.5 2e6 0) TONE(0.25 3e6 0)",
        ),
        // With only other tones given, the first of them is the sine.
        (
            "V1 (in 0) vsource type=sine freqvec=[1e6 2e6] amplvec=[1 2]",
            "VV1 in 0 SIN(0 1 1e6 0 0 0) TONE(2 2e6 0)",
        ),
        (
            "V1 (in 0) vsource type=sine ampl2=1 freq2=1e6",
            "VV1 in 0 SIN(0 1 1e6 0 0 0)",
        ),
        (
            "I1 (0 in) isource type=sine ampl=1m freq=1e6 ampl2=2m freq2=2e6",
            "II1 0 in SIN(0 1m 1e6 0 0 0) TONE(2m 2e6 0)",
        ),
    ] {
        let lines = lowered(statement);
        assert_eq!(lines[0], card, "{statement}");
    }
}

#[test]
fn the_lowered_card_is_the_multi_tone_source_its_spice_spelling_is() {
    let spectre = Netlist::parse_with_path(
        "simulator lang=spectre\n\
         V1 (in 0) vsource type=sine sinedc=0.5 ampl=0.1 freq=1M sinephase=90 ampl2=0.2 \
         freq2=1.01M freqvec=[1.5M] amplvec=[50m] delay=1u\n\
         R1 (in 0) resistor r=1k\n",
        Path::new("sine.scs"),
    )
    .expect("the Spectre deck lowers");
    let spice = Netlist::parse(
        "spice spelling\nVV1 in 0 SIN(0.5 0.1 1Meg 1u 0 90) TONE(0.2 1.01Meg) TONE(50m 1.5Meg)\n\
         R1 in 0 1k\n.end\n",
    )
    .expect("the SPICE deck parses");
    let source = |netlist: &Netlist| {
        let element = netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("VV1"))
            .expect("the source");
        format!("{:?}", element.kind)
    };
    assert_eq!(source(&spectre), source(&spice));
    assert!(source(&spice).contains("MultiTone"), "{}", source(&spice));
}

#[test]
fn a_port_reads_each_tone_power_as_the_level_it_drives_into_a_matched_load() {
    let lines = lowered(
        "P1 (in 0) port num=1 r=50 type=sine freq=1e9 dbm=0 freq2=1.1e9 dbm2=-10 \
         freqvec=[1.2e9 1.3e9] dbmvec=[-20 -30]\n\
         sp1 sp start=1e6 stop=1e9 dec=10",
    );
    let waveform = lines[0]
        .split_once("SIN(")
        .map(|(_, waveform)| waveform)
        .unwrap_or_else(|| panic!("{}", lines[0]));
    let mut amplitudes = vec![waveform.split_whitespace().nth(1).expect("ampl")];
    amplitudes.extend(
        waveform
            .split("TONE(")
            .skip(1)
            .map(|tone| tone.split_whitespace().next().expect("tone amplitude")),
    );
    assert_eq!(amplitudes.len(), 4, "{}", lines[0]);
    for (amplitude, dbm) in amplitudes.iter().zip([0.0, -10.0, -20.0, -30.0]) {
        let amplitude = parse_spice_value_complete(amplitude).expect("a number");
        // A matched load takes v²/(2r) from the level v across it, and the
        // source behind the resistance is twice that level.
        let level = (2.0 * 50.0 * 1e-3 * 10f64.powf(dbm / 10.0)).sqrt();
        assert!(
            (amplitude - 2.0 * level).abs() <= 1e-12 * 2.0 * level,
            "dbm={dbm}: {}",
            lines[0]
        );
    }
}

#[test]
fn a_second_tone_naming_a_fundamental_puts_its_frequency_on_the_analysis() {
    let netlist = Netlist::parse_with_path(
        "simulator lang=spectre\n\
         V1 (in 0) vsource type=sine ampl=0.1 freq=1M fundname=\"frf\" ampl2=0.1 freq2=1.1M \
         fundname2=\"flo\"\n\
         R1 (in 0) resistor r=1k\n\
         hb1 hb funds=[\"frf\" \"flo\"] maxharms=[3 3]\n",
        Path::new("sine.scs"),
    )
    .expect("the Spectre deck lowers");
    let [AnalysisCommand::Qpss(card)] = netlist.analyses.as_slice() else {
        panic!("one .QPSS card: {:?}", netlist.analyses);
    };
    assert_eq!(card.frequencies, vec![1.0e6, 1.1e6]);
}

#[test]
fn a_tone_the_spectre_sine_cannot_state_is_refused_by_name() {
    for (statement, message) in [
        (
            "V1 (in 0) vsource type=sine ampl=1 freq=1e6 ampl2=1",
            "Spectre vsource instance 'V1' requires freq2= for its selected waveform",
        ),
        (
            "V1 (in 0) vsource type=sine ampl=1 freq=1e6 freqvec=[2e6 3e6] amplvec=[1]",
            "Spectre vsource instance 'V1' lists 2 frequencies in freqvec= and 1 amplitude in \
             amplvec=; they pair by position, so give as many of each",
        ),
        (
            "V1 (in 0) vsource type=sine ampl=1 freq=1e6 freqvec=[2e6] amplvec=[1] \
             phasevec=[0 90]",
            "Spectre vsource instance 'V1' lists 1 frequency in freqvec= and 2 phases in \
             phasevec=; they pair by position, so give as many of each",
        ),
        (
            "V1 (in 0) vsource type=sine ampl=1 freq=1e6 phasevec=[90]",
            "Spectre vsource instance 'V1' requires freqvec= for its selected waveform",
        ),
        (
            "P1 (in 0) port num=1 type=sine ampl=1 freq=1e9 ampl2=1 dbm2=0 freq2=2e9",
            "gives both ampl2= and dbm2=, which state one amplitude; give one",
        ),
        (
            "VA (in 0) vsource type=sine ampl=1 freq=1M ampl2=1 freq2=2M fundname2=\"flo\"\n\
             VB (out 0) vsource type=sine ampl=1 freq=3M fundname=\"flo\"\n\
             hb1 hb funds=[\"flo\"]",
            "sources 'VA' and 'VB' declare fundamental 'flo' at freq2=2M and freq=3M; RSpice \
             reads one frequency for each fundamental, so give them the same frequency, or give \
             the frequency in fundfreqs=",
        ),
    ] {
        let error = refusal(statement);
        assert!(error.contains(message), "{statement}: {error}");
    }
}
