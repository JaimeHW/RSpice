//! The drawing fields of one or several pins, set as one edit: where each
//! terminal stands, which way its lead runs, how long it is, the mark it ends
//! in and whether its name is lettered.
//!
//! The inspector sets these on every selected pin at once, which is how a
//! multi-pin edit works: select pins, set a row, every selected pin takes the
//! value. Each edit is one undo step, named for what it did. A pin's name and
//! direction are not here: the cell's interface owns them.

use rspice_design::symbol::SymbolDocument;
use rspice_design_model::Point;
use rspice_design_model::symbol_pin::{SymbolPinSide, SymbolPinStyle};
use rspice_ui_kit::accessibility::counted;

/// One drawing field of a pin, with the value an edit gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinField {
    /// The terminal's X, in symbol units.
    X(i32),
    /// The terminal's Y, in symbol units.
    Y(i32),
    /// The side of the body the pin stands on, which sets the way its lead
    /// runs from the terminal.
    Orientation(SymbolPinSide),
    /// How far the lead runs from the terminal toward the body; 0 leaves a
    /// bare connection point.
    LeadLength(i32),
    Style(SymbolPinStyle),
    NameShown(bool),
}

impl PinField {
    /// What an undo step calls the field it set.
    const fn noun(self) -> &'static str {
        match self {
            Self::X(_) => "X",
            Self::Y(_) => "Y",
            Self::Orientation(_) => "orientation",
            Self::LeadLength(_) => "lead length",
            Self::Style(_) => "style",
            Self::NameShown(_) => "name visibility",
        }
    }
}

/// The way a pin's lead points from its terminal, as the Orientation row
/// names it: a pin on the body's left points right, into the body.
pub const fn orientation_label(side: SymbolPinSide) -> &'static str {
    match side {
        SymbolPinSide::Left => "Right",
        SymbolPinSide::Right => "Left",
        SymbolPinSide::Top => "Down",
        SymbolPinSide::Bottom => "Up",
    }
}

/// Whether a pin's lead can run `length` symbol units from its terminal
/// toward the body; 0 leaves a bare connection point whose lead, if any, is
/// artwork.
pub const fn lead_length_accepted(length: i32) -> bool {
    length >= 0
}

/// Why setting `field` on every pin `pins` names cannot be done, if it
/// cannot: a coordinate of a pin that is not placed, a negative lead, or a
/// terminal moved onto another's. The canvas refuses the last in the same
/// words.
pub fn pin_field_refusal(
    document: &SymbolDocument,
    pins: &[String],
    field: PinField,
) -> Option<String> {
    let indices = pin_indices(document, pins);
    match field {
        PinField::X(_) | PinField::Y(_) => {
            if let Some(unplaced) = indices
                .iter()
                .map(|&index| &document.pins[index])
                .find(|pin| pin.position.is_none())
            {
                return Some(format!(
                    "Pin {} is not placed, so it has no terminal to move.",
                    unplaced.name
                ));
            }
            stacked_terminal(document, &indices, field)
        }
        PinField::LeadLength(length) if !lead_length_accepted(length) => {
            Some("Lead length is 0, a bare connection point, or longer.".to_owned())
        }
        _ => None,
    }
}

/// Set `field` on every pin `pins` names.
///
/// Returns the undo step's name ("Set lead length of 4 pins"), `Ok(None)`
/// when every pin already holds the value, and the reason when the value
/// cannot be taken; the document is unchanged then.
pub fn set_pin_field(
    document: &mut SymbolDocument,
    pins: &[String],
    field: PinField,
) -> Result<Option<String>, String> {
    let indices = pin_indices(document, pins);
    if indices.is_empty() {
        return Ok(None);
    }
    if let Some(reason) = pin_field_refusal(document, pins, field) {
        return Err(reason);
    }
    let subject = subject(document, &indices);
    let mut changed = false;
    for &index in &indices {
        let pin = &mut document.pins[index];
        let before = pin.clone();
        match field {
            PinField::X(x) => {
                if let Some(tip) = pin.position.as_mut() {
                    tip.x = x;
                }
            }
            PinField::Y(y) => {
                if let Some(tip) = pin.position.as_mut() {
                    tip.y = y;
                }
            }
            PinField::Orientation(side) => pin.side = side,
            PinField::LeadLength(length) => pin.length = length,
            PinField::Style(style) => pin.style = style,
            PinField::NameShown(shown) => pin.name_hidden = !shown,
        }
        changed |= *pin != before;
    }
    Ok(changed.then(|| match field {
        PinField::NameShown(true) => format!("Show the name of {subject}"),
        PinField::NameShown(false) => format!("Hide the name of {subject}"),
        _ => format!("Set {} of {subject}", field.noun()),
    }))
}

/// Where `field` would put each pin at `indices`.
fn moved_terminal(document: &SymbolDocument, index: usize, field: PinField) -> Option<Point> {
    let tip = document.pins[index].position?;
    Some(match field {
        PinField::X(x) => Point::new(x, tip.y),
        PinField::Y(y) => Point::new(tip.x, y),
        _ => tip,
    })
}

/// The refusal for an X or Y edit that would put a terminal where another
/// stands, in the canvas's words: two terminals on one point are one node in
/// every schematic that places the symbol.
fn stacked_terminal(
    document: &SymbolDocument,
    indices: &[usize],
    field: PinField,
) -> Option<String> {
    const JOINED: &str =
        "two pins on one point would join their nets in every schematic that places this symbol";
    let moved = indices
        .iter()
        .filter_map(|&index| Some((index, moved_terminal(document, index, field)?)))
        .collect::<Vec<_>>();
    for (position, &(index, point)) in moved.iter().enumerate() {
        let name = &document.pins[index].name;
        if let Some(&(other, _)) = moved[..position]
            .iter()
            .find(|(_, earlier)| *earlier == point)
        {
            return Some(format!(
                "Pins {} and {name} were not moved: they would stand on one point, and {JOINED}.",
                document.pins[other].name
            ));
        }
        if let Some(other) = document
            .pins
            .iter()
            .enumerate()
            .find(|(other, pin)| !indices.contains(other) && pin.position == Some(point))
        {
            return Some(format!(
                "Pin {name} was not moved: pin {} already stands there, and {JOINED}.",
                other.1.name
            ));
        }
    }
    None
}

/// The places of the pins `pins` names, in the symbol's order.
fn pin_indices(document: &SymbolDocument, pins: &[String]) -> Vec<usize> {
    document
        .pins
        .iter()
        .enumerate()
        .filter(|(_, pin)| pins.iter().any(|name| name.eq_ignore_ascii_case(&pin.name)))
        .map(|(index, _)| index)
        .collect()
}

/// What an undo step calls the pins it edited: "pin IN", or "4 pins".
fn subject(document: &SymbolDocument, indices: &[usize]) -> String {
    match indices {
        [index] => format!("pin {}", document.pins[*index].name),
        _ => counted(indices.len(), "pin", "pins"),
    }
}

#[cfg(test)]
mod tests;
