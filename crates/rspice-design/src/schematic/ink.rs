//! What a schematic sheet inks, in world units, for a text put on it to
//! keep off: every part's drawing, leads and pin names, its own name and
//! value, wires, buses and their taps, junctions, net names with their tabs
//! and supply symbols, notes, drawn shapes and probes.
//!
//! The shapes come from the same geometry the canvas and the printed page
//! draw, so what is judged clear here is seen clear there. A text is judged
//! by its box, estimated wide enough for the faces it is set in.

use rspice_design_model::Point;

use super::bus::{Bus, BusTap};
use super::bus_route::bus_tap_route_points;
use super::component::Component;
use super::component_display::SchematicParameterLabelVisibility;
use super::component_type::ComponentType;
use super::design_note::{DESIGN_NOTE_TEXT_OFFSET_WORLD, DesignNote};
use super::documentation_shape::{DocumentationShape, DocumentationShapeGeometry, arc_parameters};
use super::drawing_metrics::{
    BUS_WIDTH_WORLD, JUNCTION_RADIUS_WORLD, NO_CONNECT_HALF_WORLD, OPEN_PIN_SIDE_WORLD,
    SYMBOL_WIDTH_WORLD,
};
use super::label_layout::{
    INSTANCE_NAME_WORLD, INSTANCE_VALUE_WORLD, LayoutPoint, LayoutRect, PlacedText,
    SMALL_TEXT_WORLD, TextEdge, ValueClass, bus_declaration_placement, instance_text_placement,
    instance_value_class, net_label_flag, net_label_layout, supply_glyph_rect, tap_slice_placement,
    text_box,
};
use super::label_position::InstanceText;
use super::net_label::NetLabel;
use super::probe::SchematicProbe;
use super::value_label::{cell_instance_value, value_pieces};
use crate::resolved_symbol::{ResolvedCellSymbol, ResolvedSymbolSource};
use crate::symbol::{SymbolDocument, SymbolShape, arrow_corners, symbol_text_hang};
#[cfg(feature = "symbol-artwork")]
use crate::symbol_artwork::{PlacedRun, Symbol, SymbolLibrary};
use crate::symbol_generation::GENERATED_PIN_LABEL_SIZE;

/// How far a symbol's stroke inks either side of its line.
const STROKE_HALF_WIDTH: f32 = SYMBOL_WIDTH_WORLD / 2.0;

pub(crate) fn overlaps(a: LayoutRect, b: LayoutRect) -> bool {
    a.min.x < b.max.x && b.min.x < a.max.x && a.min.y < b.max.y && b.min.y < a.max.y
}

/// `area` with `by` more on every side.
pub(super) const fn grown(area: LayoutRect, by: f32) -> LayoutRect {
    LayoutRect {
        min: LayoutPoint::new(area.min.x - by, area.min.y - by),
        max: LayoutPoint::new(area.max.x + by, area.max.y + by),
    }
}

/// `area` with `by` more before and after it.
pub(super) const fn wider(area: LayoutRect, by: f32) -> LayoutRect {
    LayoutRect {
        min: LayoutPoint::new(area.min.x - by, area.min.y),
        max: LayoutPoint::new(area.max.x + by, area.max.y),
    }
}

/// `area` with `by` more above and below it.
pub(super) const fn taller(area: LayoutRect, by: f32) -> LayoutRect {
    LayoutRect {
        min: LayoutPoint::new(area.min.x, area.min.y - by),
        max: LayoutPoint::new(area.max.x, area.max.y + by),
    }
}

/// What a body draws, for a text to keep off: a box it fills, the box of
/// what it letters, or a stroke from end to end.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Ink {
    Area(LayoutRect),
    Letters(LayoutRect),
    Stroke(LayoutPoint, LayoutPoint),
}

impl Ink {
    /// Whether this ink reaches into `text`'s box; a stroke inks its drawn
    /// width.
    pub(crate) fn meets(self, text: LayoutRect) -> bool {
        match self {
            Self::Area(area) | Self::Letters(area) => overlaps(text, area),
            Self::Stroke(start, end) => stroke_within(start, end, widened(text)).is_some(),
        }
    }

    /// How much of `text`'s box this ink covers: nothing where it does not
    /// meet it, and for a stroke the strip its line runs through the box.
    pub(super) fn covers(self, text: LayoutRect) -> f32 {
        match self {
            Self::Area(area) | Self::Letters(area) if overlaps(text, area) => {
                (text.max.x.min(area.max.x) - text.min.x.max(area.min.x))
                    * (text.max.y.min(area.max.y) - text.min.y.max(area.min.y))
            }
            Self::Area(_) | Self::Letters(_) => 0.0,
            Self::Stroke(start, end) => {
                stroke_within(start, end, widened(text)).map_or(0.0, |(from, to)| {
                    let length = (end.x - start.x).hypot(end.y - start.y);
                    (to - from) * length * 2.0 * STROKE_HALF_WIDTH
                })
            }
        }
    }

