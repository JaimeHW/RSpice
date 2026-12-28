//! Drawing a resolved symbol.
//!
//! Paints a symbol document once its body and pins have been resolved against
//! the instance that uses it.
//!
//! Authored text is one of the body's shapes, so it is drawn and measured
//! beside the artwork it letters rather than in a pass of its own.
//! Its anchor moves with the instance; its glyphs stay upright, because a
//! label nobody can read is worth less than one in the wrong corner.

use egui::{Align2, Color32, Painter, Pos2, Shape, Stroke, vec2};

use super::lod;
use super::symbol_style::{broken_outline, inside_color, paint_fill, styled_stroke};
use crate::symbols::PinLeads;
use rspice_design::{
    resolved_symbol::{ResolvedCellSymbol, ResolvedSymbolPin},
    schematic::{
        component::Component,
        component_display::SchematicParameterLabelVisibility,
        label_layout::{self, LayoutPoint},
        label_position::LabelPosition,
        value_label::{cell_instance_value as instance_value, value_pieces},
    },
    symbol::{
        SymbolCurve, SymbolDash, SymbolDocument, SymbolFill, SymbolShape, SymbolStyle,
        SymbolTextAlign, SymbolTextPlacement, SymbolTextRotation, arrow_corners, rectangle_corners,
        symbol_label_text, symbol_text_bounds, symbol_text_hang,
    },
    symbol_generation::fit_pin_name,
};
use rspice_design_model::Point;
use rspice_ui_kit::{palette::Palette, tokens::Tokens};

pub fn draw_resolved_symbol(
    painter: &Painter,
    origin: Pos2,
    scale: f32,
    component: &Component,
    symbol: &ResolvedCellSymbol,
    stroke: Stroke,
) {
    draw_resolved_symbol_with_visibility(
        painter,
        origin,
        scale,
        component,
        symbol,
        stroke,
        SchematicParameterLabelVisibility::NamesAndValues,
        &Tokens::get(painter.ctx()).color,
        &PinLeads::NONE,
    );
}

#[expect(
    clippy::too_many_arguments,
    reason = "Independent canvas transform, resolved symbol, and paint inputs."
)]
pub fn draw_resolved_symbol_with_visibility(
    painter: &Painter,
    origin: Pos2,
    scale: f32,
    component: &Component,
    symbol: &ResolvedCellSymbol,
    stroke: Stroke,
    parameter_labels: SchematicParameterLabelVisibility,
    palette: &Palette,
    leads: &PinLeads<'_>,
) {
    draw_symbol_body(
        painter,
        origin,
        scale,
        component,
        symbol,
        stroke,
        palette.canvas_bg,
        leads,
    );
    draw_symbol_pins(
        painter, origin, scale, component, symbol, stroke, true, leads,
    );
    draw_symbol_labels(
        painter,
        origin,
        scale,
        component,
        symbol,
        parameter_labels,
        palette,
    );
}

pub fn resolved_symbol_world_bounds(
    component: &Component,
    symbol: &ResolvedCellSymbol,
) -> Option<(Point, Point)> {
    let mut bounds = BoundsAccumulator::default();
    fold_symbol_extent_points(symbol, |point| {
        let world = component.pos + component.transform_point(point);
        bounds.include(world);
    });
    bounds.finish()
}

/// How far apart two items of a symbol's artwork may stand and still be one
/// drawing to point at: three terminal pitches.
const PIECE_GAP: i32 = 60;

/// Whether `component`, drawn by `symbol`, stands at `pos`: within one of
/// the pieces its artwork is drawn in. Most symbols are one piece, their
/// whole extent. A part drawn in units has one at each unit, and the sheet
/// between them is the other parts'.
pub(super) fn resolved_symbol_stands_at(
    component: &Component,
    symbol: &ResolvedCellSymbol,
    pos: Point,
) -> bool {
    let holds = |(min, max): &(Point, Point)| {
        pos.x >= min.x && pos.x <= max.x && pos.y >= min.y && pos.y <= max.y
    };
    let Some(extent) = resolved_symbol_world_bounds(component, symbol) else {
        return false;
    };
    if !holds(&extent) {
        return false;
    }
    let mut items: Vec<BoundsAccumulator> = Vec::new();
    fold_symbol_artwork(symbol, |item, point| {
        if items.len() <= item {
            items.resize_with(item + 1, BoundsAccumulator::default);
        }
        items[item].include(component.pos + component.transform_point(point));
    });
    let near = |a: &(Point, Point), b: &(Point, Point)| {
        a.0.x - PIECE_GAP <= b.1.x
            && b.0.x - PIECE_GAP <= a.1.x
            && a.0.y - PIECE_GAP <= b.1.y
            && b.0.y - PIECE_GAP <= a.1.y
    };
    let mut pieces: Vec<(Point, Point)> = Vec::new();
    for item in items.into_iter().filter_map(BoundsAccumulator::finish) {
        let mut piece = item;
        while let Some(index) = pieces.iter().position(|other| near(other, &piece)) {
            let (min, max) = pieces.swap_remove(index);
            piece = (
                Point::new(min.x.min(piece.0.x), min.y.min(piece.0.y)),
                Point::new(max.x.max(piece.1.x), max.y.max(piece.1.y)),
            );
        }
        pieces.push(piece);
    }
    pieces.len() < 2 || pieces.iter().any(holds)
}

/// The symbol's artwork: every shape shaded with a background first, so the
/// tint lies under every other line, pin and run of lettering the symbol
/// draws, then the rest in the order the symbol keeps them. `ground` is what
/// the canvas shows under the symbol, which a background is a tint over.
#[expect(
    clippy::too_many_arguments,
    reason = "Independent canvas transform, resolved symbol, and paint inputs."
)]
fn draw_symbol_body(
    painter: &Painter,
    origin: Pos2,
    scale: f32,
    component: &Component,
    symbol: &ResolvedCellSymbol,
    stroke: Stroke,
    ground: Color32,
    leads: &PinLeads<'_>,
) {
    let body = &symbol.document().body;
    for index in body_paint_order(symbol.document()) {
        draw_symbol_shape(
            painter,
            origin,
            scale,
            component,
            symbol,
            &body[index],
            stroke,
            ground,
            leads,
        );
    }
}

/// The order a symbol's shapes are painted in, by index: every shape shaded
/// with a background first, so the tint lies under every other line, pin
/// and run of lettering, then the rest in the order the symbol keeps them.
pub(crate) fn body_paint_order(document: &SymbolDocument) -> impl Iterator<Item = usize> + '_ {
    let shaded = |index: &usize| document.body[*index].fill() == SymbolFill::Background;
    (0..document.body.len())
        .filter(shaded)
        .chain((0..document.body.len()).filter(move |index| !shaded(index)))
}

/// One shape of the symbol's artwork in `stroke`, as a placed part draws
/// it. A label letters nothing here: it is lettered with the instance's own
/// values beside its name and value.
#[expect(
    clippy::too_many_arguments,
    reason = "Independent canvas transform, resolved symbol, and paint inputs."
)]
pub(crate) fn draw_symbol_shape(
    painter: &Painter,
    origin: Pos2,
    scale: f32,
    component: &Component,
    symbol: &ResolvedCellSymbol,
    shape: &SymbolShape,
    stroke: Stroke,
    ground: Color32,
    leads: &PinLeads<'_>,
) {
    let style = shape.style().unwrap_or_default();
    let outline = styled_stroke(stroke, style);
    let inside = inside_color(shape.fill(), stroke.color, ground);
    match shape {
        SymbolShape::Polyline { points, closed, .. } => {
            let mut screen_points: Vec<Pos2> = points
                .iter()
                .map(|point| to_screen_symbol(origin, scale, component, symbol, *point))
                .collect();
            screen_points.dedup();
            let closed = *closed && !runs_back(&mut screen_points);
            if closed && screen_points.len() > 2 {
                paint_fill(painter, &screen_points, inside);
                paint_outline(painter, screen_points, true, outline, style, scale);
            } else {
                // A lead is wire, whatever the artwork it runs into.
                let rest = leads.paint_leads(painter, &screen_points, stroke);
                if rest.len() >= 2 {
                    paint_outline(painter, rest.to_vec(), false, outline, style, scale);
                }
            }
        }
        SymbolShape::Rectangle { min, max, .. } => {
            let mut screen_points: Vec<Pos2> = rectangle_corners(*min, *max)
                .into_iter()
                .map(|point| to_screen_symbol(origin, scale, component, symbol, point))
                .collect();
            screen_points.dedup();
            let line = runs_back(&mut screen_points);
            if !line && screen_points.len() > 2 {
                paint_fill(painter, &screen_points, inside);
                paint_outline(painter, screen_points, true, outline, style, scale);
            } else if screen_points.len() == 2 {
                paint_outline(painter, screen_points, false, outline, style, scale);
            }
        }
        SymbolShape::Circle { center, radius, .. } => {
            let middle = to_screen_symbol(origin, scale, component, symbol, *center);
            let reach = *radius as f32 * scale;
            if let Some(inside) = inside {
                painter.circle_filled(middle, reach, inside);
            }
            if style.dash == SymbolDash::Solid {
                painter.circle_stroke(middle, reach, outline);
            } else {
                let ring = SymbolCurve::of_arc(*center, *radius, 0, 360);
                paint_curve(
                    painter, origin, scale, component, symbol, &ring, outline, style,
                );
            }
        }
        SymbolShape::Arc {
            center,
            radius,
            start_degrees,
            sweep_degrees,
            ..
        } => {
            let arc = SymbolCurve::of_arc(*center, *radius, *start_degrees, *sweep_degrees);
            paint_curve(
                painter, origin, scale, component, symbol, &arc, outline, style,
            );
        }
        SymbolShape::Curve { curve, .. } => {
            paint_curve(
                painter, origin, scale, component, symbol, curve, outline, style,
            );
        }
        SymbolShape::Arrow {
            tip,
            rotation_quarters,
        } => {
            let points: Vec<Pos2> = arrow_corners(*tip, *rotation_quarters)
                .into_iter()
                .map(|point| to_screen_symbol(origin, scale, component, symbol, point))
                .collect();
            painter.add(Shape::convex_polygon(points, stroke.color, Stroke::NONE));
        }
        SymbolShape::Dot { center, radius } => {
            painter.circle_filled(
                to_screen_symbol(origin, scale, component, symbol, *center),
                *radius as f32 * scale,
                stroke.color,
            );
        }
        SymbolShape::Text {
            anchor,
            text,
            size,
            align,
            rotation,
        } => {
            let Some(font_size) =
                lod::annotation_size(size.height() as f32, scale, painter.pixels_per_point())
            else {
                return;
            };
            let (align, reading) =
                symbol_text_align(component, symbol.document(), *align, *rotation);
            paint_symbol_text(
                painter,
                to_screen_symbol(origin, scale, component, symbol, *anchor),
                align,
                reading,
                &component.symbol_text(text),
                rspice_ui_kit::theme::mono(font_size, rspice_ui_kit::theme::FontWeight::Regular),
                stroke.color,
            );
        }
        // Lettered with the instance's own values, beside its name and
        // value.
        SymbolShape::Label { .. } => {}
    }
}

