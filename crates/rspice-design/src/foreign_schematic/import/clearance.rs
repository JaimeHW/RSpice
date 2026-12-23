//! Keeping what an import adds to a drawing clear of what the drawing drew.

use rspice_design_model::Point;

use super::{Builder, GRID};
use crate::foreign_schematic::{
    ForeignPoint, ForeignShape, ForeignSymbol, ForeignSymbolDefinition,
};
use crate::schematic::component_display::SchematicParameterLabelVisibility;
use crate::schematic::component_type::ComponentType;
use crate::schematic::design_note::{DESIGN_NOTE_TEXT_OFFSET_WORLD, DesignNote, DesignNoteKind};
use crate::schematic::ink::{
    Ink, body_ink, lettering_boxes, lettering_symbol, native_ink, net_label_boxes, note_box,
    overlaps,
};
use crate::schematic::label_layout::{
    INSTANCE_NAME_WORLD, INSTANCE_VALUE_WORLD, LayoutPoint, LayoutRect, PlacedText, TextEdge,
    text_box,
};
use crate::schematic::value_label::component_value_label;

/// The air an instance's name or value keeps from a body RSpice draws for
/// it, as the shared layout keeps it.
const LABEL_CLEARANCE: f32 = 4.0;

impl Builder<'_> {
    /// The boxes a cell's name and value take where `symbol`'s windows, else
    /// its definition's, letter them, in the symbol's own frame: what an
    /// unconnected terminal's mark keeps off.
    pub(super) fn symbol_lettering(
        &self,
        symbol: &ForeignSymbol,
        definition: &ForeignSymbolDefinition,
    ) -> Vec<LayoutRect> {
        let window = |attribute: u32| {
            symbol
                .windows
                .iter()
                .chain(&definition.windows)
                .find(|window| window.attribute == attribute)
                .filter(|window| !window.hidden)
        };
        let value = symbol
            .attribute("Value")
            .or_else(|| definition.attribute("Value"));
        let edge = |step: i32| match step.signum() {
            1 => TextEdge::Start,
            -1 => TextEdge::End,
            _ => TextEdge::Center,
        };
        [
            (window(0), symbol.attribute("InstName"), INSTANCE_NAME_WORLD),
            (window(3), value, INSTANCE_VALUE_WORLD),
        ]
        .into_iter()
        .filter_map(|(window, text, size)| {
            let (window, text) = (window?, text?);
            let anchor = self.scale(window.offset);
            let (horizontal, vertical) = if window.vertical {
                (edge(-window.reach.y), edge(window.reach.x))
            } else {
                (edge(window.reach.x), edge(window.reach.y))
            };
            let placed = PlacedText {
                anchor: LayoutPoint::new(anchor.x as f32, anchor.y as f32),
                horizontal,
                vertical,
                upward: window.vertical,
            };
            Some(text_box(placed, text, size))
        })
        .collect()
    }

    /// A note where a refused component stood, so the gap reads as one: it
    /// hangs from the top left of the body, its label under the words, so it
    /// stays on the body's own ground rather than across its neighbours.
    /// It marks no point, so it draws no anchor mark: a mark at the corner
    /// would touch a flag standing on the refused part's pin. Returns the
    /// note, where one could be lettered.
    pub(super) fn place_marker(
        &mut self,
        symbol: &ForeignSymbol,
        definition: Option<&ForeignSymbolDefinition>,
        label: &str,
    ) -> Option<u64> {
        let id = self.id();
        let (low, high) = definition
            .into_iter()
            .flat_map(|definition| {
                let shapes = definition.shapes.iter().flat_map(|shape| match shape {
                    ForeignShape::Line(a, b)
                    | ForeignShape::Rectangle(a, b, _)
                    | ForeignShape::Ellipse(a, b, _) => vec![*a, *b],
                    ForeignShape::Polyline(points, _) => points.clone(),
                    // An arc's box is its whole ellipse's, often wider than
                    // the body.
                    ForeignShape::Arc(..) => Vec::new(),
                });
                shapes.chain(definition.pins.iter().map(|pin| pin.position))
            })
            .map(|point| symbol.orientation.apply(point))
            .map(|point| (point, point))
            .reduce(|(low, high), (point, _)| {
                (
                    ForeignPoint::new(low.x.min(point.x), low.y.min(point.y)),
                    ForeignPoint::new(high.x.max(point.x), high.y.max(point.y)),
                )
            })
            .unwrap_or_default();
        let text = format!("Not imported:\n{label}");
        if let Ok(note) = DesignNote::new(
            id,
            self.scale(symbol.position.offset(low)),
            DesignNoteKind::PlainText,
            text,
        ) {
            self.markers.push((
                self.document.design_notes.len(),
                self.scale(symbol.position.offset(high)),
            ));
            self.document
                .design_notes
                .push(note.with_anchor_mark_hidden(true));
            return Some(id);
        }
        None
    }

    /// A refused part's marker that would land on a body, a name or value,
    /// a net label, a wire or another note hangs instead from the first
    /// other place along its part's gap where it lands on none: from the
    /// middle or the right of the gap's top, else standing on the left,
    /// middle or right of its bottom. With no such place it stays where it
    /// was.
    pub(super) fn clear_markers(&mut self) {
        if self.markers.is_empty() {
            return;
        }
        let at = |point: Point| LayoutPoint::new(point.x as f32, point.y as f32);
        let obstacles = self
            .drawn_bodies()
            .into_iter()
            .flatten()
            .chain(
                self.document
                    .net_labels
                    .iter()
                    .flat_map(net_label_boxes)
                    .map(Ink::Area),
            )
            .chain(self.document.components.iter().flat_map(|part| {
                lettering_boxes(
                    part,
                    lettering_symbol(part, || None),
                    SchematicParameterLabelVisibility::NamesAndValues,
                    |part| component_value_label(part).into_owned(),
                )
                .into_iter()
                .map(Ink::Area)
            }))
            .chain(self.document.wires.iter().flat_map(|wire| {
                wire.points
                    .windows(2)
                    .map(|piece| Ink::Stroke(at(piece[0]), at(piece[1])))
                    .collect::<Vec<_>>()
            }))
            .collect::<Vec<_>>();
        let mut notes = self
            .document
            .design_notes
            .iter()
            .map(|note| note_box(note, note.pos))
            .collect::<Vec<_>>();
        for &(index, high) in &self.markers {
            let note = &self.document.design_notes[index];
            let lands = |rect: LayoutRect| {
                obstacles.iter().any(|ink| ink.meets(rect))
                    || notes
                        .iter()
                        .enumerate()
                        .any(|(other, note)| other != index && overlaps(rect, *note))
            };
            if !lands(notes[index]) {
                continue;
            }
            let (width, height) = note.text_extent_world(&note.text);
            let (offset_x, offset_y) = DESIGN_NOTE_TEXT_OFFSET_WORLD;
            let right = high.x - (width + offset_x).ceil() as i32;
            let centre = (note.pos.x + right) / 2;
            let bottom = high.y - (height + offset_y).ceil() as i32;
            let place = [note.pos.y, bottom]
                .into_iter()
                .flat_map(|y| [note.pos.x, centre, right].map(|x| Point::new(x, y)))
                .skip(1)
                .find(|pos| !lands(note_box(note, *pos)));
            if let Some(pos) = place {
                notes[index] = note_box(note, pos);
                self.document.design_notes[index].pos = pos;
            }
        }
    }

    /// The ink each part's body draws, by part: a native part's artwork as
    /// the canvas places it, a cell's own drawing.
    fn drawn_bodies(&self) -> Vec<Vec<Ink>> {
        self.document
            .components
            .iter()
            .map(|component| match &component.library_cell {
                _ if component.source_symbol().is_some() => component
                    .source_symbol()
                    .map(|symbol| body_ink(symbol.document(), component))
                    .unwrap_or_default(),
                _ if component.kind != ComponentType::CellInstance => native_ink(component),
                Some(binding) => self
                    .cells
                    .iter()
                    .find(|cell| cell.cell == binding.cell)
                    .map(|cell| body_ink(&cell.symbol, component))
                    .unwrap_or_default(),
                None => Vec::new(),
            })
            .collect()
    }
}

