//! What a schematic sheet inks, in world units, for a text put on it to
//! keep off: every part's drawing, leads and pin names, its own name and
//! value, net names with their tabs and supply symbols, notes and probes.
//!
//! The shapes come from the same geometry the canvas and the printed page
//! draw, so what is judged clear here is seen clear there. A text is judged
//! by its box, estimated wide enough for the faces it is set in.

use rspice_design_model::Point;

use super::component::Component;
use super::component_display::SchematicParameterLabelVisibility;
use super::component_type::ComponentType;
use super::design_note::{DESIGN_NOTE_TEXT_OFFSET_WORLD, DesignNote};
use super::drawing_metrics::SYMBOL_WIDTH_WORLD;
use super::label_layout::{
    INSTANCE_NAME_WORLD, INSTANCE_VALUE_WORLD, LayoutPoint, LayoutRect, PlacedText, TextEdge,
    instance_label_layout, net_label_layout, supply_glyph_rect, text_box,
};
use super::net_label::NetLabel;
use super::value_label::{component_value_label, value_pieces};
use crate::resolved_symbol::ResolvedCellSymbol;
use crate::symbol::{SymbolDocument, SymbolShape, arrow_corners, symbol_text_hang};
#[cfg(feature = "symbol-artwork")]
use crate::symbol_artwork::{PlacedRun, SymbolLibrary};
use crate::symbol_generation::GENERATED_PIN_LABEL_SIZE;

/// How far a symbol's stroke inks either side of its line.
const STROKE_HALF_WIDTH: f32 = SYMBOL_WIDTH_WORLD / 2.0;

pub(crate) fn overlaps(a: LayoutRect, b: LayoutRect) -> bool {
    a.min.x < b.max.x && b.min.x < a.max.x && a.min.y < b.max.y && b.min.y < a.max.y
}

/// What a body draws, for a text to keep off: a box it fills, or a
/// stroke from end to end.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Ink {
    Area(LayoutRect),
    Stroke(LayoutPoint, LayoutPoint),
}

impl Ink {
    /// Whether this ink reaches into `text`'s box; a stroke inks its drawn
    /// width.
    pub(crate) fn meets(self, text: LayoutRect) -> bool {
        match self {
            Self::Area(area) => overlaps(text, area),
            Self::Stroke(start, end) => stroke_meets(start, end, widened(text)),
        }
    }
}

/// Everything `component` draws but its own name and value: its body, its
/// leads and the names of its pins. `symbol` is the symbol a library cell
/// instance is drawn with, as the canvas resolves it.
pub(crate) fn part_ink(component: &Component, symbol: Option<&ResolvedCellSymbol>) -> Vec<Ink> {
    if !component.is_drawn_from_a_symbol_document() {
        return native_ink(component);
    }
    if component.source_symbol().is_none()
        && let Some(asset) = component.builtin_artwork()
    {
        return builtin_ink(component, asset);
    }
    match component.source_symbol().or(symbol) {
        Some(symbol) => symbol_ink(component, symbol),
        None => vec![Ink::Area(native_body(component))],
    }
}

/// The ink of a built-in drawn from catalog artwork: the artwork and its
/// lettering, the leads that carry it out to its terminals, and the
/// terminals it names.
fn builtin_ink(component: &Component, asset: &str) -> Vec<Ink> {
    let mut ink = asset_ink(component, asset);
    let at = |point: Point| world_point(component, point);
    ink.extend(
        component
            .artwork_lead_extensions()
            .into_iter()
            .map(|(edge, terminal)| Ink::Stroke(at(edge), at(terminal))),
    );
    ink.extend(artwork_name_boxes(component).into_iter().map(Ink::Area));
    ink
}

/// The boxes the names a device glyph letters beside its terminals take.
pub(crate) fn artwork_name_boxes(component: &Component) -> Vec<LayoutRect> {
    component
        .artwork_terminal_names()
        .into_iter()
        .map(|name| {
            let (horizontal, vertical, upward) = component.artwork_name_setting(name.reach);
            let placed = PlacedText {
                anchor: world_point(component, name.at),
                horizontal,
                vertical,
                upward,
            };
            text_box(placed, &name.text, GENERATED_PIN_LABEL_SIZE)
        })
        .collect()
}