/// The symbol's labels lettered with this instance's values, in the type
/// the symbol sets them in and the value's ink. A parameter the instance
/// does not set letters its default; one with neither letters nothing.
fn draw_parameter_labels(
    painter: &Painter,
    origin: Pos2,
    scale: f32,
    component: &Component,
    symbol: &ResolvedCellSymbol,
    color: Color32,
) {
    let mut values = None;
    for shape in &symbol.document().body {
        let SymbolShape::Label {
            parameter,
            default,
            shown: true,
            ..
        } = shape
        else {
            continue;
        };
        let values = values.get_or_insert_with(|| {
            rspice_design::parameters::parse_params_string(&component.params)
        });
        let value = instance_parameter_value(values, parameter, default);
        if value.is_empty() {
            continue;
        }
        if let Some(lettering) = parameter_label_lettering(
            painter.pixels_per_point(),
            origin,
            scale,
            component,
            symbol.document(),
            shape,
            symbol_label_text(parameter, value),
        ) {
            lettering.paint(painter, color);
        }
    }
}

/// The value an instance holding `values` letters for `parameter`: its own,
/// else the label's default.
pub(crate) fn instance_parameter_value<'a>(
    values: &'a std::collections::HashMap<String, String>,
    parameter: &str,
    default: &'a str,
) -> &'a str {
    values
        .get(&parameter.to_lowercase())
        .map_or(default, String::as_str)
}

/// Where and in which type a label `shape` letters `text` on a placed part;
/// `None` for any other shape, and where the zoom letters no label.
pub(crate) fn parameter_label_lettering(
    pixels_per_point: f32,
    origin: Pos2,
    scale: f32,
    component: &Component,
    document: &SymbolDocument,
    shape: &SymbolShape,
    text: String,
) -> Option<Lettering> {
    let SymbolShape::Label {
        anchor,
        size,
        align,
        rotation,
        ..
    } = shape
    else {
        return None;
    };
    let font_size = lod::annotation_size(size.height() as f32, scale, pixels_per_point)?;
    let (align, reading) = symbol_text_align(component, document, *align, *rotation);
    Some(Lettering {
        at: to_screen(origin, scale, component, *anchor - document.origin),
        align,
        upward: reading == SymbolTextRotation::R90,
        text,
        font: rspice_ui_kit::theme::mono(font_size, rspice_ui_kit::theme::FontWeight::Regular),
    })
}

/// A run of lettering as a placed part sets it: where it hangs off its
/// anchor, which way it reads, its text and its type.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Lettering {
    pub(crate) at: Pos2,
    pub(crate) align: Align2,
    /// The run reads upward: `align` then hangs it as its reading runs.
    pub(crate) upward: bool,
    pub(crate) text: String,
    pub(crate) font: egui::FontId,
}

impl Lettering {
    pub(crate) fn paint(&self, painter: &Painter, color: Color32) {
        if self.upward {
            super::drawing::paint_upward_text(
                painter,
                self.at,
                self.align,
                &self.text,
                self.font.clone(),
                color,
            );
        } else {
            rspice_ui_kit::text::paint_text(
                painter,
                self.at,
                self.align,
                &self.text,
                self.font.clone(),
                color,
            );
        }
    }

    /// The box the run covers on screen, by print's measure of its glyphs.
    pub(crate) fn rect(&self) -> egui::Rect {
        let along = rspice_ui_kit::text::printed_width_em(&self.font.family, &self.text) as f32
            * self.font.size;
        let across = self.font.size * label_layout::LINE_BOX_EM;
        if !self.upward {
            return self.align.anchor_size(self.at, vec2(along, across));
        }
        // Read upward, the run's start is at the bottom and its top faces
        // left.
        let [reading, crossing] = self.align.0;
        let flip = |align: egui::Align| match align {
            egui::Align::Min => egui::Align::Max,
            egui::Align::Center => egui::Align::Center,
            egui::Align::Max => egui::Align::Min,
        };
        Align2([crossing, flip(reading)]).anchor_size(self.at, vec2(across, along))
    }
}

/// egui's spelling of where the instance's orientation put a text run of its
/// symbol `document`, and which way the run reads there.
fn symbol_text_align(
    component: &Component,
    document: &SymbolDocument,
    align: SymbolTextAlign,
    rotation: SymbolTextRotation,
) -> (Align2, SymbolTextRotation) {
    let placement = align.placement(rotation, |point| component.transform_point(point));
    let reading = component.symbol_text_reading(document, rotation);
    (text_hang(placement, reading), reading)
}

/// egui's spelling of how a run reading `rotation`'s way hangs off its
/// anchor to land at `placement`: the hang print gives it too.
pub(crate) fn text_hang(placement: SymbolTextPlacement, rotation: SymbolTextRotation) -> Align2 {
    let (horizontal, vertical) = symbol_text_hang(placement, rotation);
    super::drawing::text_align(horizontal, vertical)
}

/// Paints a run of authored glyphs hung off `at` as `hang` says, read left
/// to right or, turned, upward.
pub(crate) fn paint_symbol_text(
    painter: &Painter,
    at: Pos2,
    hang: Align2,
    rotation: SymbolTextRotation,
    text: &str,
    font: egui::FontId,
    color: Color32,
) {
    match rotation {
        SymbolTextRotation::R0 => {
            rspice_ui_kit::text::paint_text(painter, at, hang, text, font, color);
        }
        SymbolTextRotation::R90 => {
            super::drawing::paint_upward_text(painter, at, hang, text, font, color);
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Independent canvas transform, symbol, and paint inputs."
)]
fn draw_symbol_pins(
    painter: &Painter,
    origin: Pos2,
    scale: f32,
    component: &Component,
    symbol: &ResolvedCellSymbol,
    stroke: Stroke,
    named: bool,
    leads: &PinLeads<'_>,
) {
    // Vector leads retain the symbol colour but match the bus weight.
    // The scalar lead matcher would narrow them at the connection point.
    let ppp = painter.pixels_per_point();
    for pin in symbol.connectable_pins() {
        let (lead, matching) = if pin.vector {
            let width = lod::stroke_pt(lod::StrokeRole::Bus, scale, ppp, lod::Emphasis::Plain);
            (Stroke::new(width, stroke.color), &PinLeads::NONE)
        } else {
            (stroke, leads)
        };
        draw_symbol_pin(
            painter, origin, scale, component, symbol, pin, lead, matching,
        );
        if named
            && !pin.name_hidden
            && let Some(name) = pin_name_lettering(ppp, origin, scale, component, symbol, pin)
        {
            name.paint(painter, pin_name_ink(stroke.color));
        }
    }
}

/// A pin's lead and the marks its style puts where the lead meets the body,
/// in `stroke`. No dot on the terminal: a filled dot means a junction of
/// three or more, and an open pin takes the scene's open-pin mark instead. A
/// bare connection point draws nothing here at all.
#[expect(
    clippy::too_many_arguments,
    reason = "Independent canvas transform, symbol, and paint inputs."
)]
pub(crate) fn draw_symbol_pin(
    painter: &Painter,
    origin: Pos2,
    scale: f32,
    component: &Component,
    symbol: &ResolvedCellSymbol,
    pin: &ResolvedSymbolPin,
    stroke: Stroke,
    leads: &PinLeads<'_>,
) {
    let drawing = symbol.pin_drawing(pin);
    let screen = |point: Point| to_screen(origin, scale, component, point);
    if let Some((tip, end)) = drawing.lead {
        let (terminal, inner) = (screen(tip), screen(end));
        if leads.paint_leads(painter, &[terminal, inner], stroke).len() == 2 {
            painter.line_segment([terminal, inner], stroke);
        }
    }
    if let Some((centre, radius)) = drawing.bubble {
        painter.circle_stroke(screen(centre), radius as f32 * scale, stroke);
    }
    if let Some(wedge) = drawing.wedge {
        painter.add(Shape::line(wedge.map(screen).to_vec(), stroke));
    }
}

/// The ink a pin's name takes beside a body drawn in `body`.
pub(crate) fn pin_name_ink(body: Color32) -> Color32 {
    body.gamma_multiply(0.75)
}

/// Where and in which type a placed part letters `pin`'s name, whether or
/// not the symbol shows it; `None` where the zoom letters no pin name.
pub(crate) fn pin_name_lettering(
    pixels_per_point: f32,
    origin: Pos2,
    scale: f32,
    component: &Component,
    symbol: &ResolvedCellSymbol,
    pin: &ResolvedSymbolPin,
) -> Option<Lettering> {
    let document = symbol.document();
    let size = lod::annotation_size(document.pin_name_world(), scale, pixels_per_point)?;
    let font = if document.pin_name_size.is_some() {
        rspice_ui_kit::theme::sans(size, rspice_ui_kit::theme::FontWeight::Regular)
    } else {
        rspice_ui_kit::theme::mono(size, rspice_ui_kit::theme::FontWeight::Regular)
    };
    let hang = component.pin_name_hang(document, pin);
    Some(Lettering {
        at: to_screen(origin, scale, component, symbol.pin_label_anchor(pin)),
        align: super::drawing::text_align(hang.horizontal, hang.vertical),
        upward: hang.upward,
        text: displayed_pin_name(document, &pin.name),
        font,
    })
}

/// The pin name a symbol letters: a drawing's symbol letters it whole, a
/// generated block fits it to the width it reserved.
fn displayed_pin_name(document: &SymbolDocument, name: &str) -> String {
    if document.pin_name_size.is_some() {
        name.to_owned()
    } else {
        fit_pin_name(name)
    }
}