    /// The box this ink stands in, a stroke's width included.
    pub(super) fn bounds(self) -> LayoutRect {
        match self {
            Self::Area(area) | Self::Letters(area) => area,
            Self::Stroke(start, end) => widened(joined(
                LayoutRect {
                    min: start,
                    max: start,
                },
                LayoutRect { min: end, max: end },
            )),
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
    ink.extend(artwork_name_boxes(component).into_iter().map(Ink::Letters));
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
    ink.extend(placed_letter_boxes(component, symbol).map(Ink::Letters));
    ink
}

/// The boxes of what `symbol`, the catalog artwork `component` draws, letters.
#[cfg(feature = "symbol-artwork")]
fn placed_letter_boxes(
    component: &Component,
    symbol: &Symbol,
) -> impl Iterator<Item = LayoutRect> + use<> {
    let (width, height) = component.artwork_dimensions();
    let (x, y) = (component.pos.x as f32, component.pos.y as f32);
    symbol
        .placed_letters(
            width as f32,
            height as f32,
            component.rotation.degrees(),
            component.mirror_h,
            component.mirror_v,
        )
        .into_iter()
        .map(move |letters| {
            let mut placed = letters.placed;
            placed.anchor = LayoutPoint::new(placed.anchor.x + x, placed.anchor.y + y);
            text_box(placed, &letters.text, letters.size)
        })
}

/// The boxes of what `component`'s catalog artwork letters: a thermistor's
/// temperature sign, a gate's function.
#[cfg(feature = "symbol-artwork")]
pub(super) fn artwork_letter_boxes(component: &Component) -> Vec<LayoutRect> {
    component
        .builtin_artwork()
        .and_then(|asset| SymbolLibrary::embedded()?.get_asset(asset))
        .map(|symbol| placed_letter_boxes(component, symbol).collect())
        .unwrap_or_default()
}

#[cfg(not(feature = "symbol-artwork"))]
pub(super) fn artwork_letter_boxes(_: &Component) -> Vec<LayoutRect> {
    Vec::new()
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
                let reading = component.symbol_text_reading(document, *rotation);
                let (horizontal, vertical) = symbol_text_hang(placement, reading);
                let placed = PlacedText {
                    anchor: at(symbol.effective_point(*anchor)),
                    horizontal,
                    vertical,
                    upward: reading
                        == rspice_design_model::symbol_geometry::SymbolTextRotation::R90,
                };
                let text = component.symbol_text(text);
                ink.push(Ink::Letters(text_box(placed, &text, size.height() as f32)));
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
        let hang = component.pin_name_hang(document, pin);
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
        ink.push(Ink::Letters(text_box(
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

/// The part of the stroke from `start` to `end` inside `text`'s box, as
/// fractions of its length: what clipping it to the box, edge by edge,
/// leaves of it. `None` where it leaves nothing.
fn stroke_within(start: LayoutPoint, end: LayoutPoint, text: LayoutRect) -> Option<(f32, f32)> {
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
                return None;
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
            return None;
        }
    }
    Some((from, to))
}

/// The box a part RSpice draws natively stands in: its symbol's extent,
/// turned with it, about its position.
pub(super) fn native_body(component: &Component) -> LayoutRect {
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

/// The symbol whose anchors `component`'s name and value stand at, as the
/// canvas draws the part; `None` for a part the shared layout letters clear
/// of its body. `resolved` gives the symbol a library cell instance is drawn
/// with.
pub fn lettering_symbol<'a>(
    component: &'a Component,
    resolved: impl FnOnce() -> Option<&'a ResolvedCellSymbol>,
) -> Option<&'a ResolvedCellSymbol> {
    if !component.is_drawn_from_a_symbol_document() {
        return None;
    }
    // A built-in artwork letters its texts as a catalog part does.
    if component.source_symbol().is_none() && component.builtin_artwork().is_some() {
        return None;
    }
    component
        .source_symbol()
        .or_else(|| {
            (component.kind == ComponentType::CellInstance)
                .then(resolved)
                .flatten()
        })
        .filter(|symbol| symbol.source() == ResolvedSymbolSource::Authored)
}

/// The box `component`'s `text` takes on the sheet in world units, and its
/// type size, while `labels` shows it; `None` for a text that is not drawn. A
/// value lettered in an imported drawing's own pieces is not one text, and
/// is left to its part. `symbol` is the part's [`lettering_symbol`], and
/// `value_label` reads the value a part without one letters.
pub fn lettered_box<L: AsRef<str>>(
    component: &Component,
    symbol: Option<&ResolvedCellSymbol>,
    labels: SchematicParameterLabelVisibility,
    text: InstanceText,
    value_label: impl FnOnce(&Component) -> L,
) -> Option<(LayoutRect, f32)> {
    let symbol = symbol.map(ResolvedCellSymbol::document);
    if symbol.is_none()
        && (component.kind == ComponentType::Ground
            || labels == SchematicParameterLabelVisibility::Hidden)
    {
        return None;
    }
    let boxed = |lettering: &str, size: f32| {
        (!lettering.trim().is_empty()).then(|| {
            let placed = instance_text_placement(component, symbol, text);
            (text_box(placed, lettering, size), size)
        })
    };
    match text {
        InstanceText::Name => {
            let shown = component.display_mode.show_name(labels)
                && !symbol.is_some_and(|document| document.name_hidden);
            shown
                .then(|| {
                    boxed(
                        &component.name,
                        component.name_label_pos.size_world(INSTANCE_NAME_WORLD),
                    )
                })
                .flatten()
        }
        InstanceText::Value => {
            let shown = component.display_mode.show_value(labels)
                && !symbol.is_some_and(|document| document.value_hidden);
            if !shown {
                return None;
            }
            let class = instance_value_class(component);
            if value_pieces(component).is_some() && (symbol.is_some() || class == ValueClass::Value)
            {
                return None;
            }
            let size = match class {
                ValueClass::NetName if symbol.is_none() => class.size_world(),
                _ => component.value_label_pos.size_world(INSTANCE_VALUE_WORLD),
            };
            if symbol.is_some() {
                boxed(&cell_instance_value(component), size)
            } else {
                boxed(value_label(component).as_ref(), size)
            }
        }
    }
}

/// The boxes `component`'s name and value take on the sheet in world units
/// while `labels` shows them: a box a text, or a box a piece of a value an
/// imported drawing lettered in several. `symbol` and `value_label` are
/// [`lettered_box`]'s.
pub fn lettering_boxes<L: AsRef<str>>(
    component: &Component,
    symbol: Option<&ResolvedCellSymbol>,
    labels: SchematicParameterLabelVisibility,
    value_label: impl Fn(&Component) -> L,
) -> Vec<LayoutRect> {
    let mut boxes = [InstanceText::Name, InstanceText::Value]
        .into_iter()
        .filter_map(|text| lettered_box(component, symbol, labels, text, &value_label))
        .map(|(rect, _)| rect)
        .collect::<Vec<_>>();
    if let Some(pieces) = value_pieces(component) {
        let shown = component.display_mode.show_value(labels)
            && match symbol {
                Some(symbol) => !symbol.document().value_hidden,
                None => instance_value_class(component) == ValueClass::Value,
            };
        if shown {
            let origin = LayoutPoint::new(component.pos.x as f32, component.pos.y as f32);
            boxes.extend(
                pieces
                    .iter()
                    .filter(|piece| !piece.text.trim().is_empty())
                    .filter_map(|piece| {
                        let placed = piece.position.placed_text(origin, 1.0)?;
                        Some(text_box(placed, &piece.text, piece.size_world()))
                    }),
            );
        }
    }
    boxes
}

/// The boxes a net label's name and supply symbol take, or its flag, name
/// and all.
pub(crate) fn net_label_boxes(label: &NetLabel) -> Vec<LayoutRect> {
    let layout = net_label_layout(label);
    let flag = net_label_flag(label).map(|flag| flag.bounds());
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
    [flag.or(Some(name)), supply_glyph_rect(label)]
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

/// The ink of a wire through `points`.
pub(super) fn wire_ink(points: &[Point]) -> Vec<Ink> {
    points
        .windows(2)
        .map(|run| Ink::Stroke(world(run[0]), world(run[1])))
        .collect()
}

/// Reserve the full bus band and the declaration alongside its route.
pub(super) fn bus_ink(bus: &Bus) -> Vec<Ink> {
    let half = BUS_WIDTH_WORLD / 2.0;
    let mut ink = Vec::new();
    for run in bus.points.windows(2) {
        let (start, end) = (world(run[0]), world(run[1]));
        if start.x == end.x || start.y == end.y {
            ink.push(Ink::Area(joined(square(start, half), square(end, half))));
            continue;
        }
        let length = (end.x - start.x).hypot(end.y - start.y);
        if length > 0.0 {
            // Sample the band at its axis and outside edges.
            let across = (
                (start.y - end.y) / length * half,
                (end.x - start.x) / length * half,
            );
            ink.extend([-1.0, 0.0, 1.0].map(|side| {
                let edge = |at: LayoutPoint| {
                    LayoutPoint::new(at.x + across.0 * side, at.y + across.1 * side)
                };
                Ink::Stroke(edge(start), edge(end))
            }));
        }
    }
    if let (Some(title), Some(declaration)) = (bus_title(bus), &bus.declaration) {
        ink.push(Ink::Letters(title));
        let width = declaration.width().to_string();
        for mark in super::label_layout::bus_width_marks(bus, title, &width) {
            ink.push(Ink::Stroke(mark.slash[0], mark.slash[1]));
            ink.push(Ink::Letters(text_box(
                mark.number,
                &width,
                SMALL_TEXT_WORLD,
            )));
        }
    }
    ink
}

pub(super) fn bus_title(bus: &Bus) -> Option<LayoutRect> {
    Some(text_box(
        bus_declaration_placement(bus)?,
        &bus.declaration.as_ref()?.to_string(),
        SMALL_TEXT_WORLD,
    ))
}

/// The ink of a bus tap: its run from the bus, and the signals it takes
/// beside its end.
pub(super) fn tap_ink(tap: &BusTap) -> Vec<Ink> {
    let mut ink = wire_ink(&bus_tap_route_points(tap));
    ink.push(Ink::Area(text_box(
        tap_slice_placement(tap),
        &tap.slice.to_string(),
        SMALL_TEXT_WORLD,
    )));
    ink
}

/// The ink of a junction's dot.
pub(super) fn junction_ink(at: Point) -> Ink {
    Ink::Area(square(world(at), JUNCTION_RADIUS_WORLD))
}

/// The ink of what a part's pins are marked with: the square on one left
/// open, or the cross on one meant to be.
pub(super) fn pin_mark_ink(
    component: &Component,
    symbol: Option<&ResolvedCellSymbol>,
) -> impl Iterator<Item = Ink> {
    let marked = component.has_no_connects();
    component
        .terminal_positions_resolved(symbol)
        .into_iter()
        .map(move |(pin, at)| {
            let half = if marked && component.is_no_connect(&pin) {
                NO_CONNECT_HALF_WORLD
            } else {
                OPEN_PIN_SIDE_WORLD / 2.0
            };
            Ink::Area(square(world(at), half))
        })
}

/// The ink of a drawn shape's outline.
pub(super) fn shape_ink(shape: &DocumentationShape) -> Vec<Ink> {
    let outline = |points: &[Point]| {
        let mut ink = wire_ink(points);
        if let [first, .., last] = points {
            ink.push(Ink::Stroke(world(*last), world(*first)));
        }
        ink
    };
    match &shape.geometry {
        DocumentationShapeGeometry::Rectangle { first, opposite } => {
            outline(&crate::symbol::rectangle_corners(*first, *opposite))
        }
        DocumentationShapeGeometry::Line { start, end } => wire_ink(&[*start, *end]),
        DocumentationShapeGeometry::Polygon { points } => outline(points),
        DocumentationShapeGeometry::Arc {
            start,
            through,
            end,
        } => {
            const PIECES: u32 = 24;
            let Some((x, y, radius, from, sweep)) = arc_parameters(*start, *through, *end) else {
                return wire_ink(&[*start, *through, *end]);
            };
            let at = |piece: u32| {
                let angle = from + sweep * f64::from(piece) / f64::from(PIECES);
                LayoutPoint::new(
                    (x + radius * angle.cos()) as f32,
                    (y + radius * angle.sin()) as f32,
                )
            };
            (0..PIECES)
                .map(|piece| Ink::Stroke(at(piece), at(piece + 1)))
                .collect()
        }
    }
}

/// The ink of a probe: its dot, its stem and its name's tag.
pub(super) fn probe_ink(probe: &SchematicProbe) -> Vec<Ink> {
    const DOT: f32 = 2.5;
    let at = probe.position;
    vec![
        Ink::Area(square(world(at), DOT)),
        Ink::Stroke(world(at), world(at + probe.flag_stem)),
        Ink::Area(probe.flag_tag(probe.reference.chars().count())),
    ]
}

fn world(point: Point) -> LayoutPoint {
    LayoutPoint::new(point.x as f32, point.y as f32)
}
