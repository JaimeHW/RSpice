//! Bus-tap fields and validation over the canonical bus contract.
//!
//! The form asks two questions — which bus, and which of its bits — and says
//! in one line what Place will put down. It draws no preview: the canvas
//! already draws the real tap under the pointer once the tool is armed, from
//! the same contract this form publishes.

use crate::session::bus::PendingBusTap;
use rspice_design::schematic::bus::{BusDeclaration, BusTapOrientation};
use rspice_ui_kit::widgets::FormRows;

#[cfg(test)]
const BUS_EXAMPLE: &str = "DATA[15:0]";
/// The fields' placeholders: the shape of an answer, never one. A sample
/// name in the field read as a bus already chosen.
pub const BUS_SHAPE: &str = "NAME[msb:lsb]";
/// The bits are typed bare: the Bus field already names the bus.
pub const BITS_SHAPE: &str = "bit or msb:lsb";
const ORIENTATION_LABELS: [&str; 5] = ["Automatic", "Left", "Right", "Up", "Down"];

/// Editable bus-tap form fields, separate from the host modal and document
/// context.
#[derive(Debug, Clone, Default)]
pub struct BusTapFields {
    pub bus: String,
    pub slice: String,
    pub orientation: BusTapOrientation,
}

impl BusTapFields {
    pub fn validate(&self) -> DraftValidation {
        validate_draft(self)
    }
}

pub fn bus_field_id() -> egui::Id {
    field_id("Bus")
}

#[derive(Debug)]
pub enum DraftValidation {
    /// Nothing typed yet, or only half of it. The message says what is
    /// missing; nothing has been refused.
    Incomplete(&'static str),
    Invalid(String),
    Valid(PendingBusTap),
}

impl DraftValidation {
    pub fn can_commit(&self) -> bool {
        matches!(self, Self::Valid(_))
    }

    /// What the form's footer says: a refusal behind its mark, or, while Place
    /// is waiting for something, what it is waiting for, as a plain fact. An
    /// untouched form has refused nothing, but it still says why Place is off.
    pub fn status(&self) -> Result<Option<&str>, &str> {
        match self {
            Self::Incomplete(message) => Ok(Some(message)),
            Self::Invalid(message) => Err(message.as_str()),
            Self::Valid(_) => Ok(None),
        }
    }

    /// What Place puts down: what the tap takes and where it lands.
    ///
    /// A range is one tap carrying all its bits onto a bus named by that
    /// range, as a Virtuoso tap wire named with a range carries them all; a
    /// list of its bits read as that many taps. One bit lands on a wire, and
    /// each click then taps the bus's next bit, which the line names.
    ///
    /// Only a complete tap answers, so a draft in progress never shows a
    /// line the next keystroke invalidates. A bit is named by the bus's name
    /// and the member's own index, so `DATA[7:0]` and `DATA[0:7]` both read
    /// member 3 as `DATA[3]`.
    pub fn outcome(&self) -> Option<String> {
        let Self::Valid(pending) = self else {
            return None;
        };
        let slice = &pending.slice;
        Some(if !slice.is_scalar() {
            format!("One {}-bit tap onto a bus named {slice}.", slice.width())
        } else if let Some(next) = pending.following() {
            format!(
                "One tap of {slice} onto a wire; the next click taps {}.",
                next.slice
            )
        } else {
            format!("One tap of {slice} onto a wire.")
        })
    }
}

/// The rows of the bus-tap form. Returns the field the form is about now,
/// which takes the caret when it opens and carries what is refused: Bus until
/// it names a bus, then Bits.
pub fn show(
    rows: &mut FormRows<'_>,
    validation: &DraftValidation,
    draft: &mut BusTapFields,
) -> Option<egui::Id> {
    let bus = rows.text("Bus", bus_field_id(), &mut draft.bus, BUS_SHAPE);
    let bits = rows.text("Bits", field_id("Bits"), &mut draft.slice, BITS_SHAPE);
    if let Some(outcome) = validation.outcome() {
        rows.derived(&outcome);
    }
    let options = ORIENTATION_LABELS.map(str::to_owned);
    if let Some(index) = rows.select(
        "Orientation",
        "bus-tap-orientation",
        orientation_label(draft.orientation),
        &options,
    ) {
        draft.orientation = orientation_at(index);
    }
    let named = BusDeclaration::parse(draft.bus.trim()).is_ok();
    Some(if named { bits.id } else { bus.id })
}

fn validate_draft(draft: &BusTapFields) -> DraftValidation {
    let bus = draft.bus.trim();
    let slice = draft.slice.trim();
    if bus.is_empty() && slice.is_empty() {
        return DraftValidation::Incomplete("Enter the bus and the bits to tap.");
    }
    if bus.is_empty() {
        return DraftValidation::Incomplete("Enter the bus, for example DATA[15:0].");
    }
    if slice.is_empty() {
        return DraftValidation::Incomplete("Enter the bits to tap: one bit, or msb:lsb.");
    }

    let declaration = match BusDeclaration::parse(bus) {
        Ok(declaration) => declaration,
        Err(error) => return DraftValidation::Invalid(format!("Bus: {error}.")),
    };
    let slice = match declaration.slice(slice) {
        Ok(slice) => slice,
        Err(error) => return DraftValidation::Invalid(format!("Bits: {error}.")),
    };
    if let Err(error) = declaration.validate_slice(&slice) {
        return DraftValidation::Invalid(format!("Bits: {error}."));
    }
    match PendingBusTap::new(declaration, slice, draft.orientation) {
        Ok(pending) => DraftValidation::Valid(pending),
        Err(error) => DraftValidation::Invalid(error.to_string()),
    }
}

fn field_id(label: &str) -> egui::Id {
    egui::Id::new(("rspice.bus-tap", label))
}

const fn orientation_label(orientation: BusTapOrientation) -> &'static str {
    match orientation {
        BusTapOrientation::Automatic => "Automatic",
        BusTapOrientation::Left => "Left",
        BusTapOrientation::Right => "Right",
        BusTapOrientation::Up => "Up",
        BusTapOrientation::Down => "Down",
    }
}

