//! A KiCad part simulates as KiCad simulates it: its `Sim.*` fields, or
//! its reference and value, choose the device, its model and its pins.

use super::import_tests::{LIBRARY, import, placed, sheet_point, terminals};
use crate::foreign_schematic::{
    ForeignLibrary, ForeignModelFile, ForeignSymbolSource, import_foreign_schematic,
    parse_kicad_sch,
};
use crate::schematic::component_type::ComponentType;

/// A three-pin transistor and the PWR_FLAG KiCad marks driven nets with.
const MORE_SYMBOLS: &str = r##"
		(symbol "Device:Q_NPN" (pin_names (offset 0) (hide yes))
			(property "Reference" "Q" (at 5.08 1.27 0) (effects (font (size 1.27 1.27)) (justify left)))
			(symbol "Q_NPN_0_1" (circle (center 1.27 0) (radius 2.8194) (stroke (width 0.254) (type default)) (fill (type none))))
			(symbol "Q_NPN_1_1"
				(pin passive line (at 2.54 5.08 270) (length 2.54) (name "C") (number "1"))
				(pin input line (at -5.08 0 0) (length 5.715) (name "B") (number "2"))
				(pin passive line (at 2.54 -5.08 90) (length 2.54) (name "E") (number "3"))))
		(symbol "power:PWR_FLAG" (power) (pin_numbers (hide yes)) (pin_names (offset 0) (hide yes))
			(property "Value" "PWR_FLAG" (at 0 3.81 0) (effects (font (size 1.27 1.27))))
			(symbol "PWR_FLAG_0_0" (pin power_out line (at 0 0 90) (length 0) (name "~") (number "1")))
			(symbol "PWR_FLAG_0_1" (polyline (pts (xy 0 0) (xy 0 1.27) (xy -1.016 1.905) (xy 0 2.54) (xy 1.016 1.905) (xy 0 1.27)) (stroke (width 0) (type default)) (fill (type none)))))
	)"##;

fn schematic_with(items: &[String]) -> String {
    let library = LIBRARY.trim_end().strip_suffix(')').unwrap_or(LIBRARY);
    format!(
        "(kicad_sch (version 20250114) (generator \"eeschema\") (paper \"A4\")\n{library}{MORE_SYMBOLS}\n{}\n)",
        items.join("\n")
    )
}

/// A placed symbol with extra fields, each `(name, value)` hidden.
fn placed_with(
    lib_id: &str,
    reference: &str,
    value: &str,
    at: &str,
    fields: &[(&str, &str)],
) -> String {
    let base = placed(lib_id, reference, value, at);
    let extra = fields
        .iter()
        .map(|(name, value)| {
            format!(
                r#"(property "{name}" "{value}" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))"#
            )
        })
        .collect::<String>();
    format!("{}{extra})", base.strip_suffix(')').unwrap_or(&base))
}