/// An instance's name and value in the type a primitive's use (Plex Sans
/// 10 wu Medium in `text`, 9 wu Regular in `text_dim`), upright and
/// justified to grow away from the body however the instance is turned.
fn draw_symbol_labels(
    painter: &Painter,
    origin: Pos2,
    scale: f32,
    component: &Component,
    symbol: &ResolvedCellSymbol,
    visibility: SchematicParameterLabelVisibility,
    palette: &Palette,
) {
    let ppp = painter.pixels_per_point();
    let document = symbol.document();
    let lettering = |attribute| {
        instance_attribute_lettering(
            ppp, origin, scale, component, document, visibility, attribute,
        )
    };
    if let Some(name) = lettering(InstanceAttribute::Name) {
        name.paint(painter, palette.text);
    }
    // The model the part is bound to, where the symbol letters it, in the
    // value's type and ink.
    if let Some(model) = lettering(InstanceAttribute::Model) {
        model.paint(painter, palette.text_dim);
    }
    if component.display_mode.show_value(visibility) {
        draw_parameter_labels(painter, origin, scale, component, symbol, palette.text_dim);
    }
    // A value the drawing lettered in texts of its own stands as they were
    // set.
    if let Some(pieces) = value_pieces(component) {
        if instance_value_shown(component, document, visibility) {
            super::drawing::draw_value_pieces(painter, origin, scale, pieces, palette);
        }
        return;
    }
    if let Some(value) = lettering(InstanceAttribute::Value) {
        value.paint(painter, palette.text_dim);
    }
}

/// One of the runs an instance letters at its symbol's attribute anchors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InstanceAttribute {
    Name,
    Value,
    Model,
}

/// Whether an instance letters its value: the view shows values, and the
/// symbol does not keep its value off its instances (its labels then letter
/// parameters of their own).
fn instance_value_shown(
    component: &Component,
    document: &SymbolDocument,
    visibility: SchematicParameterLabelVisibility,
) -> bool {
    component.display_mode.show_value(visibility) && !document.value_hidden
}

/// Where and in which type a placed part letters `attribute`, and what it
/// letters; `None` where it letters nothing: the symbol or the view hides
/// it, the instance has none, or the zoom is too far out. A value the
/// drawing lettered in pieces of its own is not one run and is `None` here.
/// The model is not lettered where it only repeats the value beside it.
pub(crate) fn instance_attribute_lettering(
    pixels_per_point: f32,
    origin: Pos2,
    scale: f32,
    component: &Component,
    document: &SymbolDocument,
    visibility: SchematicParameterLabelVisibility,
    attribute: InstanceAttribute,
) -> Option<Lettering> {
    use super::drawing::{INSTANCE_NAME_WORLD, INSTANCE_VALUE_WORLD};
    use rspice_ui_kit::theme::{FontWeight, sans};
    let at_anchor = |anchor: Point| to_screen(origin, scale, component, anchor - document.origin);
    // A label a drawing placed stands where it was placed; any other at the
    // symbol's own anchor.
    let run = |placed: LabelPosition, anchor: Point, text: String, font: egui::FontId| {
        let (at, align, upward) = placed
            .placed_text(LayoutPoint::new(origin.x, origin.y), scale)
            .map_or_else(
                || {
                    (
                        at_anchor(anchor),
                        instance_label_align(component, document, anchor),
                        false,
                    )
                },
                |text| {
                    (
                        super::drawing::layout_pos(text.anchor),
                        super::drawing::text_align(text.horizontal, text.vertical),
                        text.upward,
                    )
                },
            );
        Lettering {
            at,
            align,
            upward,
            text,
            font,
        }
    };
    match attribute {
        InstanceAttribute::Name => {
            let size = lod::annotation_size(
                component.name_label_pos.size_world(INSTANCE_NAME_WORLD),
                scale,
                pixels_per_point,
            )?;
            (component.display_mode.show_name(visibility)
                && !document.name_hidden
                && !component.name.is_empty())
            .then(|| {
                run(
                    component.name_label_pos,
                    document.name_anchor,
                    component.name.clone(),
                    sans(size, FontWeight::Medium),
                )
            })
        }
        InstanceAttribute::Value => {
            let size = lod::annotation_size(
                component.value_label_pos.size_world(INSTANCE_VALUE_WORLD),
                scale,
                pixels_per_point,
            )?;
            let value = instance_value(component);
            (instance_value_shown(component, document, visibility)
                && value_pieces(component).is_none()
                && !value.is_empty())
            .then(|| {
                run(
                    component.value_label_pos,
                    document.value_anchor,
                    value.into_owned(),
                    sans(size, FontWeight::Regular),
                )
            })
        }
        InstanceAttribute::Model => {
            let anchor = document.model_anchor?;
            if !component.display_mode.show_value(visibility) {
                return None;
            }
            let model = rspice_design::schematic::component::instance_model_name(component)?;
            let repeats_the_value = instance_value_shown(component, document, visibility)
                && value_pieces(component).is_none()
                && instance_value(component)
                    .trim()
                    .eq_ignore_ascii_case(model.trim());
            if repeats_the_value {
                return None;
            }
            let size = lod::annotation_size(INSTANCE_VALUE_WORLD, scale, pixels_per_point)?;
            Some(Lettering {
                at: at_anchor(anchor),
                align: instance_label_align(component, document, anchor),
                upward: false,
                text: model,
                font: sans(size, FontWeight::Regular),
            })
        }
    }
}

/// How an instance's name or value hangs off its anchor once the instance
/// is rotated or mirrored (D1 section 7), from the shared layout
/// (`label_layout::symbol_label_placement`) the printed page reads too.
fn instance_label_align(component: &Component, document: &SymbolDocument, anchor: Point) -> Align2 {
    let placed = label_layout::symbol_label_placement(component, document, anchor);
    super::drawing::text_align(placed.horizontal, placed.vertical)
}

fn to_screen(origin: Pos2, scale: f32, component: &Component, point: Point) -> Pos2 {
    let transformed = component.transform_point(point);
    origin + vec2(transformed.x as f32 * scale, transformed.y as f32 * scale)
}

fn to_screen_symbol(
    origin: Pos2,
    scale: f32,
    component: &Component,
    symbol: &ResolvedCellSymbol,
    point: Point,
) -> Pos2 {
    to_screen(origin, scale, component, symbol.effective_point(point))
}

/// `curve` as it stands on the sheet relative to `component`: the instance's
/// own transform applied to unrounded points, so a curve never meets the
/// rounding every whole-unit point does.
fn placed_curve(
    component: &Component,
    symbol: &ResolvedCellSymbol,
    curve: &SymbolCurve,
) -> SymbolCurve {
    let place = |point: Point| component.transform_point(symbol.effective_point(point));
    let origin = place(Point::origin());
    curve.placed(
        origin,
        place(Point::new(1, 0)) - origin,
        place(Point::new(0, 1)) - origin,
    )
}

/// Whether the closed outline `points` goes to a point and back, as that of
/// a box with no height does. It is then the one line between them: a closed
/// path has no join to turn right round on and draws nothing.
fn runs_back(points: &mut Vec<Pos2>) -> bool {
    let back = points.len() == 3 && points.first() == points.last();
    if back {
        points.pop();
    }
    back
}

/// The outline `points` in `style`: broken where the style breaks it, else
/// one path, so every corner is a mitered join rather than two butt ends
/// with a notch between them.
fn paint_outline(
    painter: &Painter,
    points: Vec<Pos2>,
    closed: bool,
    stroke: Stroke,
    style: SymbolStyle,
    scale: f32,
) {
    if let Some(pieces) = broken_outline(&points, closed, stroke, style, scale) {
        painter.extend(pieces);
    } else if closed {
        painter.add(Shape::closed_line(points, stroke));
    } else {
        painter.add(Shape::line(points, stroke));
    }
}

/// Strokes `curve` in `style`, in as many straight pieces as its size on
/// screen needs.
#[expect(
    clippy::too_many_arguments,
    reason = "Independent canvas transform, curve, and paint inputs."
)]
fn paint_curve(
    painter: &Painter,
    origin: Pos2,
    scale: f32,
    component: &Component,
    symbol: &ResolvedCellSymbol,
    curve: &SymbolCurve,
    stroke: Stroke,
    style: SymbolStyle,
) {
    let placed = placed_curve(component, symbol, curve);
    if style.dash == SymbolDash::Solid {
        paint_placed_curve(painter, origin, scale, &placed, stroke);
    } else if let Some(pieces) = broken_outline(
        &placed_curve_points(painter, origin, scale, &placed),
        false,
        stroke,
        style,
        scale,
    ) {
        painter.extend(pieces);
    }
}

/// Strokes `placed`, whose numbers are units from `origin`.
pub(super) fn paint_placed_curve(
    painter: &Painter,
    origin: Pos2,
    scale: f32,
    placed: &SymbolCurve,
    stroke: Stroke,
) {
    let mut points = placed_curve_points(painter, origin, scale, placed);
    if placed.is_whole() {
        points.pop();
        painter.add(Shape::closed_line(points, stroke));
    } else {
        painter.add(Shape::line(points, stroke));
    }
}

/// `placed` in screen points, a whole ellipse ending where it starts.
fn placed_curve_points(
    painter: &Painter,
    origin: Pos2,
    scale: f32,
    placed: &SymbolCurve,
) -> Vec<Pos2> {
    let pixels_per_unit = f64::from(scale * painter.pixels_per_point());
    placed
        .tessellated(pixels_per_unit)
        .into_iter()
        .map(|[x, y]| origin + vec2(x as f32 * scale, y as f32 * scale))
        .collect()
}

fn fold_symbol_extent_points(symbol: &ResolvedCellSymbol, mut include: impl FnMut(Point)) {
    include(Point::origin());
    include(symbol.effective_point(symbol.document().name_anchor));
    include(symbol.effective_point(symbol.document().value_anchor));
    for shape in &symbol.document().body {
        if let SymbolShape::Label {
            anchor,
            shown: true,
            ..
        } = shape
        {
            include(symbol.effective_point(*anchor));
        }
    }
    fold_symbol_artwork_points(symbol, include);
}

/// The extent of a symbol's artwork: pins and body, and none of the
/// instance's labels.
fn fold_symbol_artwork_points(symbol: &ResolvedCellSymbol, mut include: impl FnMut(Point)) {
    fold_symbol_artwork(symbol, |_, point| include(point));
}