#[cfg(feature = "symbol-artwork")]
fn asset_ink(component: &Component, asset: &str) -> Vec<Ink> {
    let Some(symbol) = SymbolLibrary::embedded().and_then(|library| library.get_asset(asset))
    else {
        return vec![Ink::Area(native_body(component))];
    };
    let (width, height) = component.artwork_dimensions();
    let (width, height) = (width as f32, height as f32);
    let turn = component.rotation.degrees();
    let (mirror_h, mirror_v) = (component.mirror_h, component.mirror_v);
    let mut ink = artwork_ink(
        component,
        &symbol.placed_runs(width, height, turn, mirror_h, mirror_v),
    );
    let (x, y) = (component.pos.x as f32, component.pos.y as f32);
    ink.extend(
        symbol
            .placed_letters(width, height, turn, mirror_h, mirror_v)
            .into_iter()
            .map(|letters| {
                let mut placed = letters.placed;
                placed.anchor = LayoutPoint::new(placed.anchor.x + x, placed.anchor.y + y);
                Ink::Area(text_box(placed, &letters.text, letters.size))
            }),
    );
    ink
}

#[cfg(not(feature = "symbol-artwork"))]
fn asset_ink(component: &Component, _: &str) -> Vec<Ink> {
    vec![Ink::Area(native_body(component))]
}

/// The ink of a part drawn from a symbol document: its body and what the
/// body letters, and each pin's lead, marks and name.
fn symbol_ink(component: &Component, symbol: &ResolvedCellSymbol) -> Vec<Ink> {
    let document = symbol.document();
    let at = |point: Point| world_point(component, point);
    let mut ink = body_ink(document, component);
    for shape in &document.body {
        match shape {
            SymbolShape::Arrow {
                tip,
                rotation_quarters,
            } => ink.extend(
                bounds(
                    arrow_corners(*tip, *rotation_quarters)
                        .into_iter()
                        .map(|corner| at(symbol.effective_point(corner))),
                )
                .map(Ink::Area),
            ),
            SymbolShape::Text {
                anchor,
                text,
                size,
                align,
                rotation,
            } => {
                let placement =
                    align.placement(*rotation, |point| component.transform_point(point));
                let (horizontal, vertical) = symbol_text_hang(placement, *rotation);
                let placed = PlacedText {
                    anchor: at(symbol.effective_point(*anchor)),
                    horizontal,
                    vertical,
                    upward: *rotation
                        == rspice_design_model::symbol_geometry::SymbolTextRotation::R90,
                };
                ink.push(Ink::Area(text_box(placed, text, size.height() as f32)));
            }
            _ => {}
        }
    }
    for pin in symbol.connectable_pins() {
        let drawing = symbol.pin_drawing(pin);
        if let Some((tip, inner)) = drawing.lead {
            ink.push(Ink::Stroke(at(tip), at(inner)));
        }
        if let Some((center, radius)) = drawing.bubble {
            ink.push(Ink::Area(square(at(center), radius as f32)));
        }
        if let Some([from, point, to]) = drawing.wedge {
            ink.push(Ink::Stroke(at(from), at(point)));
            ink.push(Ink::Stroke(at(point), at(to)));
        }
        if pin.name_hidden || pin.name.is_empty() {
            continue;
        }
        let hang = component.pin_name_hang(pin);
        let placed = PlacedText {
            anchor: at(symbol.pin_label_anchor(pin)),
            horizontal: hang.horizontal,
            vertical: hang.vertical,
            upward: hang.upward,
        };
        let name = if document.pin_name_size.is_some() {
            pin.name.clone()
        } else {
            crate::symbol_generation::fit_pin_name(&pin.name)
        };
        ink.push(Ink::Area(text_box(
            placed,
            &name,
            document.pin_name_world(),
        )));
    }
    ink
}

/// Where a point of `component`'s own drawing stands on the sheet.
fn world_point(component: &Component, point: Point) -> LayoutPoint {
    let point = component.pos + component.transform_point(point);
    LayoutPoint::new(point.x as f32, point.y as f32)
}

/// The box `points` span; `None` for no points.
pub(crate) fn bounds(points: impl IntoIterator<Item = LayoutPoint>) -> Option<LayoutRect> {
    points
        .into_iter()
        .map(|point| LayoutRect {
            min: point,
            max: point,
        })
        .reduce(joined)
}

/// The box that holds both.
pub(crate) fn joined(a: LayoutRect, b: LayoutRect) -> LayoutRect {
    LayoutRect {
        min: LayoutPoint::new(a.min.x.min(b.min.x), a.min.y.min(b.min.y)),
        max: LayoutPoint::new(a.max.x.max(b.max.x), a.max.y.max(b.max.y)),
    }
}