/// Places for pins that must touch nothing, near the middle of the drawn
/// pins: each half a grid step off the grid on both axes, where no wire of a
/// drawing on its tool's grid can run, off every drawn pin, and
/// [`LABEL_CLEARANCE`] clear of the symbol's own `lettering`, where the
/// terminal's mark would stand on the text.
pub(super) fn unconnected_pin_points<'a>(
    drawn: &'a [Point],
    lettering: &'a [LayoutRect],
) -> impl Iterator<Item = Point> + 'a {
    let middle = |values: Vec<i32>| {
        let (low, high) = (
            values.iter().copied().min().unwrap_or_default(),
            values.iter().copied().max().unwrap_or_default(),
        );
        ((low + high) / 2).div_euclid(GRID) * GRID + GRID / 2
    };
    let x = middle(drawn.iter().map(|point| point.x).collect());
    let y = middle(drawn.iter().map(|point| point.y).collect());
    let lettered = |point: &Point| {
        let (x, y) = (point.x as f32, point.y as f32);
        lettering.iter().any(|text| {
            x > text.min.x - LABEL_CLEARANCE
                && x < text.max.x + LABEL_CLEARANCE
                && y > text.min.y - LABEL_CLEARANCE
                && y < text.max.y + LABEL_CLEARANCE
        })
    };
    (0..)
        .map(move |step| Point::new(x + GRID * step, y))
        .filter(move |point| !drawn.contains(point) && !lettered(point))
}