/// [`fold_symbol_artwork_points`] with each point's own item: the pins, then
/// the body's shapes, each counted once.
fn fold_symbol_artwork(symbol: &ResolvedCellSymbol, mut point_of: impl FnMut(usize, Point)) {
    let mut item = 0;
    for pin in symbol.connectable_pins() {
        let mut include = |point| point_of(item, point);
        include(symbol.effective_pin_offset(pin));
        include(symbol.pin_lead_inner(pin));
        let drawing = symbol.pin_drawing(pin);
        if let Some((centre, radius)) = drawing.bubble {
            for point in cardinal_bounds(centre, radius) {
                include(point);
            }
        }
        drawing.wedge.into_iter().flatten().for_each(&mut include);
        item += 1;
    }

    for shape in &symbol.document().body {
        let mut include = |point| point_of(item, point);
        match shape {
            SymbolShape::Polyline {
                points: shape_points,
                ..
            } => {
                for point in shape_points {
                    include(symbol.effective_point(*point));
                }
            }
            SymbolShape::Rectangle { min, max, .. } => {
                include(symbol.effective_point(*min));
                include(symbol.effective_point(*max));
            }
            SymbolShape::Circle { center, radius, .. } | SymbolShape::Dot { center, radius } => {
                for point in cardinal_bounds(symbol.effective_point(*center), *radius) {
                    include(point);
                }
            }
            SymbolShape::Arc { center, radius, .. } => {
                for point in cardinal_bounds(symbol.effective_point(*center), *radius) {
                    include(point);
                }
            }
            SymbolShape::Curve { curve, .. } => {
                let (least, greatest) = curve.whole_unit_bounds();
                include(symbol.effective_point(least));
                include(symbol.effective_point(greatest));
            }
            SymbolShape::Arrow {
                tip,
                rotation_quarters,
            } => {
                for point in arrow_corners(*tip, *rotation_quarters) {
                    include(symbol.effective_point(point));
                }
            }
            SymbolShape::Text {
                anchor,
                text,
                size,
                align,
                rotation,
            } => {
                let (min, max) = symbol_text_bounds(*anchor, text, *size, *align, *rotation);
                include(symbol.effective_point(min));
                include(symbol.effective_point(max));
            }
            // An instance's lettering, which the artwork leaves out as it
            // leaves out the name and value.
            SymbolShape::Label { .. } => {}
        }
        item += 1;
    }
}

#[cfg(test)]
fn resolved_symbol_local_bounds(symbol: &ResolvedCellSymbol) -> Option<(Point, Point)> {
    let mut bounds = BoundsAccumulator::default();
    fold_symbol_extent_points(symbol, |point| bounds.include(point));
    bounds.finish()
}

#[derive(Default)]
struct BoundsAccumulator {
    min: Option<Point>,
    max: Option<Point>,
}

impl BoundsAccumulator {
    fn include(&mut self, point: Point) {
        match (self.min, self.max) {
            (Some(min), Some(max)) => {
                self.min = Some(Point::new(min.x.min(point.x), min.y.min(point.y)));
                self.max = Some(Point::new(max.x.max(point.x), max.y.max(point.y)));
            }
            _ => {
                self.min = Some(point);
                self.max = Some(point);
            }
        }
    }

    fn finish(self) -> Option<(Point, Point)> {
        Some((self.min?, self.max?))
    }
}

