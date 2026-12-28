//! What a part draws beyond its artwork's lines, where the source tool says:
//! each shape's weight, pattern and fill, the leads and marks of pins the
//! tool draws itself, and the texts its symbol letters.

use rspice_design_model::Point;
use rspice_design_model::symbol_geometry::{
    SymbolStroke, SymbolStyle, SymbolTextAlign, SymbolTextRotation, SymbolTextSize,
};
use rspice_design_model::symbol_pin::SymbolPinSide;

use super::Builder;
use crate::foreign_schematic::kicad::drawing::symbol_text_middle;
use crate::foreign_schematic::{
    ForeignOrientation, ForeignPin, ForeignStyle, ForeignText, ForeignTool,
};
use crate::schematic::label_layout::{CAP_HEIGHT_EM, IMPORTED_TEXT_WORLD, TextEdge};
use crate::symbol::{SymbolPin, SymbolShape};

/// KiCad's standard line in a symbol, 6 mil, in its 100 nm unit: a width the
/// drawing states is weighed against it.
const KICAD_STANDARD_LINE: f64 = 1_524.0;

impl Builder<'_> {
    /// The style a shape is inked in. A stated width is weighed against the
    /// source tool's standard line, and takes the nearest of RSpice's three
    /// weights: KiCad's 10 mil body outline over its 6 mil line is heavy.
    pub(super) fn symbol_style(&self, style: &ForeignStyle) -> SymbolStyle {
        let ratio = if style.width <= 0 || self.drawing.tool != ForeignTool::Kicad {
            1.0
        } else {
            f64::from(style.width) / KICAD_STANDARD_LINE
        };
        // The weights stand at half, one and two times the standard; the
        // boundaries are their geometric means.
        let stroke = if ratio < std::f64::consts::FRAC_1_SQRT_2 {
            SymbolStroke::Thin
        } else if ratio < std::f64::consts::SQRT_2 {
            SymbolStroke::Normal
        } else {
            SymbolStroke::Heavy
        };
        SymbolStyle {
            stroke,
            dash: style.dash,
            fill: style.fill,
        }
    }

    /// Gives a pin the lead and mark the source tool draws it with, when it
    /// draws pins itself; the lead also says which side of the body the pin
    /// stands on.
    pub(super) fn draw_source_pin(&self, pin: &mut SymbolPin, source: &ForeignPin) {
        let Some(lead) = source.lead else {
            return;
        };
        let scaled = self.scale(lead);
        pin.side = match (lead.x.signum(), lead.y.signum()) {
            (1, _) => SymbolPinSide::Left,
            (-1, _) => SymbolPinSide::Right,
            (_, 1) => SymbolPinSide::Top,
            _ => SymbolPinSide::Bottom,
        };
        pin.length = scaled.x.abs() + scaled.y.abs();
        pin.style = source.decoration;
    }

    /// The type size, in world units, of pin names lettered at `percent` of
    /// the source tool's standard size, or at that size.
    pub(super) fn pin_name_world(&self, percent: Option<u16>) -> u16 {
        match self.drawing.tool {
            ForeignTool::Kicad => {
                let standard = super::super::kicad::standard_text_percent();
                lettered_world(percent.unwrap_or(standard)).round() as u16
            }
            ForeignTool::Ltspice | ForeignTool::Qspice => IMPORTED_TEXT_WORLD,
        }
    }

    /// The texts a symbol letters as artwork, each standing where and as the
    /// drawing letters it with the symbol turned `turn`: a run of RSpice's text
    /// sizes nearest the drawing's height, centred down on its point as RSpice
    /// stands a run.
    pub(super) fn symbol_texts(
        &self,
        texts: &[ForeignText],
        turn: ForeignOrientation,
    ) -> Vec<SymbolShape> {
        texts
            .iter()
            .filter(|text| !text.text.trim().is_empty())
            .map(|text| {
                let lettering = &text.lettering;
                let world = lettered_world(lettering.size_percent);
                let cap = world * f64::from(CAP_HEIGHT_EM);
                // KiCad states each text's size, which the import keeps, as
                // it keeps the size of pin names and of a part's fields.
                let size = if self.drawing.tool == ForeignTool::Kicad {
                    SymbolTextSize::AsDrawn(world.round() as u16)
                } else {
                    SymbolTextSize::ALL
                        .into_iter()
                        .min_by(|a, b| {
                            (f64::from(a.height()) - cap)
                                .abs()
                                .total_cmp(&(f64::from(b.height()) - cap).abs())
                        })
                        .unwrap_or_default()
                };
                let (across, down) = lettering.justification;
                let half = f64::from(size.height()) / 2.0;
                // From the edge the drawing stands on its point to the
                // run's middle, down the run's own frame; an upward run's
                // down is the page's right.
                let shift = match down {
                    TextEdge::Start => half,
                    TextEdge::Center => 0.0,
                    TextEdge::End => -half,
                }
                .round() as i32;
                let at = self.scale(text.position);
                let anchor = if self.drawing.tool == ForeignTool::Kicad {
                    self.scale(symbol_text_middle(text, turn))
                } else if lettering.upward {
                    Point::new(at.x + shift, at.y)
                } else {
                    Point::new(at.x, at.y + shift)
                };
                SymbolShape::Text {
                    anchor,
                    text: text.text.trim().to_owned(),
                    size,
                    align: match across {
                        TextEdge::Start => SymbolTextAlign::Left,
                        TextEdge::Center => SymbolTextAlign::Center,
                        TextEdge::End => SymbolTextAlign::Right,
                    },
                    rotation: if lettering.upward {
                        SymbolTextRotation::R90
                    } else {
                        SymbolTextRotation::R0
                    },
                }
            })
            .collect()
    }
}

/// The world type size of imported lettering at `percent`.
fn lettered_world(percent: u16) -> f64 {
    f64::from(IMPORTED_TEXT_WORLD) * f64::from(percent) / 100.0
}
