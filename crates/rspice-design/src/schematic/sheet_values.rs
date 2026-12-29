//! The solved values a drawing letters beside its nets and parts, where the
//! canvas places them, for a page that prints them.

use serde::{Deserialize, Serialize};

use rspice_design_model::design_management::SheetId;

use super::label_layout::{LayoutPoint, LayoutRect, PlacedText, TextEdge, text_box};

/// A value's type size, in world units.
pub const SHEET_VALUE_WORLD: f32 = 9.0;
/// The ground a value clears round its text, in world units: across, then
/// down.
pub const SHEET_VALUE_GROUND: (f32, f32) = (1.5, 0.5);

/// What one net or part reads, in world units.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SheetValue {
    /// A line for each quantity.
    pub text: String,
    /// The top left corner of the text.
    pub at: LayoutPoint,
    /// The line to its net, where it stands away from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader: Option<[LayoutPoint; 2]>,
    /// It is a selected part's, which the canvas letters heavier.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub heavy: bool,
    /// The part, or the wires and labels of the net, it is the value of, by
    /// which a page of a selection takes its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub of: Vec<u64>,
}

impl SheetValue {
    /// How its text hangs.
    pub const fn placed(&self) -> PlacedText {
        PlacedText {
            anchor: self.at,
            horizontal: TextEdge::Start,
            vertical: TextEdge::Start,
            upward: false,
        }
    }

    /// The ground it stands on: its text and the clearing round it.
    pub fn ground(&self) -> LayoutRect {
        let (across, down) = SHEET_VALUE_GROUND;
        let text = text_box(self.placed(), &self.text, SHEET_VALUE_WORLD);
        LayoutRect {
            min: LayoutPoint::new(text.min.x - across, text.min.y - down),
            max: LayoutPoint::new(text.max.x + across, text.max.y + down),
        }
    }
}

/// The values of one sheet.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SheetValues {
    /// Which sheet of the drawing; none for a drawing without sheets.
    pub sheet: Option<SheetId>,
    pub values: Vec<SheetValue>,
    /// The design has changed since the run they are read from.
    pub out_of_date: bool,
    /// The canvas letters them now, which is what a page starts from.
    pub on_canvas: bool,
}