fn cardinal_bounds(center: Point, radius: i32) -> [Point; 4] {
    [
        Point::new(center.x - radius, center.y),
        Point::new(center.x + radius, center.y),
        Point::new(center.x, center.y - radius),
        Point::new(center.x, center.y + radius),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Align, pos2};
    use rspice_ui_kit::raster::HeadlessContext as _;

    use rspice_design::{
        schematic::{component_type::ComponentType, rotation::Rotation},
        symbol::{SymbolDocument, SymbolPin, SymbolStroke, SymbolTextSize},
    };
    use rspice_design_model::port::{PortDirection, PortSpec};
    use rspice_design_model::symbol_pin::{SymbolPinSide, SymbolPinStyle};
    use rspice_ui_kit::raster::Canvas;

    fn port(name: &str, direction: PortDirection) -> PortSpec {
        PortSpec {
            name: name.to_owned(),
            direction,
        }
    }

    /// A symbol whose whole body is one text run, so a render says only
    /// whether authored text reached the instance.
    fn lettered_symbol(anchor: Point, align: SymbolTextAlign) -> ResolvedCellSymbol {
        symbol_lettering("AMP", anchor, align)
    }

    /// [`lettered_symbol`] whose one run is `text`.
    fn symbol_lettering(text: &str, anchor: Point, align: SymbolTextAlign) -> ResolvedCellSymbol {
        ResolvedCellSymbol::from_authored_document(
            SymbolDocument {
                body: vec![SymbolShape::Text {
                    anchor,
                    text: text.to_owned(),
                    size: SymbolTextSize::Normal,
                    align,
                    rotation: Default::default(),
                }],
                ..SymbolDocument::default()
            },
            &[],
        )
    }

    /// Render one instance of `symbol` on a canvas whose symbol origin is at
    /// `origin`, four screen pixels to the symbol unit.
    fn raster_instance(component: &Component, symbol: &ResolvedCellSymbol, origin: Pos2) -> Canvas {
        rspice_ui_kit::raster::render(egui::vec2(320.0, 320.0), |ui, _| {
            draw_symbol_body(
                &ui.painter().clone(),
                origin,
                4.0,
                component,
                symbol,
                Stroke::new(1.2, Color32::from_rgb(255, 64, 64)),
                Color32::WHITE,
                &PinLeads::NONE,
            );
        })
    }

    /// How many pixels `rect` covers, and how many of them differ from the
    /// cleared background. The first guards the vacuous pass the rasterizer's
    /// own header warns about: a crop off the canvas yields nothing at all.
    fn painted_pixels(canvas: &Canvas, rect: egui::Rect) -> (usize, usize) {
        let mut total = 0;
        let mut painted = 0;
        for pixel in canvas.pixels_in(rect) {
            total += 1;
            if pixel != canvas.background() {
                painted += 1;
            }
        }
        (total, painted)
    }

    /// How many columns and how many rows of `search` carry paint — the shape
    /// of a run rather than its area, so a wide answer means glyphs set side
    /// by side and a tall one means glyphs stacked.
    fn painted_span(canvas: &Canvas, search: egui::Rect) -> (usize, usize) {
        let columns = (search.left() as i32..search.right() as i32)
            .filter(|x| {
                let strip = egui::Rect::from_min_max(
                    pos2(*x as f32, search.top()),
                    pos2(*x as f32 + 1.0, search.bottom()),
                );
                painted_pixels(canvas, strip).1 > 0
            })
            .count();
        let rows = (search.top() as i32..search.bottom() as i32)
            .filter(|y| {
                let strip = egui::Rect::from_min_max(
                    pos2(search.left(), *y as f32),
                    pos2(search.right(), *y as f32 + 1.0),
                );
                painted_pixels(canvas, strip).1 > 0
            })
            .count();
        (columns, rows)
    }

    /// A lead carries no signal-flow glyph, as a Virtuoso symbol pin carries
    /// its direction as a property rather than a drawing: an input's, an
    /// output's and an inout's lead paint the same pixels at every zoom, so
    /// nothing on a lead can meet the open-pin square the scene puts on its
    /// end.
    #[test]
    fn a_pins_lead_draws_the_same_whatever_its_direction() {
        let component = Component::new(1, ComponentType::CellInstance, Point::origin());
        let symbol = |direction: PortDirection| {
            ResolvedCellSymbol::from_authored_document(
                SymbolDocument {
                    pins: vec![
                        SymbolPin::new("P", direction, Some(Point::new(-30, 0)))
                            .with_side(SymbolPinSide::Left),
                    ],
                    ..SymbolDocument::default()
                },
                &[port("P", direction)],
            )
        };
        for scale in [0.5, 1.0, 2.0, 5.0] {
            let drawn = |direction: PortDirection| {
                let canvas = rspice_ui_kit::raster::render(egui::vec2(320.0, 320.0), |ui, _| {
                    draw_symbol_pins(
                        &ui.painter().clone(),
                        pos2(240.0, 160.0),
                        scale,
                        &component,
                        &symbol(direction),
                        Stroke::new(1.2, Color32::from_rgb(255, 64, 64)),
                        false,
                        &PinLeads::NONE,
                    );
                });
                let painted = painted_pixels(
                    &canvas,
                    egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(320.0, 320.0)),
                )
                .1;
                (canvas.regression_fingerprint(320), painted)
            };
            let (inout, painted) = drawn(PortDirection::InOut);
            assert!(painted > 0, "the lead drew nothing at {scale}");
            for direction in [PortDirection::In, PortDirection::Out] {
                assert_eq!(drawn(direction).0, inout, "{direction:?} at {scale}");
            }
        }
    }

    /// A rectangle draws on an instance exactly as the closed outline of
    /// its four corners did, at every orientation, so a generated block
    /// keeps its look now that its box is a rectangle.
    #[test]
    fn a_rectangle_draws_as_its_closed_outline_on_every_orientation() {
        let symbol = |shape: SymbolShape| {
            ResolvedCellSymbol::from_authored_document(
                SymbolDocument {
                    body: vec![shape],
                    ..SymbolDocument::default()
                },
                &[],
            )
        };
        let rectangle = symbol(SymbolShape::Rectangle {
            min: Point::new(-20, -10),
            max: Point::new(15, 25),
            style: Default::default(),
        });
        let outline = symbol(SymbolShape::Polyline {
            points: rspice_design::symbol::rectangle_corners(
                Point::new(-20, -10),
                Point::new(15, 25),
            )
            .to_vec(),
            closed: true,
            style: Default::default(),
        });
        for rotation in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
            for mirror_h in [false, true] {
                let mut component = Component::new(1, ComponentType::CellInstance, Point::origin());
                component.rotation = rotation;
                component.mirror_h = mirror_h;
                let drawn = |symbol: &ResolvedCellSymbol| {
                    let canvas = raster_instance(&component, symbol, pos2(160.0, 160.0));
                    let painted = painted_pixels(
                        &canvas,
                        egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(320.0, 320.0)),
                    )
                    .1;
                    (canvas.regression_fingerprint(320), painted)
                };
                let (rectangle_print, painted) = drawn(&rectangle);
                assert!(painted > 0, "the box drew nothing");
                assert_eq!(
                    rectangle_print,
                    drawn(&outline).0,
                    "{rotation:?} mirrored {mirror_h}"
                );
            }
        }
    }

    fn one_shape(shape: SymbolShape) -> ResolvedCellSymbol {
        ResolvedCellSymbol::from_authored_document(
            SymbolDocument {
                body: vec![shape],
                ..SymbolDocument::default()
            },
            &[],
        )
    }

    /// How far `rect` is from bare background, summed over every channel of
    /// every pixel: a weight of ink, where a pixel count only says whether
    /// any landed.
    fn ink(canvas: &Canvas, rect: egui::Rect) -> u64 {
        let background = canvas.background();
        canvas
            .pixels_in(rect)
            .map(|pixel| {
                [
                    (pixel.r(), background.r()),
                    (pixel.g(), background.g()),
                    (pixel.b(), background.b()),
                ]
                .into_iter()
                .map(|(a, b)| u64::from(a.abs_diff(b)))
                .sum::<u64>()
            })
            .sum()
    }

    /// KiCad draws the plate of a capacitor as four boxes with no width or
    /// no height: each is the line it comes to.
    #[test]
    fn a_box_with_no_height_or_no_width_draws_as_its_line() {
        let component = Component::new(1, ComponentType::CellInstance, Point::origin());
        let drawn = |shape| {
            let canvas = raster_instance(&component, &one_shape(shape), pos2(160.0, 160.0));
            let whole = egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(320.0, 320.0));
            ink(&canvas, whole)
        };
        let outline = |points: Vec<Point>, closed| SymbolShape::Polyline {
            points,
            closed,
            style: Default::default(),
        };
        for end in [Point::new(20, -10), Point::new(-20, 10)] {
            let from = Point::new(-20, -10);
            let line = drawn(outline(vec![from, end], false));
            assert!(line > 0);
            let corners = vec![
                from,
                Point::new(end.x, from.y),
                end,
                Point::new(from.x, end.y),
            ];
            assert_eq!(drawn(outline(corners, true)), line);
            let boxed = SymbolShape::Rectangle {
                min: from,
                max: end,
                style: Default::default(),
            };
            assert_eq!(drawn(boxed), line);
        }
    }

    /// A filled outline paints its inside in the outline's ink, so a solid
    /// arrowhead or body can be drawn; unfilled, the inside stays bare.
    #[test]
    fn a_filled_outline_paints_its_inside() {
        let triangle = |fill| {
            one_shape(SymbolShape::Polyline {
                points: vec![Point::new(-20, -15), Point::new(20, 0), Point::new(-20, 15)],
                closed: true,
                style: SymbolStyle {
                    fill,
                    ..SymbolStyle::default()
                },
            })
        };
        let component = Component::new(1, ComponentType::CellInstance, Point::origin());
        let inside = egui::Rect::from_center_size(pos2(140.0, 160.0), egui::vec2(16.0, 16.0));
        let drawn = |fill| raster_instance(&component, &triangle(fill), pos2(160.0, 160.0));

        let (total, bare) = painted_pixels(&drawn(SymbolFill::None), inside);
        assert!(total > 0, "the probe fell off the canvas");
        assert_eq!(bare, 0, "an unfilled outline painted its inside");
        let filled = drawn(SymbolFill::Solid);
        assert_eq!(painted_pixels(&filled, inside).1, total);
        assert!(
            filled
                .pixels_in(inside)
                .all(|pixel| pixel == Color32::from_rgb(255, 64, 64)),
            "the inside is not the outline's ink"
        );
    }

    /// A background shades the inside with a light tint of the outline's ink
    /// over the ground, and lies under every other line of the body, though
    /// the symbol keeps the line before the shaded box.
    #[test]
    fn a_background_tints_the_inside_under_the_rest_of_the_body() {
        let ink = Color32::from_rgb(255, 64, 64);
        let symbol = ResolvedCellSymbol::from_authored_document(
            SymbolDocument {
                body: vec![
                    SymbolShape::Rectangle {
                        min: Point::new(-10, -5),
                        max: Point::new(10, 5),
                        style: SymbolStyle::default(),
                    },
                    SymbolShape::Rectangle {
                        min: Point::new(-20, -15),
                        max: Point::new(20, 15),
                        style: SymbolStyle {
                            fill: SymbolFill::Background,
                            ..SymbolStyle::default()
                        },
                    },
                ],
                ..SymbolDocument::default()
            },
            &[],
        );
        let component = Component::new(1, ComponentType::CellInstance, Point::origin());
        let canvas = raster_instance(&component, &symbol, pos2(160.0, 160.0));
        let tint = rspice_ui_kit::theme::mix(
            Color32::WHITE,
            ink,
            rspice_design::schematic::drawing_metrics::SYMBOL_BACKGROUND_TINT,
        );
        let inside = egui::Rect::from_center_size(pos2(100.0, 200.0), egui::vec2(8.0, 8.0));
        assert!(
            canvas.pixels_in(inside).count() > 0,
            "the probe fell off the canvas"
        );
        assert!(
            canvas.pixels_in(inside).all(|pixel| pixel == tint),
            "the inside is not a tint of the outline's ink"
        );
        // The inner box's top edge, 5 units above the middle, still reads
        // in full ink over the tint.
        let edge = egui::Rect::from_min_max(pos2(150.0, 136.0), pos2(170.0, 144.0));
        let deepest = canvas
            .pixels_in(edge)
            .map(|pixel| pixel.g())
            .min()
            .expect("the probe fell off the canvas");
        assert!(
            deepest < 160,
            "the shaded box covered the line drawn inside it: {deepest}"
        );
    }

    /// A dashed or a dotted outline leaves gaps along its length that a whole
    /// one does not, and the weights run thin, normal, heavy.
    #[test]
    fn an_outline_draws_in_its_dash_and_weight() {
        let line = |style| {
            one_shape(SymbolShape::Polyline {
                points: vec![Point::new(-30, 0), Point::new(30, 0)],
                closed: false,
                style,
            })
        };
        let component = Component::new(1, ComponentType::CellInstance, Point::origin());
        // The line runs from x 40 to x 280 along y 160.
        let along = egui::Rect::from_min_max(pos2(60.0, 150.0), pos2(260.0, 170.0));
        let drawn = |style| raster_instance(&component, &line(style), pos2(160.0, 160.0));

        let (whole, _) = painted_span(&drawn(SymbolStyle::default()), along);
        assert_eq!(whole, 200, "a whole line paints every column it crosses");
        for dash in [SymbolDash::Dashed, SymbolDash::Dotted] {
            let (broken, _) = painted_span(
                &drawn(SymbolStyle {
                    dash,
                    ..SymbolStyle::default()
                }),
                along,
            );
            assert!(
                broken > 0 && broken < whole * 4 / 5,
                "{dash:?}: {broken} of {whole}"
            );
        }
        let weight = |stroke| {
            ink(
                &drawn(SymbolStyle {
                    stroke,
                    ..SymbolStyle::default()
                }),
                along,
            )
        };
        let (thin, normal, heavy) = (
            weight(SymbolStroke::Thin),
            weight(SymbolStroke::Normal),
            weight(SymbolStroke::Heavy),
        );
        assert!(thin < normal && normal < heavy, "{thin} {normal} {heavy}");
    }

    /// A circle and an arc break and weigh as a line does, and a filled
    /// circle paints its middle.
    #[test]
    fn a_round_shape_draws_in_its_style() {
        let component = Component::new(1, ComponentType::CellInstance, Point::origin());
        let circle = |style| {
            raster_instance(
                &component,
                &one_shape(SymbolShape::Circle {
                    center: Point::origin(),
                    radius: 20,
                    style,
                }),
                pos2(160.0, 160.0),
            )
        };
        let middle = egui::Rect::from_center_size(pos2(160.0, 160.0), egui::vec2(20.0, 20.0));
        let whole = SymbolStyle::default();
        assert_eq!(painted_pixels(&circle(whole), middle).1, 0);
        let filled = SymbolStyle {
            fill: SymbolFill::Solid,
            ..whole
        };
        let (total, painted) = painted_pixels(&circle(filled), middle);
        assert_eq!(painted, total);

        // The ring crosses the top edge of this band, 80 px above the middle.
        let top = egui::Rect::from_min_max(pos2(100.0, 70.0), pos2(220.0, 90.0));
        let (ring, _) = painted_span(&circle(whole), top);
        let dashed = SymbolStyle {
            dash: SymbolDash::Dashed,
            ..whole
        };
        let (broken, _) = painted_span(&circle(dashed), top);
        assert!(broken > 0 && broken < ring, "{broken} of {ring}");
    }

    /// A run turned to read upward is drawn upward on an instance, standing
    /// above the anchor it starts at, and keeps reading upward when the
    /// instance is turned: it moves round its anchor and is never laid on
    /// its back.
    #[test]
    fn a_run_read_upward_is_drawn_upward_on_a_turned_instance_too() {
        let symbol = one_shape(SymbolShape::Text {
            anchor: Point::origin(),
            text: "AMP".to_owned(),
            size: SymbolTextSize::Normal,
            align: SymbolTextAlign::Left,
            rotation: SymbolTextRotation::R90,
        });
        let mut component = Component::new(1, ComponentType::CellInstance, Point::origin());
        let origin = pos2(160.0, 160.0);

        let canvas = raster_instance(&component, &symbol, origin);
        let above = egui::Rect::from_min_max(pos2(120.0, 40.0), pos2(200.0, 158.0));
        let (covered, painted) = painted_pixels(&canvas, above);
        assert!(covered > 0, "the asserted crop must be on the canvas");
        assert!(
            painted > 0,
            "the run must stand above the anchor it starts at"
        );
        let (columns, rows) = painted_span(&canvas, above);
        assert!(
            rows > columns,
            "read upward, the glyphs stack: {columns} columns by {rows} rows"
        );
        let right = egui::Rect::from_min_max(pos2(200.0, 120.0), pos2(320.0, 200.0));
        assert_eq!(
            painted_pixels(&canvas, right).1,
            0,
            "nothing may read rightward from the anchor"
        );

        // A quarter turn of the instance swings the run's start from above
        // the anchor to its right; the glyphs still stack.
        component.rotation = Rotation::R90;
        let canvas = raster_instance(&component, &symbol, origin);
        let beside = egui::Rect::from_min_max(pos2(162.0, 80.0), pos2(240.0, 240.0));
        let (columns, rows) = painted_span(&canvas, beside);
        assert!(
            columns > 0 && rows > columns,
            "the run must keep reading upward: {columns} columns by {rows} rows"
        );
        let left = egui::Rect::from_min_max(pos2(0.0, 80.0), pos2(156.0, 240.0));
        assert_eq!(painted_pixels(&canvas, left).1, 0);
    }

    /// A label letters the instance's own value of its parameter, its
    /// default where the instance sets none, and nothing once hidden or
    /// with neither.
    #[test]
    fn a_label_letters_the_instances_own_value() {
        let label = |default: &str, shown| {
            one_shape(SymbolShape::Label {
                anchor: Point::new(0, 20),
                parameter: "W".to_owned(),
                default: default.to_owned(),
                size: SymbolTextSize::Normal,
                align: SymbolTextAlign::Left,
                rotation: SymbolTextRotation::R0,
                shown,
            })
        };
        // The label's line, 20 units below the origin, clear of the name
        // and value at the origin.
        let line = egui::Rect::from_min_max(pos2(40.0, 225.0), pos2(320.0, 255.0));
        let drawn = |symbol: &ResolvedCellSymbol, params: &str| {
            let mut component = Component::new(1, ComponentType::CellInstance, Point::origin());
            component.params = params.to_owned();
            let canvas = rspice_ui_kit::raster::render(egui::vec2(320.0, 320.0), |ui, _| {
                draw_symbol_labels(
                    &ui.painter().clone(),
                    pos2(40.0, 160.0),
                    4.0,
                    &component,
                    symbol,
                    SchematicParameterLabelVisibility::NamesAndValues,
                    &Tokens::get(ui.ctx()).color,
                );
            });
            painted_span(&canvas, line).0
        };

        let default = drawn(&label("1u", true), "");
        let own = drawn(&label("1u", true), "w=1000000u");
        assert!(default > 0, "an unset parameter letters its default");
        assert!(
            own > default * 2,
            "the instance's longer value is lettered: {own} against {default}"
        );
        assert_eq!(drawn(&label("1u", false), "w=2u"), 0, "a hidden label");
        assert_eq!(drawn(&label("", true), ""), 0, "nothing to letter");
    }

    /// A symbol that keeps its name or its value off its instances draws a
    /// placed part without it.
    #[test]
    fn a_placed_part_letters_its_model_where_its_symbol_shows_it() {
        // The model stands 40 units right of the origin; the name and value
        // are kept off, so only the model can paint there.
        let right = egui::Rect::from_min_max(pos2(235.0, 140.0), pos2(320.0, 180.0));
        let drawn = |model_anchor| {
            let symbol = ResolvedCellSymbol::from_authored_document(
                SymbolDocument {
                    name_hidden: true,
                    value_hidden: true,
                    model_anchor,
                    ..SymbolDocument::default()
                },
                &[],
            );
            let mut binding = rspice_design::schematic::component::LibraryCellInstance::new(
                "work", "amp", "symbol",
            );
            binding.model_card = Some("nch_lvt".to_owned());
            let component = Component::new(1, ComponentType::CellInstance, Point::origin())
                .with_name_value("X1", "amp")
                .with_library_cell(binding);
            let canvas = rspice_ui_kit::raster::render(egui::vec2(320.0, 320.0), |ui, _| {
                draw_symbol_labels(
                    &ui.painter().clone(),
                    pos2(160.0, 160.0),
                    2.0,
                    &component,
                    &symbol,
                    SchematicParameterLabelVisibility::NamesAndValues,
                    &Tokens::get(ui.ctx()).color,
                );
            });
            painted_span(&canvas, right).0
        };
        assert!(drawn(Some(Point::new(40, 0))) > 20, "the model is lettered");
        assert_eq!(drawn(None), 0, "a symbol that hides its model letters none");
    }

    #[test]
    fn a_symbol_keeps_the_name_or_value_it_hides_off_its_parts() {
        // The name stands 40 units above the origin and the value 40 below.
        let above = egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(320.0, 150.0));
        let below = egui::Rect::from_min_max(pos2(0.0, 170.0), pos2(320.0, 320.0));
        let drawn = |name_hidden, value_hidden| {
            let symbol = ResolvedCellSymbol::from_authored_document(
                SymbolDocument {
                    name_hidden,
                    value_hidden,
                    ..SymbolDocument::default()
                },
                &[],
            );
            let component = Component::new(1, ComponentType::CellInstance, Point::origin())
                .with_name_value("X1", "amp");
            let canvas = rspice_ui_kit::raster::render(egui::vec2(320.0, 320.0), |ui, _| {
                draw_symbol_labels(
                    &ui.painter().clone(),
                    pos2(160.0, 160.0),
                    2.0,
                    &component,
                    &symbol,
                    SchematicParameterLabelVisibility::NamesAndValues,
                    &Tokens::get(ui.ctx()).color,
                );
            });
            (
                painted_span(&canvas, above).0 > 0,
                painted_span(&canvas, below).0 > 0,
            )
        };
        assert_eq!(drawn(false, false), (true, true), "both are lettered");
        assert_eq!(drawn(true, false), (false, true), "the name is kept off");
        assert_eq!(drawn(false, true), (true, false), "the value is kept off");
    }

    fn symbol_with_shifted_origin() -> ResolvedCellSymbol {
        ResolvedCellSymbol::from_authored_document(
            SymbolDocument {
                origin: Point::new(20, 10),
                name_anchor: Point::new(20, 10),
                value_anchor: Point::new(20, 10),
                pins: vec![SymbolPin::new(
                    "OUT",
                    PortDirection::Out,
                    Some(Point::new(70, 10)),
                )],
                body: vec![SymbolShape::Polyline {
                    points: vec![Point::new(20, 10), Point::new(50, 20)],
                    closed: false,
                    style: Default::default(),
                }],
                ..SymbolDocument::default()
            },
            &[port("OUT", PortDirection::Out)],
        )
    }

    #[test]
    fn resolved_symbol_bounds_are_relative_to_symbol_origin() {
        let symbol = symbol_with_shifted_origin();
        let component = Component::new(1, ComponentType::CellInstance, Point::new(100, 50));

        let bounds =
            resolved_symbol_world_bounds(&component, &symbol).expect("resolved symbol has extents");

        assert_eq!(bounds, (Point::new(100, 50), Point::new(150, 60)));
    }

    /// A turned or mirrored cell's name and value stay upright and are
    /// justified to grow away from the body, as the design's table for the
    /// generated symbol gives them (name above its left corner, value below
    /// it, both authored to grow rightward).
    #[test]
    fn instance_labels_rejustify_with_the_instance() {
        let symbol = ResolvedCellSymbol::from_generated(&[
            port("in", PortDirection::In),
            port("out", PortDirection::Out),
        ]);
        let name = symbol.document().name_anchor;
        let value = symbol.document().value_anchor;
        let (start, end, middle) = (Align::Min, Align::Max, Align::Center);
        let (top, bottom) = (Align::Min, Align::Max);
        let cases = [
            (
                "R0",
                Rotation::R0,
                false,
                false,
                [start, middle],
                [start, middle],
            ),
            ("R90", Rotation::R90, false, false, [start, top], [end, top]),
            (
                "R180",
                Rotation::R180,
                false,
                false,
                [end, middle],
                [end, middle],
            ),
            (
                "R270",
                Rotation::R270,
                false,
                false,
                [end, bottom],
                [start, bottom],
            ),
            (
                "mirror X",
                Rotation::R0,
                true,
                false,
                [end, middle],
                [end, middle],
            ),
            (
                "mirror Y",
                Rotation::R0,
                false,
                true,
                [start, middle],
                [start, middle],
            ),
        ];
        for (orientation, rotation, mirror_h, mirror_v, name_align, value_align) in cases {
            let mut component = Component::new(1, ComponentType::CellInstance, Point::origin());
            component.rotation = rotation;
            component.mirror_h = mirror_h;
            component.mirror_v = mirror_v;
            assert_eq!(
                instance_label_align(&component, symbol.document(), name).0,
                name_align,
                "{orientation} name"
            );
            assert_eq!(
                instance_label_align(&component, symbol.document(), value).0,
                value_align,
                "{orientation} value"
            );
        }
    }

    /// A cell pin carries no solder dot, on the canvas or in the SVG: a
    /// filled dot means a junction of three or more conductors, and an open
    /// pin takes the scene's hollow open-pin mark instead.
    #[test]
    fn a_cell_pin_has_no_solder_dot() {
        let symbol = symbol_with_shifted_origin();
        let component = Component::new(1, ComponentType::CellInstance, Point::new(100, 50));
        let painter = Painter::new(
            egui::Context::default(),
            egui::LayerId::background(),
            egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 400.0)),
        );
        draw_symbol_pins(
            &painter,
            Pos2::new(100.0, 100.0),
            2.0,
            &component,
            &symbol,
            Stroke::new(1.0, egui::Color32::WHITE),
            false,
            &PinLeads::NONE,
        );
        let mut circles = 0;
        painter.for_each_shape(|shape| {
            if matches!(shape.shape, Shape::Circle(_)) {
                circles += 1;
            }
        });
        assert_eq!(circles, 0, "the canvas pin has a dot");
    }

    /// A name its drawing lettered on its side reads upward on the canvas and
    /// in the SVG, about the same anchor.
    #[test]
    fn a_pin_name_on_its_side_reads_upward_on_canvas() {
        let mut pin = SymbolPin::new("REF", PortDirection::In, Some(Point::new(0, -30)));
        pin.name_at = Some(rspice_design::symbol::PinNamePlacement {
            offset: Point::new(0, 5),
            reach: Point::new(0, 1),
            upward: true,
        });
        let symbol = ResolvedCellSymbol::from_authored_document(
            SymbolDocument {
                pins: vec![pin],
                pin_name_size: Some(15),
                body: vec![SymbolShape::Polyline {
                    points: vec![Point::new(-40, -30), Point::new(40, -30)],
                    closed: false,
                    style: Default::default(),
                }],
                ..SymbolDocument::default()
            },
            &[port("REF", PortDirection::In)],
        );
        let component = Component::new(1, ComponentType::CellInstance, Point::new(100, 100));
        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        let mut angles = Vec::new();
        let _ = ctx.run_headless(
            rspice_ui_kit::raster::display_input(egui::vec2(400.0, 400.0), 1.0),
            |ui| {
                let painter = ui.painter().clone();
                draw_symbol_pins(
                    &painter,
                    pos2(200.0, 200.0),
                    2.0,
                    &component,
                    &symbol,
                    Stroke::new(1.0, Color32::WHITE),
                    true,
                    &PinLeads::NONE,
                );
                angles.clear();
                painter.for_each_shape(|shape| {
                    if let Shape::Text(text) = &shape.shape {
                        angles.push(text.angle);
                    }
                });
            },
        );
        assert_eq!(angles, [-std::f32::consts::FRAC_PI_2]);
    }

    /// A pin whose symbol letters no name keeps its lead and terminal, and
    /// neither the canvas nor the SVG letters its name.
    #[test]
    fn a_pin_with_its_name_hidden_draws_its_lead_and_no_name() {
        let named = |hidden: bool| {
            ResolvedCellSymbol::from_authored_document(
                SymbolDocument {
                    pins: vec![
                        SymbolPin::new("IN", PortDirection::In, Some(Point::new(-30, 0)))
                            .with_length(10)
                            .with_name_hidden(hidden),
                    ],
                    body: vec![SymbolShape::Polyline {
                        points: vec![Point::new(-20, -10), Point::new(-20, 10)],
                        closed: false,
                        style: Default::default(),
                    }],
                    ..SymbolDocument::default()
                },
                &[port("IN", PortDirection::In)],
            )
        };
        let component = Component::new(1, ComponentType::CellInstance, Point::origin());
        for hidden in [false, true] {
            let symbol = named(hidden);
            let canvas = rspice_ui_kit::raster::render(egui::vec2(320.0, 320.0), |ui, _| {
                draw_symbol_pins(
                    &ui.painter().clone(),
                    pos2(160.0, 160.0),
                    4.0,
                    &component,
                    &symbol,
                    Stroke::new(1.2, Color32::from_rgb(255, 64, 64)),
                    true,
                    &PinLeads::NONE,
                );
            });
            // The lead runs from x -30 to the body at -20: screen 40 to 80.
            // The name reads into the body, right of it.
            let (covered, lead) = painted_pixels(
                &canvas,
                egui::Rect::from_min_max(pos2(40.0, 150.0), pos2(78.0, 170.0)),
            );
            assert!(covered > 0 && lead > 0, "the lead is painted");
            let (covered, name) = painted_pixels(
                &canvas,
                egui::Rect::from_min_max(pos2(84.0, 130.0), pos2(300.0, 190.0)),
            );
            assert!(covered > 0, "the asserted crop must be on the canvas");
            assert_eq!(name > 0, !hidden, "hidden = {hidden}");
        }
    }

    /// A generated amplifier placed on a sheet letters none of its pins'
    /// names, its `+` and `-` marks, its apex and where its rails stand
    /// naming them, so nothing it letters lies on a mark; a block letters
    /// every pin's name.
    #[test]
    fn a_placed_amplifier_letters_no_pin_name_over_its_marks() {
        let ports = |pins: &[(&str, PortDirection)]| {
            pins.iter()
                .map(|(name, direction)| port(name, *direction))
                .collect::<Vec<_>>()
        };
        let amplifier = ResolvedCellSymbol::from_generated(&ports(&[
            ("INP", PortDirection::In),
            ("INN", PortDirection::In),
            ("OUT", PortDirection::Out),
            ("VDD", PortDirection::InOut),
            ("VSS", PortDirection::InOut),
        ]));
        let block = ResolvedCellSymbol::from_generated(&ports(&[
            ("IN1", PortDirection::In),
            ("IN2", PortDirection::In),
            ("EN", PortDirection::In),
            ("OUT", PortDirection::Out),
            ("VDD", PortDirection::Supply),
            ("VSS", PortDirection::Supply),
        ]));
        let mut component = Component::new(1, ComponentType::CellInstance, Point::origin());
        component.name = "X1".to_owned();
        let (origin, scale) = (pos2(200.0, 200.0), 2.0);
        let lettered = |symbol: &ResolvedCellSymbol| {
            let ctx = egui::Context::default();
            rspice_ui_kit::Theme::default().apply(&ctx);
            let mut texts = Vec::new();
            let _ = ctx.run_headless(
                rspice_ui_kit::raster::display_input(egui::vec2(400.0, 400.0), 1.0),
                |ui| {
                    let painter = ui.painter().clone();
                    draw_resolved_symbol(
                        &painter,
                        origin,
                        scale,
                        &component,
                        symbol,
                        Stroke::new(1.0, Color32::WHITE),
                    );
                    texts.clear();
                    painter.for_each_shape(|shape| {
                        if let Shape::Text(text) = &shape.shape {
                            texts
                                .push((text.galley.text().to_owned(), text.visual_bounding_rect()));
                        }
                    });
                },
            );
            texts
        };
        let pin_names = |symbol: &ResolvedCellSymbol, texts: &[(String, egui::Rect)]| {
            symbol
                .connectable_pins()
                .filter(|pin| texts.iter().any(|(text, _)| *text == pin.name))
                .count()
        };
        // The `+` takes two strokes and the `-` one, left of the rails.
        let marks = amplifier
            .document()
            .body
            .iter()
            .filter_map(|shape| match shape {
                SymbolShape::Polyline {
                    points,
                    closed: false,
                    ..
                } if points.len() == 2 && points.iter().all(|point| point.x < 0) => {
                    let screen = |point: Point| to_screen(origin, scale, &component, point);
                    Some(egui::Rect::from_two_pos(screen(points[0]), screen(points[1])).expand(1.0))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(marks.len(), 3);

        let texts = lettered(&amplifier);
        assert!(!texts.is_empty(), "the instance letters its name");
        for (text, rect) in &texts {
            assert!(
                marks.iter().all(|mark| !rect.intersects(*mark)),
                "{text} at {rect:?} lies on a mark: {marks:?}"
            );
        }
        assert_eq!(pin_names(&amplifier, &texts), 0, "{texts:?}");
        let texts = lettered(&block);
        assert_eq!(pin_names(&block, &texts), 6, "{texts:?}");
    }

    /// A placed pin draws the mark its style puts where the lead meets the
    /// body: an open bubble the lead stops at, a wedge inside the body. A
    /// bare connection point draws nothing.
    #[test]
    fn a_placed_pin_draws_the_mark_of_its_style() {
        let canvas_for = |length: i32, style: SymbolPinStyle| {
            let symbol = ResolvedCellSymbol::from_authored_document(
                SymbolDocument {
                    pins: vec![
                        SymbolPin::new("P", PortDirection::InOut, Some(Point::new(-40, 0)))
                            .with_side(SymbolPinSide::Left)
                            .with_length(length)
                            .with_style(style),
                    ],
                    ..SymbolDocument::default()
                },
                &[port("P", PortDirection::InOut)],
            );
            let component = Component::new(1, ComponentType::CellInstance, Point::origin());
            rspice_ui_kit::raster::render(egui::vec2(320.0, 320.0), |ui, _| {
                draw_symbol_pins(
                    &ui.painter().clone(),
                    pos2(160.0, 160.0),
                    4.0,
                    &component,
                    &symbol,
                    Stroke::new(1.2, Color32::from_rgb(255, 64, 64)),
                    false,
                    &PinLeads::NONE,
                );
            })
        };
        // Four pixels to the unit from (160, 160): the lead's body end is x
        // -20 at screen 80, a bubble centres on -23 (68) with radius 3 (12),
        // and a wedge's upper arm runs from (-20, -3) to (-16, 0).
        let painted = |canvas: &Canvas, at: Pos2| {
            let (covered, painted) = painted_pixels(
                canvas,
                egui::Rect::from_center_size(at, egui::vec2(3.0, 3.0)),
            );
            assert!(covered > 0, "the asserted crop must be on the canvas");
            painted > 0
        };
        let bubble_centre = pos2(68.0, 160.0);
        let bubble_top = pos2(68.0, 148.0);
        let wedge_arm = pos2(88.0, 154.0);
        let marks = |canvas: &Canvas| {
            (
                painted(canvas, bubble_centre),
                painted(canvas, bubble_top),
                painted(canvas, wedge_arm),
            )
        };
        assert_eq!(
            marks(&canvas_for(20, SymbolPinStyle::Plain)),
            (true, false, false)
        );
        assert_eq!(
            marks(&canvas_for(20, SymbolPinStyle::Inverted)),
            (false, true, false)
        );
        assert_eq!(
            marks(&canvas_for(20, SymbolPinStyle::Clock)),
            (true, false, true)
        );
        assert_eq!(
            marks(&canvas_for(20, SymbolPinStyle::InvertedClock)),
            (false, true, true)
        );
        for style in SymbolPinStyle::ALL {
            let bare = canvas_for(0, style);
            let (covered, painted) = painted_pixels(
                &bare,
                egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(320.0, 320.0)),
            );
            assert!(covered > 0);
            assert_eq!(
                painted,
                0,
                "a bare {} connection point draws nothing",
                style.label()
            );
        }
    }

    /// The reported defect: a generated block taller than it is wide sent
    /// every outer side pin's lead up or down instead of into the body, so
    /// the pins read as unconnected and their names sat across the outline.
    #[test]
    fn a_tall_generated_block_runs_every_lead_into_the_body_it_belongs_to() {
        let mut ports = vec![port("data_out[0]", PortDirection::Out)];
        for index in 0..7 {
            ports.push(port(&format!("data_in[{index}]"), PortDirection::In));
        }
        let symbol = ResolvedCellSymbol::from_generated(&ports);
        let (min, max) = symbol
            .document()
            .drawn_body_bounds()
            .expect("a generated block has a body");
        assert!(
            max.y - min.y > max.x - min.x,
            "this fixture must be taller than it is wide"
        );

        for pin in symbol.connectable_pins() {
            let terminal = symbol.effective_pin_offset(pin);
            let inner = symbol.pin_lead_inner(pin);
            let anchor = symbol.pin_label_anchor(pin);

            assert_eq!(
                inner.y, terminal.y,
                "{} must run its lead horizontally into the body",
                pin.name
            );
            assert_eq!(
                inner.x.abs(),
                (max.x - min.x) / 2,
                "{} must stop on the body outline",
                pin.name
            );
            assert!(
                anchor.x.abs() < inner.x.abs(),
                "{} must print its name inside the body, not across the outline",
                pin.name
            );
        }
    }

    #[test]
    fn scoreboard_pin_names_stay_in_their_rows_on_the_canvas() {
        let symbol = ResolvedCellSymbol::from_generated(&[
            port("rx[7:0]", PortDirection::In),
            port("valid", PortDirection::In),
            port("bad", PortDirection::In),
            port("pass", PortDirection::Out),
            port("fail", PortDirection::Out),
        ]);
        let (min, max) = symbol.document().drawn_body_bounds().unwrap();
        let origin = pos2(160.0, 160.0);
        for rotation in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
            for (scale, mirror_h, mirror_v) in
                [(1.0, false, false), (1.5, true, false), (2.5, false, true)]
            {
                let component = Component::new(1, ComponentType::CellInstance, Point::origin())
                    .with_rotation(rotation)
                    .with_mirror_h(mirror_h)
                    .with_mirror_v(mirror_v);
                let theme = if mirror_h {
                    rspice_ui_kit::Theme {
                        mode: rspice_ui_kit::Mode::Light,
                        canvas_theme: rspice_ui_kit::EngineeringCanvasTheme::Light,
                        ..Default::default()
                    }
                } else {
                    Default::default()
                };
                let canvas = rspice_ui_kit::raster::render_themed(
                    theme,
                    egui::vec2(320.0, 320.0),
                    |ui, _| {
                        draw_symbol_pins(
                            ui.painter(),
                            origin,
                            scale,
                            &component,
                            &symbol,
                            Stroke::new(1.2, theme.tokens().color.text),
                            true,
                            &PinLeads::NONE,
                        );
                    },
                );
                let screen = |point| to_screen(origin, scale, &component, point);
                let body = egui::Rect::from_two_pos(screen(min), screen(max));
                let mut names = Vec::new();
                for pin in symbol.connectable_pins() {
                    let label =
                        pin_name_lettering(1.0, origin, scale, &component, &symbol, pin).unwrap();
                    let bounds = label.rect();
                    let tip = screen(symbol.effective_pin_offset(pin));
                    let context = format!("{rotation:?}, {scale}x, {} at {bounds:?}", pin.name);
                    assert!(body.contains_rect(bounds), "{context} outside {body:?}");
                    assert!(
                        names.iter().all(|other| !bounds.intersects(*other)),
                        "{context} overlaps {names:?}"
                    );
                    let offset = bounds.center() - tip;
                    assert!(
                        offset.x.abs().min(offset.y.abs()) < 0.01,
                        "{context} off pin axis"
                    );
                    assert!(
                        painted_pixels(&canvas, bounds).1 > 0,
                        "{context} drew no letters"
                    );
                    names.push(bounds);
                }
                assert_eq!(names.len(), 5);
            }
        }
    }

    #[test]
    fn vector_pin_columns_fit_at_fractional_zoom_and_display_scales() {
        use PortDirection::{In, Out};
        let symbol = ResolvedCellSymbol::from_generated(&[
            port("operand_a[15:0]", In),
            port("operand_b[15:0]", In),
            port("operation[3:0]", In),
            port("carry_in", In),
            port("result[15:0]", Out),
            port("carry_out", Out),
            port("overflow", Out),
        ]);
        let (min, max) = symbol.document().drawn_body_bounds().unwrap();
        let component = Component::new(1, ComponentType::CellInstance, Point::origin());
        let origin = pos2(230.25, 150.5);
        for scale in [0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 4.0] {
            let screen = |p| to_screen(origin, scale, &component, p);
            let body = egui::Rect::from_two_pos(screen(min), screen(max));
            for ppp in [1.0, 1.25, 1.5, 2.0] {
                let mut names = Vec::new();
                for pin in symbol.connectable_pins() {
                    let Some(label) =
                        pin_name_lettering(ppp, origin, scale, &component, &symbol, pin)
                    else {
                        assert!(scale < 1.0, "pin hidden at {scale}x on {ppp}x display");
                        continue;
                    };
                    let bounds = label.rect();
                    assert!(
                        body.contains_rect(bounds),
                        "{} outside at {scale}x/{ppp}",
                        pin.name
                    );
                    assert!(
                        names.iter().all(|r| !bounds.intersects(*r)),
                        "{} overlaps at {scale}x/{ppp}",
                        pin.name
                    );
                    names.push(bounds);
                }
                assert!(names.is_empty() || names.len() == 7);
            }
        }
    }

    /// Two name columns inside one body must never print over each other.
    #[test]
    fn long_names_on_both_edges_stay_in_separate_columns() {
        let ports = vec![
            port("data_in[0]", PortDirection::In),
            port("write_en", PortDirection::In),
            port("data_out[0]", PortDirection::Out),
        ];
        let symbol = ResolvedCellSymbol::from_generated(&ports);
        let advance = 3; // symbol units per monospace character at the pin size

        let mut left_end = i32::MIN;
        let mut right_start = i32::MAX;
        for pin in symbol.connectable_pins() {
            let anchor = symbol.pin_label_anchor(pin);
            let span = advance * pin.name.chars().count() as i32;
            if pin.direction == PortDirection::In {
                left_end = left_end.max(anchor.x + span);
            } else {
                right_start = right_start.min(anchor.x - span);
            }
        }

        assert!(
            left_end < right_start,
            "input names end at {left_end} but output names start at {right_start}"
        );
    }

    /// T12, unrotated: authored text is body artwork, so a placed instance
    /// paints it — the defect this variant exists to close was a symbol whose
    /// `+`, `−` and `OTA` were drawn by the editor and by nothing else.
    #[test]
    fn a_placed_instance_paints_the_text_its_body_carries() {
        let symbol = lettered_symbol(Point::origin(), SymbolTextAlign::Left);
        let component = Component::new(1, ComponentType::CellInstance, Point::origin());
        let origin = pos2(80.0, 160.0);

        let canvas = raster_instance(&component, &symbol, origin);

        // The run hangs right of the anchor and is vertically centred on it:
        // 3 glyphs at a 9-unit cap height, four pixels to the unit.
        let (covered, painted) = painted_pixels(
            &canvas,
            egui::Rect::from_min_max(pos2(82.0, 144.0), pos2(138.0, 176.0)),
        );
        assert!(covered > 0, "the asserted crop must be on the canvas");
        assert!(painted > 0, "a placed instance must paint its body text");

        let (covered, painted) = painted_pixels(
            &canvas,
            egui::Rect::from_min_max(pos2(20.0, 144.0), pos2(74.0, 176.0)),
        );
        assert!(covered > 0, "the asserted crop must be on the canvas");
        assert_eq!(
            painted, 0,
            "a left-aligned run must not reach back past its anchor"
        );
    }

    /// T12, rotated: a quarter turn carries the anchor to the transformed
    /// point and swings the run round it, and the glyphs stay upright — a
    /// run painted sideways is what the upright convention exists to prevent.
    #[test]
    fn a_rotated_instance_moves_the_anchor_and_leaves_the_glyphs_upright() {
        let symbol = lettered_symbol(Point::new(10, 0), SymbolTextAlign::Left);
        let mut component = Component::new(1, ComponentType::CellInstance, Point::origin());
        component.rotation = Rotation::R90;
        let origin = pos2(160.0, 100.0);

        let canvas = raster_instance(&component, &symbol, origin);

        // (10, 0) turns to (0, 10): the anchor lands ten units below the
        // origin, and the run hangs below it, centred on the anchor.
        let below = egui::Rect::from_min_max(pos2(100.0, 138.0), pos2(224.0, 200.0));
        let (covered, painted) = painted_pixels(&canvas, below);
        assert!(covered > 0, "the asserted crop must be on the canvas");
        assert!(
            painted > 0,
            "the run must follow its anchor through the rotation"
        );

        let (covered, painted) = painted_pixels(
            &canvas,
            egui::Rect::from_min_max(pos2(164.0, 100.0), pos2(300.0, 130.0)),
        );
        assert!(covered > 0, "the asserted crop must be on the canvas");
        assert_eq!(
            painted, 0,
            "the run must not stay where an unrotated instance would put it"
        );

        // Upright glyphs set three letters side by side, so the run is wider
        // than it is tall. Glyphs carried round with the symbol would stack.
        let (columns, rows) = painted_span(&canvas, below);
        assert!(
            columns > rows,
            "the glyph run must stay horizontal: {columns} columns by {rows} rows"
        );
    }

    /// The stretches of columns of `search` that carry paint, left to right.
    fn painted_stretches(canvas: &Canvas, search: egui::Rect) -> Vec<std::ops::Range<i32>> {
        let mut stretches: Vec<std::ops::Range<i32>> = Vec::new();
        for x in search.left() as i32..search.right() as i32 {
            let strip = egui::Rect::from_min_max(
                pos2(x as f32, search.top()),
                pos2(x as f32 + 1.0, search.bottom()),
            );
            if painted_pixels(canvas, strip).1 == 0 {
                continue;
            }
            match stretches.last_mut() {
                Some(stretch) if stretch.end == x => stretch.end = x + 1,
                _ => stretches.push(x..x + 1),
            }
        }
        stretches
    }

    /// Text a symbol carries in Hebrew reads from the right, and the number
    /// inside it reads left to right where it stands: last, so first from
    /// the anchor of a left-aligned run, drawn where the number alone is.
    #[test]
    fn a_hebrew_run_is_drawn_in_the_order_it_is_read() {
        let component = Component::new(1, ComponentType::CellInstance, Point::origin());
        let origin = pos2(40.0, 160.0);
        let run = egui::Rect::from_min_max(pos2(40.0, 140.0), pos2(320.0, 180.0));
        let drawn = |text: &str| {
            let symbol = symbol_lettering(text, Point::origin(), SymbolTextAlign::Left);
            painted_stretches(&raster_instance(&component, &symbol, origin), run)
        };

        let phrase = drawn("מגבר 2");
        let number = drawn("2");

        assert!(
            !number.is_empty() && phrase.len() > number.len(),
            "{phrase:?}"
        );
        for (in_phrase, alone) in phrase.iter().zip(&number) {
            assert!(
                (in_phrase.start - alone.start).abs() <= 1
                    && (in_phrase.end - alone.end).abs() <= 1,
                "the number leads the run: {phrase:?} against {number:?}"
            );
        }
    }

    #[test]
    fn resolved_symbol_local_bounds_fold_uses_effective_points_without_world_component() {
        let symbol = symbol_with_shifted_origin();

        let bounds =
            resolved_symbol_local_bounds(&symbol).expect("resolved symbol has local extents");

        assert_eq!(bounds, (Point::new(0, 0), Point::new(50, 10)));
    }
}
