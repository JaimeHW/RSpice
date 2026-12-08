//! The PRBS and multi-tone sources placed on a schematic, netlisted, parsed
//! and run by the engine: the line the netlister writes is one the engine
//! reads, and the waveform the run plays is the one the card states.

use std::collections::HashMap;

use rspice_core::engine::Engine;
use rspice_core::netlist::{Netlist, Prbs, PrbsJitter, PrbsTiming, prbs_standard_taps};
use rspice_design::hierarchy::HierarchySource;
use rspice_design::library::LibraryCatalog;
use rspice_design::schematic::component::Component;
use rspice_design::schematic::component_type::ComponentType;
use rspice_design::schematic::net_label::NetLabel;
use rspice_design::schematic::owned::Schematic;
use rspice_design_model::Point;

use super::{NetlistSourceData, generate_netlist_hierarchical};

/// A source driving `out` into a 1 kOhm load, netlisted through the workspace
/// hierarchy. Returns the deck's text.
fn netlisted(kind: ComponentType, name: &str, value: &str, params: &str) -> String {
    let mut schematic = Schematic::default();
    let mut source = Component::new(1, kind, Point::new(0, 0)).with_name_value(name, value);
    source.params = params.to_owned();
    let load = Component::new(2, ComponentType::Resistor, Point::new(400, 0))
        .with_name_value("RLOAD", "1k");
    let document = schematic.document_mut_for_test();
    let mut label = 100;
    for component in [source, load] {
        for ((_, point), net) in component.terminal_positions().into_iter().zip(["out", "0"]) {
            label += 1;
            document.net_labels.push(NetLabel::new(label, point, net));
        }
        document.components.push(component);
    }
    let libraries = LibraryCatalog::default();
    let mut buffers = HashMap::new();
    buffers.insert("user/top/schematic".to_owned(), schematic.clone());
    let hierarchy = HierarchySource::from_workspace(&libraries, &buffers);
    let generated =
        generate_netlist_hierarchical(&schematic, &[], &hierarchy, &NetlistSourceData::fixture());
    assert!(generated.errors.is_empty(), "{:?}", generated.errors);
    generated.netlist
}

/// The deck's line for `name`.
fn line_of<'a>(deck: &'a str, name: &str) -> &'a str {
    deck.lines()
        .find(|line| {
            line.split_whitespace()
                .next()
                .is_some_and(|word| word.eq_ignore_ascii_case(name))
        })
        .unwrap_or_else(|| panic!("no line for {name}:\n{deck}"))
}

/// `(time, v(out))` of a transient run of `deck` to `stop`.
fn run(deck: &str, stop: f64, step: f64) -> Vec<(f64, f64)> {
    let netlist = Netlist::parse(deck).unwrap_or_else(|error| panic!("{error}\n{deck}"));
    let tran = Engine::default()
        .run_tran(&netlist, stop, step)
        .expect("transient solves");
    let out = tran.try_voltage_waveform_named("out").expect("out");
    tran.time.iter().copied().zip(out.iter().copied()).collect()
}

/// A 7-stage register at 100 Mbit/s from seed 1, with the standard taps the
/// netlister writes for its length: the run's first 16 bits are the engine's
/// own sequence for that register, read mid-bit.
#[test]
fn a_placed_prbs_source_netlists_an_lfsr_line_whose_run_plays_the_engines_sequence() {
    let deck = netlisted(
        ComponentType::VoltageSourcePrbs,
        "VPRBS",
        "0",
        "vhigh=1 td=0 tr=1n tf=1n rate=100Meg seed=1 length=7",
    );
    let taps = prbs_standard_taps(7).expect("a 7-stage register has standard taps");
    let listed = taps
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    assert_eq!(
        line_of(&deck, "VPRBS"),
        format!("VPRBS out 0 LFSR(0 1 0 1n 1n 100Meg 1 [{listed}])")
    );

    let bit_period = 10e-9;
    let expected = Prbs::new(
        [0.0, 1.0],
        PrbsTiming {
            delay: 0.0,
            bit_period,
            rise: 1e-9,
            fall: 1e-9,
        },
        taps,
        1,
        PrbsJitter::default(),
    )
    .expect("the register is valid")
    .first_bits(16);
    let samples = run(&deck, 16.0 * bit_period, 0.1e-9);
    let played: Vec<bool> = (0..16)
        .map(|bit| {
            let (from, to) = (
                (bit as f64 + 0.3) * bit_period,
                (bit as f64 + 0.7) * bit_period,
            );
            let held: Vec<f64> = samples
                .iter()
                .filter(|(time, _)| (from..=to).contains(time))
                .map(|&(_, value)| value)
                .collect();
            assert!(!held.is_empty(), "no time point inside bit {bit}");
            let high = held.iter().all(|value| (value - 1.0).abs() < 1e-9);
            let low = held.iter().all(|value| value.abs() < 1e-9);
            assert!(high || low, "bit {bit} does not hold a level: {held:?}");
            high
        })
        .collect();
    assert_eq!(played, expected);
}

/// A base sine and two added tones, one of them shifted 90 degrees: the line
/// carries one TONE per added tone, and the run is the closed-form sum at
/// every time point the solver took.
#[test]
fn a_placed_multi_tone_source_netlists_sin_tone_tone_and_its_run_is_the_closed_form_sum() {
    let deck = netlisted(
        ComponentType::VoltageSourceMultiTone,
        "VTONES",
        "0.1",
        "va=1 freq=1Meg td=0 theta=0 phase=0 tones=\"500m 2Meg 0; 250m 3Meg 90\"",
    );
    assert_eq!(
        line_of(&deck, "VTONES"),
        "VTONES out 0 SIN(0.1 1 1Meg 0 0 0) TONE(500m 2Meg 0) TONE(250m 3Meg 90)"
    );

    // An absent or empty field is a sine with no added tones, and a braced
    // value is one value whatever it holds.
    for params in ["va=1 freq=1Meg", "va=1 freq=1Meg tones=\"\""] {
        let deck = netlisted(ComponentType::VoltageSourceMultiTone, "VONE", "0", params);
        let line = line_of(&deck, "VONE");
        assert!(
            line.starts_with("VONE out 0 SIN(") && !line.contains("TONE"),
            "{params}: {line}"
        );
    }
    let deck_braced = netlisted(
        ComponentType::VoltageSourceMultiTone,
        "VBRACED",
        "0",
        "va=1 freq=1Meg tones=\"{0.5 * 1} 2Meg; 250m 3Meg 90\"",
    );
    let line = line_of(&deck_braced, "VBRACED");
    assert_eq!(line.matches("TONE(").count(), 2, "{line}");
    assert!(line.contains("TONE({0.5 * 1} 2Meg)"), "{line}");

    let tones = [(1.0, 1e6, 0.0), (0.5, 2e6, 0.0), (0.25, 3e6, 90.0_f64)];
    let samples = run(&deck, 2e-6, 5e-9);
    assert!(samples.len() > 100, "{} time points", samples.len());
    for (time, value) in samples {
        let closed_form = 0.1
            + tones
                .iter()
                .map(|&(amplitude, frequency, phase)| {
                    amplitude
                        * (std::f64::consts::TAU * frequency * time + phase.to_radians()).sin()
                })
                .sum::<f64>();
        assert!(
            (value - closed_form).abs() < 1e-9,
            "at {time:e} s the run is {value} and the sum {closed_form}"
        );
    }
}
