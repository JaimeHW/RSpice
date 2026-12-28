//! What a typed field leaves of a part.

use super::*;
use crate::properties::PropertyCatalog;
use crate::schematic::functional_catalog::{functional_library_binding, functional_part};
use rspice_design_model::Point;

fn part(kind: ComponentType, value: &str, params: &str) -> Component {
    let mut part = Component::new(1, kind, Point::origin()).with_name_value("U1", value);
    part.params = params.to_owned();
    part
}

fn typed_in(
    part: &Component,
    field: &str,
    text: &str,
    input: NumberInput,
) -> Result<Component, String> {
    let sheet = PropertyCatalog::shared().get(part.kind);
    edited_part(part, sheet, &[FieldEdit::new(field, text)], input)
}

fn typed(part: &Component, field: &str, text: &str) -> Result<Component, String> {
    typed_in(part, field, text, NumberInput::default())
}

/// The simulator reads the number the reader typed, whatever the reader's
/// computer writes it with.
#[test]
fn a_value_is_stored_as_the_number_it_was_read_as() {
    let comma = NumberInput {
        locale: UiNumberLocale {
            decimal_separator: Some(','),
        },
        ..NumberInput::default()
    };
    let resistor = part(ComponentType::Resistor, "1k", "");
    for (text, input, stored, number) in [
        ("4k7", NumberInput::default(), "4.7k", 4.7e3),
        ("10 k", NumberInput::default(), "10k", 10e3),
        ("4.7kΩ", NumberInput::default(), "4.7k", 4.7e3),
        ("2.20k", NumberInput::default(), "2.20k", 2.2e3),
        ("4,7", comma, "4.7", 4.7),
        ("4,7k", comma, "4.7k", 4.7e3),
        ("3,3 Meg", comma, "3.3Meg", 3.3e6),
        ("100 \u{b5}", NumberInput::default(), "100u", 100e-6),
    ] {
        let edited = typed_in(&resistor, "r", text, input).expect(text);
        assert_eq!(edited.value, stored, "{text}");
        assert_eq!(parse_spice_value_complete(&edited.value), Ok(number));
    }
    let source = part(ComponentType::VoltageSourceSin, "0", "va=1 freq=1k");
    for (field, text, params) in [
        ("freq", "10 MHz", "va=1 freq=10MHz"),
        ("freq", "10MHz", "va=1 freq=10MHz"),
        ("phase", "0.5 rad", "va=1 freq=1k phase=28.64788975654"),
        ("td", "49 ns", "va=1 freq=1k td=49ns"),
    ] {
        let edited = typed(&source, field, text).expect(text);
        assert_eq!(edited.params, params, "{text}");
    }
    let hot = typed(&resistor, "temp", "300 K").expect("a temperature");
    assert_eq!(hot.params, "temp=26.85");
}

#[test]
fn a_value_the_simulator_would_misread_is_refused() {
    let resistor = part(ComponentType::Resistor, "1k", "");
    for text in ["10kk", "1k+", "4,7", "10kF"] {
        let refused = typed(&resistor, "r", text);
        assert!(refused.is_err(), "{text}: {refused:?}");
    }
}

/// A typed `M` is stored as the `Meg` the simulator reads as mega, and the
/// `1M` of a file, a thousandth, is shown as `1m`, which is then no edit.
#[test]
fn a_typed_m_is_mega_and_the_m_of_a_file_is_shown_as_milli() {
    let resistor = part(ComponentType::Resistor, "1k", "");
    for text in ["1M", "1 M", "1MΩ", "1Meg"] {
        assert_eq!(typed(&resistor, "r", text).expect(text).value, "1Meg");
    }
    assert_eq!(typed(&resistor, "r", "1m").expect("milli").value, "1m");
    let mut imported = part(ComponentType::Resistor, "1M", "tc1=2M");
    assert_eq!(field_text(&imported, "r"), "1m");
    assert_eq!(field_text(&imported, "tc1"), "2m");
    show_numbers(&mut imported);
    assert_eq!((&*imported.value, &*imported.params), ("1m", "tc1=2m"));
    assert_eq!(typed(&imported, "r", "1m"), Ok(imported.clone()));
}

/// A resistor may go without a value once a model gives it one, unless a
/// tolerance spreads the value it states.
#[test]
fn a_value_is_required_unless_a_model_gives_it() {
    let by_itself = part(ComponentType::Resistor, "1k", "");
    let refused = typed(&by_itself, "r", "").expect_err("no value and no model");
    assert!(refused.contains("unless a model gives it"), "{refused}");
    let modeled = part(ComponentType::Resistor, "1k", "model=rpoly l=10u w=1u");
    let edited = typed(&modeled, "r", "").expect("the model gives it");
    assert_eq!(edited.value, "");
    assert!(typed(&edited, "model", "").is_err());
    let spread = part(ComponentType::Resistor, "1k", "model=rpoly tol=5");
    let refused = typed(&spread, "r", "").expect_err("a tolerance of nothing");
    assert!(refused.contains("beside a tolerance"), "{refused}");
}