#[test]
fn sim_fields_and_references_choose_the_device_kicad_simulates() {
    let text = schematic_with(&[
        placed("Device:R", "R1", "4k7", "50.8 50.8 0"),
        placed("Device:R", "C1", "1UF", "63.5 50.8 0"),
        placed_with(
            "Device:R",
            "V1",
            "VSIN",
            "76.2 50.8 0",
            &[
                ("Sim.Device", "V"),
                ("Sim.Type", "SIN"),
                ("Sim.Params", "dc=0 ampl=1 f=1k ac=1"),
                ("Sim.Pins", "1=+ 2=-"),
            ],
        ),
        placed_with(
            "Device:R",
            "D1",
            "1N4148",
            "88.9 50.8 0",
            &[
                ("Sim.Device", "D"),
                ("Sim.Library", "diode.mod"),
                ("Sim.Name", "1N4148"),
                ("Sim.Pins", "1=K 2=A"),
            ],
        ),
        placed_with(
            "Device:Q_NPN",
            "Q1",
            "NPN",
            "101.6 50.8 0",
            &[
                ("Sim.Device", "NPN"),
                ("Sim.Type", "GUMMELPOON"),
                ("Sim.Params", "bf=200"),
                ("Sim.Pins", "1=C 2=B 3=E"),
            ],
        ),
    ]);
    let imported = import(&text);
    let part = |name: &str| {
        imported
            .document
            .components
            .iter()
            .find(|component| component.name == name)
            .unwrap_or_else(|| panic!("no part {name}: {:?}", imported.document.components))
    };
    assert_eq!(part("R1").kind, ComponentType::Resistor);
    assert_eq!(part("R1").value, "4.7k");
    assert_eq!(part("C1").kind, ComponentType::Capacitor);
    assert_eq!(part("C1").value, "1U");
    assert_eq!(part("V1").kind, ComponentType::VoltageSourceSin);
    // RSpice keeps a sine's offset as its value and the rest as fields.
    assert_eq!(part("V1").value, "0");
    for field in ["va=1", "freq=1k", "ac=1"] {
        assert!(part("V1").params.contains(field), "{}", part("V1").params);
    }
    assert_eq!(part("D1").kind, ComponentType::Diode);
    assert_eq!(part("D1").value, "1N4148");
    assert_eq!(part("Q1").kind, ComponentType::NpnBjt);
    assert_eq!(part("Q1").value, "Q1_model");
    // Each terminal stands on the symbol pin `Sim.Pins` makes it: the
    // diode's anode is pin 2, below its origin.
    let terminals = terminals(&imported);
    let at = |part: &str, terminal: &str| terminals[&(part.to_owned(), terminal.to_owned())].1;
    assert_eq!(at("D1", "A"), sheet_point(88.9, 54.61));
    assert_eq!(at("D1", "K"), sheet_point(88.9, 46.99));
    assert_eq!(at("Q1", "C"), sheet_point(104.14, 45.72));
    assert_eq!(at("Q1", "B"), sheet_point(96.52, 50.8));
    assert_eq!(at("Q1", "E"), sheet_point(104.14, 55.88));
    // The library is read as a card would include it, with no note; the
    // built-in model comes as its own card.
    assert!(
        imported
            .directives
            .iter()
            .any(|directive| directive.text == ".include \"diode.mod\"" && directive.note.is_none()),
        "{:?}",
        imported.directives
    );
    assert!(
        imported
            .model_cards
            .iter()
            .any(|card| card.contains(".model Q1_model NPN(bf=200)")),
        "{:?}",
        imported.model_cards
    );
}

/// KiCad's fields write `M` for mega and may put a multiplier in the place of
/// the point; each number is written so that every SPICE reads that one. A
/// part with the `Spice_` fields of a KiCad before version 7 states the text
/// of its card, where `M` is milli.
#[test]
fn a_number_is_read_in_the_notation_of_the_field_that_holds_it() {
    let passive = |reference: &str, value: &str, x: &str| placed("Device:R", reference, value, x);
    let older = |reference: &str, value: &str, model: &str, x: &str| {
        let fields = [("Spice_Primitive", &reference[..1]), ("Spice_Model", model)];
        placed_with("Device:R", reference, value, x, &fields)
    };
    let imported = import(&schematic_with(&[
        passive("R1", "1M", "50.8 50.8 0"),
        passive("R2", "4M7", "63.5 50.8 0"),
        passive("R3", "4R7", "76.2 50.8 0"),
        passive("R4", "{2*rload}", "88.9 50.8 0"),
        placed_with(
            "Device:R",
            "V1",
            "VSIN",
            "101.6 50.8 0",
            &[
                ("Sim.Device", "V"),
                ("Sim.Type", "SIN"),
                ("Sim.Params", "dc=0 ampl=4k7 f=1MHz td=10us"),
            ],
        ),
        older("R5", "1M", "", "114.3 50.8 0"),
        older("V2", "supply", "dc 5", "127 50.8 0"),
    ]));
    let part = |name: &str| {
        let parts = &imported.document.components;
        let part = parts.iter().find(|component| component.name == name);
        part.unwrap_or_else(|| panic!("no part {name}: {parts:?}"))
    };
    for (name, value) in [
        ("R1", "1Meg"),
        ("R2", "4.7Meg"),
        ("R3", "4.7"),
        ("R4", "{2*rload}"),
        ("R5", "1m"),
        ("V2", "5"),
    ] {
        assert_eq!(part(name).value, value, "{name}");
    }
    // The ordinary KiCad value is mega. The older Spice_Primitive
    // field uses the deck's milli suffix, now displayed unambiguously.
    for (name, expected) in [("R1", 1e6), ("R5", 1e-3)] {
        let value =
            rspice_core_netlist::netlist::lexer::parse_spice_value_complete(&part(name).value);
        assert_eq!(value.unwrap(), expected, "{name}");
    }
    for field in ["va=4.7k", "freq=1Meg", "td=10u"] {
        assert!(part("V1").params.contains(field), "{}", part("V1").params);
    }
}