const fn orientation_at(index: usize) -> BusTapOrientation {
    match index {
        1 => BusTapOrientation::Left,
        2 => BusTapOrientation::Right,
        3 => BusTapOrientation::Up,
        4 => BusTapOrientation::Down,
        _ => BusTapOrientation::Automatic,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design::schematic::bus::BusSlice;

    #[test]
    fn incomplete_drafts_never_publish_a_pending_configuration() {
        let mut draft = BusTapFields::default();
        assert!(!validate_draft(&draft).can_commit());
        draft.bus = BUS_EXAMPLE.to_owned();
        assert!(!validate_draft(&draft).can_commit());
    }

    /// A placeholder is the shape of an answer: one that parses is an answer,
    /// and reads as a bus already chosen.
    #[test]
    fn the_placeholders_are_shapes_not_answers() {
        assert!(BusDeclaration::parse(BUS_SHAPE).is_err());
        assert!(BusSlice::parse(BITS_SHAPE).is_err());
        let bus = BusDeclaration::parse(BUS_EXAMPLE).unwrap();
        assert!(bus.slice(BITS_SHAPE).is_err());
    }

    /// An untouched form has not been refused, but it says why Place is off;
    /// a half draft says what is missing.
    #[test]
    fn an_empty_draft_states_what_place_waits_for_and_a_half_draft_what_is_missing() {
        let mut draft = BusTapFields::default();
        assert_eq!(
            validate_draft(&draft).status(),
            Ok(Some("Enter the bus and the bits to tap."))
        );
        draft.bus = BUS_EXAMPLE.to_owned();
        assert_eq!(
            validate_draft(&draft).status(),
            Ok(Some("Enter the bits to tap: one bit, or msb:lsb."))
        );
        draft.slice = "ADDR[7:0]".to_owned();
        assert!(validate_draft(&draft).status().is_err());
    }

    #[test]
    fn valid_scalar_and_slice_targets_are_accepted() {
        for slice in ["DATA[7]", "DATA[7:0]", "7", "7:0", " 15 : 8 "] {
            let draft = BusTapFields {
                bus: BUS_EXAMPLE.to_owned(),
                slice: slice.to_owned(),
                orientation: BusTapOrientation::Automatic,
            };
            assert!(validate_draft(&draft).can_commit(), "{slice}");
        }
    }

    #[test]
    fn base_and_out_of_range_selectors_are_rejected_live() {
        for slice in ["ADDR[7:0]", "DATA[16]", "DATA[16:8]"] {
            let draft = BusTapFields {
                bus: BUS_EXAMPLE.to_owned(),
                slice: slice.to_owned(),
                orientation: BusTapOrientation::Automatic,
            };
            assert!(!validate_draft(&draft).can_commit(), "{slice}");
        }
    }

    #[test]
    fn every_orientation_round_trips_through_the_select_projection() {
        for (index, label) in ORIENTATION_LABELS.iter().enumerate() {
            assert_eq!(orientation_label(orientation_at(index)), *label);
        }
    }

    /// A tap names a conductor by the member's own index, so the two ways of
    /// writing the same bus agree bit for bit — which is the property the deck
    /// depends on, because both drawings must reach the engine as one node.
    /// The line under the bits says what Place puts down: one bit onto a
    /// wire, then the next bit in the bus's own order; a range as one tap.
    #[test]
    fn the_line_under_the_bits_says_what_place_puts_down() {
        let outcome = |bus: &str, slice: &str| {
            validate_draft(&BusTapFields {
                bus: bus.to_owned(),
                slice: slice.to_owned(),
                orientation: BusTapOrientation::Automatic,
            })
            .outcome()
        };
        assert_eq!(
            outcome("DATA[7:0]", "DATA[3]").as_deref(),
            Some("One tap of DATA[3] onto a wire; the next click taps DATA[2].")
        );
        assert_eq!(
            outcome("DATA[0:7]", "3").as_deref(),
            Some("One tap of DATA[3] onto a wire; the next click taps DATA[4].")
        );
        assert_eq!(
            outcome(BUS_EXAMPLE, "0").as_deref(),
            Some("One tap of DATA[0] onto a wire.")
        );

        // A range is one tap of all its bits, never a list that reads as
        // that many taps.
        assert_eq!(
            outcome(BUS_EXAMPLE, "DATA[3:0]").as_deref(),
            Some("One 4-bit tap onto a bus named DATA[3:0].")
        );
        assert_eq!(
            outcome("ADDR<0:15>", "0:15").as_deref(),
            Some("One 16-bit tap onto a bus named ADDR<0:15>.")
        );

        // Nothing answers until the whole tap does: a selector outside the
        // declared range names no conductor rather than a plausible one.
        for slice in ["DATA[16]", "ADDR[3]", ""] {
            assert_eq!(outcome(BUS_EXAMPLE, slice), None, "{slice}");
        }
    }
}