fn square(center: LayoutPoint, half: f32) -> LayoutRect {
    LayoutRect {
        min: LayoutPoint::new(center.x - half, center.y - half),
        max: LayoutPoint::new(center.x + half, center.y + half),
    }
}

/// The ink of a placed part's drawn body, in world units: each straight run
/// of its lines, and each circle or arc as the box around it.
pub(crate) fn body_ink(symbol: &SymbolDocument, component: &Component) -> Vec<Ink> {
    let at = |point: Point| world_point(component, point - symbol.origin);
    let mut ink = Vec::new();
    for shape in &symbol.body {
        match shape {
            SymbolShape::Polyline { points, closed, .. } => {
                let ends = points.iter().copied().map(at).collect::<Vec<_>>();
                ink.extend(ends.windows(2).map(|run| Ink::Stroke(run[0], run[1])));
                if let (true, [first, .., last]) = (*closed, ends.as_slice()) {
                    ink.push(Ink::Stroke(*last, *first));
                }
            }
            SymbolShape::Rectangle { min, max, .. } => {
                let corners = crate::symbol::rectangle_corners(*min, *max).map(at);
                ink.extend(
                    (0..4).map(|index| Ink::Stroke(corners[index], corners[(index + 1) % 4])),
                );
            }
            SymbolShape::Circle { center, radius, .. }
            | SymbolShape::Dot { center, radius }
            | SymbolShape::Arc { center, radius, .. } => {
                let (center, radius) = (at(*center), *radius as f32);
                ink.push(Ink::Area(square(center, radius)));
            }
            SymbolShape::Curve { curve, .. } => {
                let ends = curve
                    .placed(
                        component.pos + component.transform_point(Point::origin() - symbol.origin),
                        component.transform_point(Point::new(1, 0))
                            - component.transform_point(Point::origin()),
                        component.transform_point(Point::new(0, 1))
                            - component.transform_point(Point::origin()),
                    )
                    .tessellated(1.0)
                    .into_iter()
                    .map(|[x, y]| LayoutPoint::new(x as f32, y as f32))
                    .collect::<Vec<_>>();
                ink.extend(ends.windows(2).map(|run| Ink::Stroke(run[0], run[1])));
            }
            SymbolShape::Arrow { .. } | SymbolShape::Text { .. } | SymbolShape::Label { .. } => {}
        }
    }
    ink
}

/// `text`'s box grown by a stroke's half width on every side: a stroke's
/// line within it inks the text.
fn widened(text: LayoutRect) -> LayoutRect {
    LayoutRect {
        min: LayoutPoint::new(
            text.min.x - STROKE_HALF_WIDTH,
            text.min.y - STROKE_HALF_WIDTH,
        ),
        max: LayoutPoint::new(
            text.max.x + STROKE_HALF_WIDTH,
            text.max.y + STROKE_HALF_WIDTH,
        ),
    }
}

/// Whether the stroke from `start` to `end` passes through `text`'s box:
/// the stroke clipped to the box, edge by edge, leaves something.
fn stroke_meets(start: LayoutPoint, end: LayoutPoint, text: LayoutRect) -> bool {
    let (across, down) = (end.x - start.x, end.y - start.y);
    let (mut from, mut to) = (0.0_f32, 1.0_f32);
    for (step, room) in [
        (-across, start.x - text.min.x),
        (across, text.max.x - start.x),
        (-down, start.y - text.min.y),
        (down, text.max.y - start.y),
    ] {
        if step == 0.0 {
            if room <= 0.0 {
                return false;
            }
            continue;
        }
        let at = room / step;
        if step < 0.0 {
            from = from.max(at);
        } else {
            to = to.min(at);
        }
        if from >= to {
            return false;
        }
    }
    true
}

/// The box a part RSpice draws natively stands in: its symbol's extent,
/// turned with it, about its position.
fn native_body(component: &Component) -> LayoutRect {
    let (width, height) = component.symbol_dimensions();
    let (width, height) = if component.rotation.is_vertical() {
        (height, width)
    } else {
        (width, height)
    };
    let (x, y) = (component.pos.x as f32, component.pos.y as f32);
    let (half_width, half_height) = (width as f32 * 0.5, height as f32 * 0.5);
    LayoutRect {
        min: LayoutPoint::new(x - half_width, y - half_height),
        max: LayoutPoint::new(x + half_width, y + half_height),
    }
}

