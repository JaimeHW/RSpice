//! Several pins take one drawing field as one edit, and no edit stacks two
//! terminals.

use super::*;
use rspice_design::symbol::SymbolPin;
use rspice_design_model::port::PortDirection;

fn amplifier() -> SymbolDocument {
    SymbolDocument {
        pins: vec![
            SymbolPin::new("IN+", PortDirection::In, Some(Point::new(-40, -10))),
            SymbolPin::new("IN-", PortDirection::In, Some(Point::new(-40, 10))),
            SymbolPin::new("OUT", PortDirection::Out, Some(Point::new(40, 0)))
                .with_side(SymbolPinSide::Right),
            SymbolPin::new("VDD", PortDirection::Supply, None).with_side(SymbolPinSide::Top),
        ],
        ..SymbolDocument::default()
    }
}

fn pins(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn every_named_pin_takes_the_value_as_one_named_step() {
    let mut document = amplifier();
    let step = set_pin_field(
        &mut document,
        &pins(&["IN+", "IN-"]),
        PinField::LeadLength(30),
    );
    assert_eq!(step, Ok(Some("Set lead length of 2 pins".to_owned())));
    assert_eq!(document.pins[0].length, 30);
    assert_eq!(document.pins[1].length, 30);
    assert_ne!(document.pins[2].length, 30, "OUT was not named");

    let step = set_pin_field(&mut document, &pins(&["OUT"]), PinField::NameShown(false));
    assert_eq!(step, Ok(Some("Hide the name of pin OUT".to_owned())));
    assert!(document.pins[2].name_hidden);

    let step = set_pin_field(
        &mut document,
        &pins(&["IN+", "OUT"]),
        PinField::Orientation(SymbolPinSide::Bottom),
    );
    assert_eq!(step, Ok(Some("Set orientation of 2 pins".to_owned())));
    assert_eq!(document.pins[0].side, SymbolPinSide::Bottom);
    assert_eq!(document.pins[2].side, SymbolPinSide::Bottom);
}

#[test]
fn a_value_every_pin_already_holds_is_no_step() {
    let mut document = amplifier();
    let before = document.clone();
    assert_eq!(
        set_pin_field(&mut document, &pins(&["IN+", "IN-"]), PinField::X(-40)),
        Ok(None)
    );
    assert_eq!(document, before);
}

/// The inspector's X and Y rows move terminals as the canvas does, and refuse
/// what it refuses: a terminal set onto another pin's, or two of the edited
/// pins set onto one point. Either would join two nets in every schematic
/// that places the symbol.
#[test]
fn an_edit_that_stacks_two_terminals_is_refused_whole() {
    let mut document = amplifier();
    let before = document.clone();

    let refused = set_pin_field(&mut document, &pins(&["IN-"]), PinField::Y(-10));
    assert_eq!(
        refused,
        Err(
            "Pin IN- was not moved: pin IN+ already stands there, and two pins on one point \
             would join their nets in every schematic that places this symbol."
                .to_owned()
        )
    );
    assert_eq!(document, before, "nothing moved");

    let refused = set_pin_field(&mut document, &pins(&["IN+", "IN-"]), PinField::Y(0));
    assert!(
        refused
            .as_ref()
            .is_err_and(|reason| reason.starts_with("Pins IN+ and IN- were not moved")),
        "{refused:?}"
    );
    assert_eq!(document, before, "neither moved");

    // Lining both inputs up on another column is no stack.
    let step = set_pin_field(&mut document, &pins(&["IN+", "IN-"]), PinField::X(-60));
    assert_eq!(step, Ok(Some("Set X of 2 pins".to_owned())));
    assert_eq!(document.pins[0].position, Some(Point::new(-60, -10)));
    assert_eq!(document.pins[1].position, Some(Point::new(-60, 10)));
}

#[test]
fn an_unplaced_pin_has_no_coordinate_and_a_lead_is_never_negative() {
    let mut document = amplifier();
    let before = document.clone();
    assert_eq!(
        set_pin_field(&mut document, &pins(&["OUT", "VDD"]), PinField::X(0)),
        Err("Pin VDD is not placed, so it has no terminal to move.".to_owned())
    );
    assert_eq!(
        set_pin_field(&mut document, &pins(&["OUT"]), PinField::LeadLength(-10)),
        Err("Lead length is 0, a bare connection point, or longer.".to_owned())
    );
    assert_eq!(document, before);
}

/// The Orientation row says where the lead points from the terminal: a pin
/// on the body's left points right, into the body.
#[test]
fn an_orientation_names_where_the_lead_points() {
    assert_eq!(orientation_label(SymbolPinSide::Left), "Right");
    assert_eq!(orientation_label(SymbolPinSide::Right), "Left");
    assert_eq!(orientation_label(SymbolPinSide::Top), "Down");
    assert_eq!(orientation_label(SymbolPinSide::Bottom), "Up");
}
