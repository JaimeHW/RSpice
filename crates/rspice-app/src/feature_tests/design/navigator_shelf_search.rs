//! The shelf's search drawn through a whole application: which parts a query lists, and in
//! what order.

use crate::workbench::RSpiceApp;
use rspice_app_design::workbench::design::navigator::shelf::*;
use rspice_app_state::workbench::app_state::parts_index::{PartQuery, SearchTerms};

fn hits(app: &RSpiceApp, raw: &str) -> Vec<ShelfHit> {
    let cells = cell_candidates(&app.state.model);
    shelf_hits(&app.state.model, raw, &cells)
}

/// The queries a reader types for the parts they mean, each with the rows
/// the first answer may be.
const TOP_HITS: &[(&str, &[&str])] = &[
    ("resistor", &["Resistor"]),
    ("res", &["Resistor"]),
    ("r", &["Resistor"]),
    ("cap", &["Capacitor"]),
    ("coil", &["Inductor"]),
    ("op amp", &["Op-Amp"]),
    ("opamp", &["Op-Amp"]),
    ("OpAmp", &["Op-Amp"]),
    ("amplifier", &["Ideal Op-Amp", "Op-Amp"]),
    ("ideal op amp", &["Ideal Op-Amp"]),
    ("mosfet", &["NMOS", "PMOS"]),
    ("nfet", &["NMOS"]),
    ("pfet", &["PMOS"]),
    ("transistor", &["NMOS", "PMOS", "NPN BJT", "PNP BJT"]),
    ("bjt", &["NPN BJT", "PNP BJT"]),
    ("pnp", &["PNP BJT"]),
    ("jfet", &["N-JFET", "P-JFET"]),
    ("gnd", &["Ground"]),
    ("0", &["Ground"]),
    ("laplace", &["VCVS (E)"]),
    ("transfer function", &["VCVS (E)"]),
    ("schmitt", &["Schmitt Inverter", "Schmitt Buffer"]),
    ("74hc14", &["Schmitt Inverter"]),
    (
        "hysteresis",
        &["Schmitt Inverter", "Schmitt Buffer", "Comparator"],
    ),
    ("comparator", &["Comparator"]),
    ("lm393", &["Comparator"]),
    ("ota", &["OTA"]),
    ("lm13700", &["OTA"]),
    ("555", &["555 Timer"]),
    ("timer", &["555 Timer"]),
    ("ne555", &["555 Timer"]),
    ("nand", &["NAND Gate"]),
    ("inverter", &["Inverter"]),
    ("pfd", &["Phase Detector"]),
    ("prescaler", &["Counter"]),
    ("bsource", &["Behavioral Source"]),
    ("expression", &["Behavioral Source"]),
    ("pot", &["Potentiometer"]),
    ("ntc", &["Thermistor"]),
    ("resettable fuse", &["Thermistor"]),
    ("voltage regulator", &["Linear Regulator"]),
    ("ldo", &["Linear Regulator"]),
    ("adjustable zener", &["Shunt Regulator"]),
    ("gate driver", &["Half-Bridge Gate Driver"]),
    ("vacuum tube", &["Triode", "Pentode"]),
    ("triode", &["Triode"]),
    ("beam tetrode", &["Pentode"]),
    ("coupler", &["Directional Coupler"]),
    ("rat race", &["Directional Coupler"]),
    ("vcvs", &["VCVS (E)"]),
    ("switch", &["V-Switch (S)"]),
    ("s/h", &["Sample & Hold"]),
    ("microstrip", &["Microstrip Line"]),
    ("flip flop", &["D Flip-Flop"]),
    ("and gate", &["AND Gate"]),
    ("adc", &["Analog-to-Digital Converter"]),
    ("sine", &["Sinusoidal Voltage Source"]),
    ("transmission line", &["Transmission Line"]),
    ("pin", &["Port"]),
    ("led", &["LED"]),
    ("light emitting diode", &["LED"]),
    ("zener", &["Zener Diode"]),
    ("schottky", &["Schottky Diode"]),
    ("diode", &["Diode"]),
    ("ideal diode", &["Ideal Diode"]),
    ("battery", &["Battery"]),
    ("earth", &["Earth Ground"]),
    ("chassis", &["Chassis Ground"]),
    ("electrolytic", &["Polarized Capacitor"]),
    ("polarized capacitor", &["Polarized Capacitor"]),
    ("vdd", &["VDD"]),
    ("vcc", &["VCC"]),
    ("vss", &["VSS"]),
    ("vee", &["VEE"]),
    ("3v3", &["3V3"]),
    ("3.3v", &["3V3"]),
    ("5v", &["5V"]),
    ("12v", &["12V"]),
    ("rail", &["VDD", "VCC", "3V3", "5V", "12V", "VSS", "VEE"]),
    ("mesfet transistor", &["N-MESFET", "P-MESFET"]),
    ("soi transistor", &["NMOS SOI", "PMOS SOI"]),
];

#[test]
fn every_query_puts_the_part_it_names_first() {
    assert!(TOP_HITS.len() >= 30);
    let app = RSpiceApp::test_instance();
    let failures = TOP_HITS
        .iter()
        .filter_map(|(query, expected)| {
            let found = hits(&app, query);
            let top = top_hit(&found).map(|hit| hit.label.as_str());
            (!top.is_some_and(|top| expected.contains(&top)))
                .then(|| format!("  {query:?} -> {top:?}, expected one of {expected:?}"))
        })
        .collect::<Vec<_>>();
    assert!(
        failures.is_empty(),
        "queries whose first answer is wrong:\n{}",
        failures.join("\n")
    );
}

#[test]
fn a_word_matches_from_its_start_and_never_from_inside() {
    let app = RSpiceApp::test_instance();
    for hit in hits(&app, "led") {
        let label = hit.label.to_lowercase();
        assert!(
            !label.contains("coupled") && !label.contains("controlled"),
            "`led` reached {:?} from inside a word",
            hit.label
        );
    }
    let led = PartQuery::new("led");
    let words = |label| SearchTerms {
        label,
        keywords: &[],
        part_numbers: &[],
    };
    assert!(led.rank(&words("Voltage-Controlled Switch")).is_none());
    assert!(led.rank(&words("LED")).is_some());
}

#[test]
fn a_query_nothing_answers_lists_nothing() {
    let app = RSpiceApp::test_instance();
    assert!(!hits(&app, "resistor").is_empty());
    assert!(hits(&app, "no-such-component-or-cell").is_empty());
}

/// A variant row is answered once, not again under its base type.
#[test]
fn a_variant_row_is_listed_once() {
    let app = RSpiceApp::test_instance();
    let labels = hits(&app, "led")
        .into_iter()
        .filter(|hit| hit.label.starts_with("LED"))
        .map(|hit| hit.label)
        .collect::<Vec<_>>();
    assert_eq!(labels, ["LED"]);
}