/// The ink of a part RSpice draws with its own artwork, in world units,
/// as the canvas draws it; its symbol's box when the artwork is not built
/// in or has no symbol for it.
#[cfg(feature = "symbol-artwork")]
pub(crate) fn native_ink(component: &Component) -> Vec<Ink> {
    match SymbolLibrary::embedded().and_then(|library| library.placed_artwork(component)) {
        Some(runs) => artwork_ink(component, &runs),
        None => vec![Ink::Area(native_body(component))],
    }
}

/// The ink of a part RSpice draws with its own artwork: its symbol's box,
/// when the artwork is not built in.
#[cfg(not(feature = "symbol-artwork"))]
pub(crate) fn native_ink(component: &Component) -> Vec<Ink> {
    vec![Ink::Area(native_body(component))]
}

/// The ink of artwork placed for `component`: each straight piece of its
/// strokes and the box of each shape it fills.
#[cfg(feature = "symbol-artwork")]
fn artwork_ink(component: &Component, runs: &[PlacedRun]) -> Vec<Ink> {
    let (x, y) = (component.pos.x as f32, component.pos.y as f32);
    let mut ink = Vec::new();
    for run in runs {
        let points = run
            .points
            .iter()
            .map(|&(across, down)| LayoutPoint::new(x + across, y + down))
            .collect::<Vec<_>>();
        if run.filled {
            let (mut min, mut max) = (points[0], points[0]);
            for point in &points {
                min = LayoutPoint::new(min.x.min(point.x), min.y.min(point.y));
                max = LayoutPoint::new(max.x.max(point.x), max.y.max(point.y));
            }
            ink.push(Ink::Area(LayoutRect { min, max }));
        } else {
            ink.extend(points.windows(2).map(|run| Ink::Stroke(run[0], run[1])));
        }
    }
    ink
}

/// The boxes a part's shown name and value take where they are placed.
pub(crate) fn lettering_boxes(component: &Component) -> Vec<LayoutRect> {
    let origin = LayoutPoint::new(component.pos.x as f32, component.pos.y as f32);
    let layout = instance_label_layout(origin, 1.0, component);
    let shown = SchematicParameterLabelVisibility::NamesAndValues;
    let mut boxes = Vec::new();
    if component.kind == ComponentType::Ground {
        return boxes;
    }
    if component.display_mode.show_name(shown) && !component.name.trim().is_empty() {
        boxes.push(text_box(
            layout.name,
            &component.name,
            component.name_label_pos.size_world(INSTANCE_NAME_WORLD),
        ));
    }
    if !component.display_mode.show_value(shown) {
        return boxes;
    }
    match value_pieces(component) {
        Some(pieces) => boxes.extend(pieces.iter().filter_map(|piece| {
            let placed = piece.position.placed_text(origin, 1.0)?;
            Some(text_box(placed, &piece.text, piece.size_world()))
        })),
        None => {
            let value = component_value_label(component);
            if !value.trim().is_empty() {
                boxes.push(text_box(
                    layout.value,
                    &value,
                    component.value_label_pos.size_world(INSTANCE_VALUE_WORLD),
                ));
            }
        }
    }
    boxes
}

/// The boxes a net label's name, connector tab and supply symbol take.
pub(crate) fn net_label_boxes(label: &NetLabel) -> Vec<LayoutRect> {
    let layout = net_label_layout(label);
    let name = text_box(
        PlacedText {
            anchor: layout.corner,
            horizontal: TextEdge::Start,
            vertical: TextEdge::End,
            upward: layout.upward,
        },
        layout.name,
        layout.font_size,
    );
    [
        Some(name),
        layout.tab.map(|(tab, _)| tab),
        supply_glyph_rect(label),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The box a note's words take with its anchor at `pos`.
pub(crate) fn note_box(note: &DesignNote, pos: Point) -> LayoutRect {
    if let Some(lettering) = note.lettering {
        let drawn = note.lettered_box(lettering, &note.text);
        let (x, y) = ((pos.x - note.pos.x) as f32, (pos.y - note.pos.y) as f32);
        return LayoutRect {
            min: LayoutPoint::new(drawn.min.x + x, drawn.min.y + y),
            max: LayoutPoint::new(drawn.max.x + x, drawn.max.y + y),
        };
    }
    let (width, height) = note.text_extent_world(&note.text);
    let (offset_x, offset_y) = DESIGN_NOTE_TEXT_OFFSET_WORLD;
    let (x, y) = (pos.x as f32 + offset_x, pos.y as f32 + offset_y);
    LayoutRect {
        min: LayoutPoint::new(x, y),
        max: LayoutPoint::new(x + width, y + height),
    }
}