#[test]
fn a_formula_stays_as_typed() {
    let resistor = part(ComponentType::Resistor, "1k", "");
    for (text, stored) in [
        ("rload", "rload"),
        ("{rload}", "{rload}"),
        ("2 * rload", "{2 * rload}"),
        ("{2*3k}", "{2*3k}"),
        ("1/100k", "{1/100k}"),
        ("twice(rload)", "{twice(rload)}"),
    ] {
        assert_eq!(typed(&resistor, "r", text).expect(text).value, stored);
    }
    let source = part(ComponentType::VoltageSourcePulse, "0", "per=10u");
    let edited = typed(&source, "per", "1 / 100k").expect("a period");
    assert_eq!(edited.params, "per={1 / 100k}");
    let points = part(ComponentType::VoltageSourcePwl, "0", "");
    let refused = typed(&points, "td", "{0 - 1n}").expect_err("a negative delay");
    assert!(refused.contains("TD cannot be negative"), "{refused}");
}

#[test]
fn an_edit_leaves_every_other_field_as_it_was() {
    let params = "td=10n tr=1n note=\"a  b\" pw=5u per=10u";
    let source = part(ComponentType::VoltageSourcePulse, "0", params);
    let sheet = PropertyCatalog::shared().get(source.kind);
    let edits = [
        FieldEdit::new("name", " V2 "),
        FieldEdit::new("pw", "4u"),
        FieldEdit::new("v2", "3.3"),
    ];
    let edited = edited_part(&source, sheet, &edits, NumberInput::default()).expect("an edit");
    assert_eq!(edited.name, "V2");
    assert_eq!(edited.value, "0");
    assert_eq!(
        edited.params,
        "td=10n tr=1n note=\"a  b\" pw=4u per=10u v2=3.3"
    );
    let cleared = typed(&edited, "td", "").expect("an optional field");
    assert_eq!(cleared.params, "tr=1n note=\"a  b\" pw=4u per=10u v2=3.3");
}

/// A parameter is not written into text that does not read. One that the text
/// sets twice is set once by the edit, and text no edit touches stays.
#[test]
fn an_edit_repairs_its_own_parameter_and_no_other_text() {
    let broken = part(ComponentType::Resistor, "1k", "note='unterminated");
    assert!(typed(&broken, "temp", "85").is_err());
    let twice = part(ComponentType::Resistor, "1k", "temp=27 m=2 TEMP=85");
    let edited = typed(&twice, "temp", "50").expect("a temperature");
    assert_eq!(edited.params, "temp=50 m=2");
    let edited = typed(&twice, "r", "2k").expect("a resistance");
    assert_eq!(edited.value, "2k");
    assert_eq!(edited.params, twice.params);
}

/// A pair of limits the wrong way round is refused in the field that turns
/// it, and does not keep the part's other fields from being edited.
#[test]
fn limits_the_wrong_way_round_are_refused() {
    let switch = part(ComponentType::VSwitch, "", "ron=1 roff=1Meg");
    assert_eq!(
        typed(&switch, "roff", "0.5"),
        Err("Switch resistance requires 0 < on resistance < off resistance".to_owned())
    );
    // Against the default of a limit the part does not set.
    assert_eq!(
        typed(&part(ComponentType::Memristor, "", ""), "ron", "2Meg"),
        Err("Memristor resistance requires 0 < on resistance < off resistance".to_owned())
    );
    let source = part(ComponentType::Vcvs, "2", "vmin=-5 vmax=5");
    assert!(typed(&source, "vmin", "{2 * 3}").is_err());

    let imported = part(ComponentType::VSwitch, "", "ron=1 roff=0.5");
    let renamed = typed(&imported, "name", "S7").expect("a name");
    assert_eq!(renamed.params, imported.params);
    assert!(typed(&imported, "roff", "0.7").is_err());
    assert!(typed(&imported, "roff", "10Meg").is_ok());
}

/// A setting that decides what a part draws redraws it, and a preset fills in
/// the values it stands for, but for one typed beside it.
#[test]
fn a_setting_redraws_the_part_and_a_preset_fills_its_values() {
    let placed = |id: &str| {
        let part = functional_part(id).expect("it ships");
        Component::new(1, ComponentType::CellInstance, Point::origin())
            .with_library_cell(functional_library_binding(part))
    };
    let regulator = placed("rspice.functional.linear_regulator");
    let adjustable = typed(&regulator, "TYPE", "Adjustable").expect("a setting it has");
    let pins = &adjustable
        .library_cell
        .as_ref()
        .expect("bound")
        .terminal_order;
    assert!(pins.iter().any(|pin| pin == "ADJ"), "{pins:?}");

    let (descriptor, preset) = crate::schematic::functional_catalog::functional_parts()
        .iter()
        .find_map(|part| Some((part, part.preset?)))
        .expect("a part with a preset");
    let choice = preset.choices.last().expect("a choice");
    let ((first, _), (kept, value)) = (choice.values[0], choice.values[1]);
    let edits = [
        FieldEdit::new(first, "0.123"),
        FieldEdit::new(preset.name, choice.label),
    ];
    let filled = edited_part(
        &placed(descriptor.stable_id),
        None,
        &edits,
        Default::default(),
    )
    .expect("the preset");
    let params = parse_params_string(&filled.params);
    assert_eq!(params[&first.to_ascii_lowercase()], "0.123");
    assert_eq!(params[&kept.to_ascii_lowercase()], value);
}