/// An older KiCad schematic states a source's waveform in its Value field
/// alone. KiCad's netlist writes it after `DC` (`DC SINE(0 1.5 1k 0 0 0 0)`),
/// where ngspice reads a sine: the import is that sine, not an expression.
#[test]
fn a_waveform_in_a_source_s_value_is_the_waveform_kicad_simulates() {
    let text = schematic_with(&[placed_with(
        "Device:R",
        "V1",
        "SINE(0 1.5 1k 0 0 0 0)",
        "50.8 50.8 0",
        &[("Sim.Pins", "1=1 2=2")],
    )]);
    let imported = import(&text);
    let source = imported
        .document
        .components
        .iter()
        .find(|component| component.name == "V1")
        .expect("V1");
    assert_eq!(source.kind, ComponentType::VoltageSourceSin);
    assert_eq!(source.value, "SIN(0 1.5 1k 0 0 0 0)");
}

#[test]
fn a_pwr_flag_joins_nothing_and_a_ground_draws_kicad_s_symbol() {
    let text = schematic_with(&[
        placed("Device:R", "R1", "1k", "50.8 50.8 0"),
        placed("power:VCC", "#PWR01", "VCC", "50.8 46.99 0"),
        placed("power:GND", "#PWR02", "GND", "50.8 54.61 0"),
        placed("power:PWR_FLAG", "#FLG01", "PWR_FLAG", "50.8 46.99 0"),
        placed("power:PWR_FLAG", "#FLG02", "PWR_FLAG", "50.8 54.61 0"),
    ]);
    let imported = import(&text);
    let terminals = terminals(&imported);
    let net = |terminal: &str| terminals[&("R1".to_owned(), terminal.to_owned())].0.clone();
    assert_eq!(net("+"), "VCC");
    assert_eq!(net("-"), "0");
    // The flags are drawn, as KiCad draws them, and are no part.
    assert!(!imported.document.documentation_shapes.is_empty());
    assert!(
        imported
            .document
            .design_notes
            .iter()
            .filter(|note| note.text == "PWR_FLAG")
            .count()
            == 2
    );
    let ground = imported
        .document
        .components
        .iter()
        .find(|component| component.kind == ComponentType::Ground)
        .expect("a ground");
    assert!(ground.source_symbol().is_some());
}

/// A library that finds one subcircuit, its ports written out of the
/// symbol's pin order.
struct OneSubcircuit;

impl ForeignLibrary for OneSubcircuit {
    fn symbol(&self, _name: &str) -> Option<ForeignSymbolSource> {
        None
    }
    fn model_file(&self, _name: &str) -> Option<ForeignModelFile> {
        None
    }
    fn model_card(&self, _name: &str) -> Option<String> {
        None
    }
    fn subcircuit_ports(&self, file: &str, name: &str) -> Option<Vec<String>> {
        (file == "amp.lib" && name == "AMP").then(|| vec!["out".to_owned(), "in".to_owned()])
    }
}

#[test]
fn a_subcircuit_s_pins_follow_its_subckt_line() {
    let text = schematic_with(&[placed_with(
        "Device:R",
        "U1",
        "AMP",
        "50.8 50.8 0",
        &[
            ("Sim.Library", "amp.lib"),
            ("Sim.Name", "AMP"),
            ("Sim.Pins", "1=in 2=out"),
        ],
    )]);
    let drawing = parse_kicad_sch(&text).expect("the schematic reads");
    let imported = import_foreign_schematic(&drawing, "imported", &OneSubcircuit);
    let [cell] = imported.cells.as_slice() else {
        panic!("one cell, not {:?}", imported.cells);
    };
    assert_eq!(cell.model.as_deref(), Some("AMP"));
    // The first port is the one at pin 2, below the origin.
    let first = &cell.ports[0].name;
    let terminals = terminals(&imported);
    assert_eq!(
        terminals[&("U1".to_owned(), first.clone())].1,
        sheet_point(50.8, 54.61),
        "{terminals:?}"
    );
    // KiCad letters the part's Value, here the subcircuit's own name, and so
    // does the import.
    let part = imported
        .document
        .components
        .iter()
        .find(|component| component.name == "U1")
        .expect("U1");
    assert_eq!(part.value, "AMP");
    assert!(
        part.display_mode.show_value(Default::default()),
        "{:?}",
        part.display_mode
    );
}
