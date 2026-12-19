//! Canvas painting.
//!
//! Draws the schematic itself: the grid, wires, junctions, labels, and
//! placed instances, in the order that puts selection and highlight on top.

use std::collections::HashMap;

use egui::emath::GuiRounding as _;
use egui::{Painter, Pos2, Rect, Stroke, Vec2};

use rspice_design::resolved_symbol::ResolvedSymbolSource;
use rspice_design::schematic::{
    bus::{Bus, BusTap},
    component::Component,
    component_display::SchematicParameterLabelVisibility,
    component_type::ComponentType,
    drawing_metrics,
    label_layout::{self, LayoutPoint, TextEdge},
    probe::{DifferenceEnd, SchematicProbe},
    wire::{Wire, WireBridge},
};
use rspice_design_model::{
    Point,
    port::{PortDirection, PortSpec},
};
use rspice_ui_kit::{palette::Palette, tokens::Tokens};

use super::super::symbols::{PinLeads, SymbolLibrary, bake_polylines, draw_baked};
use super::lod::{self, Emphasis, StrokeRole, TextClass, TextLod};
use super::resolved_symbol_render::{
    draw_resolved_symbol_with_visibility, resolved_symbol_world_bounds,
};
use super::symbol_context::SchematicSymbolContext;
use super::viewport::Viewport;

pub(crate) const PROBE_RADIUS: f32 = 9.0;
/// Where a bus declaration and a tap slice stand, in world units, from the
/// shared layout the SVG and the printed page read too.
pub(crate) const BUS_DECLARATION_OFFSET_WU: Vec2 = layout_vec(label_layout::BUS_DECLARATION_OFFSET);
pub(crate) const TAP_SLICE_OFFSET_WU: Vec2 = layout_vec(label_layout::TAP_SLICE_OFFSET);
pub(crate) const SMALL_TEXT_WORLD: f32 = label_layout::SMALL_TEXT_WORLD;
/// Mono advance per glyph at [`SMALL_TEXT_WORLD`], for a greeked bar.
const SMALL_TEXT_GLYPH_WORLD: f32 = 6.7 * SMALL_TEXT_WORLD / 11.0;
pub(crate) const INSTANCE_NAME_WORLD: f32 = label_layout::INSTANCE_NAME_WORLD;
pub(crate) const INSTANCE_VALUE_WORLD: f32 = label_layout::INSTANCE_VALUE_WORLD;

const fn layout_vec(point: LayoutPoint) -> Vec2 {
    Vec2::new(point.x, point.y)
}

pub(crate) const fn layout_pos(point: LayoutPoint) -> Pos2 {
    Pos2::new(point.x, point.y)
}

/// Draw a wire on the canvas
pub fn draw_wire(
    painter: &Painter,
    viewport: &Viewport,
    wire: &Wire,
    ink: ConductorInk,
    palette: &Palette,
) {
    if let Some(bridge) = wire.drawn_bridge() {
        draw_wire_bridge(painter, viewport, wire.points[0], bridge, ink, palette);
    } else {
        draw_conductor(painter, viewport, &wire.points, ink, palette);
    }
}

/// What an imported wire draws in place of a line: strokes at a part's
/// weight and in a part's ink, while nothing lights its net, and its name.
pub fn draw_wire_bridge(
    painter: &Painter,
    viewport: &Viewport,
    first: Point,
    bridge: &WireBridge,
    ink: ConductorInk,
    palette: &Palette,
) {
    let origin = viewport.schematic_to_screen(first);
    let scale = viewport.zoom;
    let ppp = painter.pixels_per_point();
    let colour = match ink {
        ConductorInk::Plain => palette.symbol,
        other => other.colour(palette),
    };
    let stroke = Stroke::new(
        lod::stroke_pt(StrokeRole::Symbol, scale, ppp, ink.emphasis()),
        colour,
    );
    for [from, to] in &bridge.lines {
        let at = |point: &Point| origin + Vec2::new(point.x as f32 * scale, point.y as f32 * scale);
        painter.line_segment([at(from), at(to)], stroke);
    }
    for curve in &bridge.curves {
        super::resolved_symbol_render::paint_placed_curve(painter, origin, scale, curve, stroke);
    }
    let placed = bridge
        .name_position
        .placed_text(LayoutPoint::new(origin.x, origin.y), scale);
    let size = lod::annotation_size(
        bridge.name_position.size_world(INSTANCE_NAME_WORLD),
        scale,
        ppp,
    );
    if let (Some(placed), Some(size)) = (placed, size) {
        let (at, align) = (
            layout_pos(placed.anchor),
            text_align(placed.horizontal, placed.vertical),
        );
        let font = rspice_ui_kit::theme::sans(size, rspice_ui_kit::theme::FontWeight::Medium);
        if placed.upward {
            paint_upward_text(painter, at, align, &bridge.name, font, palette.text);
        } else {
            painter.text(at, align, &bridge.name, font, palette.text);
        }
    }
}

/// The state a conductor is drawn in. Variants are in precedence order: when
/// several apply, the later one wins, and a junction takes the ink of the
/// most emphasized conductor it sits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConductorInk {
    /// The `wire` token.
    Plain,
    /// A net-class colour (ground, supply, clock).
    Class(egui::Color32),
    /// The net's voltage is on the plot: the colour of its trace.
    Traced(egui::Color32),
    /// The net's trace is the one the reader is on in the plot: its colour,
    /// raised.
    TracedLit(egui::Color32),
    /// The net is highlighted.
    Highlighted,
    Selected,
}

impl ConductorInk {
    /// Precedence: plain, class colour, trace colour, the trace the reader
    /// is on, highlighted, selected. Painting in this order keeps emphasis on
    /// top.
    pub const fn rank(self) -> u8 {
        match self {
            Self::Plain => 0,
            Self::Class(_) => 1,
            Self::Traced(_) => 2,
            Self::TracedLit(_) => 3,
            Self::Highlighted => 4,
            Self::Selected => 5,
        }
    }

    /// The more emphasized of two inks.
    #[must_use]
    pub fn max(self, other: Self) -> Self {
        if other.rank() > self.rank() {
            other
        } else {
            self
        }
    }

    pub fn colour(self, palette: &rspice_ui_kit::palette::Palette) -> egui::Color32 {
        match self {
            Self::Plain => palette.wire,
            Self::Class(colour) | Self::Traced(colour) | Self::TracedLit(colour) => colour,
            Self::Highlighted => palette.canvas_net_highlight,
            Self::Selected => palette.canvas_select,
        }
    }

    /// A plotted net draws heavy, and the trace the reader is on heavier
    /// still; selection and a highlight are their colour at the plain
    /// weight; a class colour is a colour, not emphasis.
    pub const fn emphasis(self) -> Emphasis {
        match self {
            Self::Plain | Self::Class(_) => Emphasis::Plain,
            Self::Traced(_) => Emphasis::Plotted,
            Self::TracedLit(_) => Emphasis::PlottedLit,
            Self::Highlighted | Self::Selected => Emphasis::Raised,
        }
    }
}

/// Draw one conductor polyline: a wire, or several wires chained end to end
/// by [`chain_conductors`].
pub fn draw_conductor(
    painter: &Painter,
    viewport: &Viewport,
    points: &[Point],
    ink: ConductorInk,
    palette: &Palette,
) {
    let width = conductor_width_pt(viewport.zoom, painter.pixels_per_point(), ink.emphasis());

    let points = points
        .iter()
        .map(|point| viewport.schematic_to_screen(*point))
        .collect();
    paint_conductor(painter, points, Stroke::new(width, ink.colour(palette)));
}

/// The drawn width of a wire, in points, at its emphasis. A junction dot on
/// it is sized from this.
pub fn conductor_width_pt(zoom: f32, pixels_per_point: f32, emphasis: Emphasis) -> f32 {
    lod::stroke_pt(StrokeRole::Wire, zoom, pixels_per_point, emphasis)
}

/// Screen-space paths for a conductor polyline: one mitered path, split
/// wherever the polyline folds straight back on itself.
///
/// Painting a polyline one segment at a time leaves a notch at every corner:
/// two butt ends meet at the vertex and the outer square between them is never
/// painted. One path gives every interior vertex a mitered join. Ends stay
/// butt ends: egui anti-aliases with alpha-blended feather bands, so two
/// strokes whose edges coincide blend to a lighter hairline, and a cap that
/// closed a corner or hid inside another conductor would put its end edge on
/// that conductor's edge. Corners two conductors form are closed by
/// [`chain_conductors`] instead, and a butt end on another conductor's
/// centreline sits fully inside its opaque core. A fold-back is split because
/// the tessellator flares a 180° join to double width.
///
/// Axis-aligned segments are snapped to the pixel grid exactly as egui snaps
/// a `LineSegment`, so a one-pixel wire at 100% zoom stays crisp and lines up
/// with the pin leads the symbol painter still draws as segments.
fn conductor_shapes(
    mut points: Vec<Pos2>,
    stroke: Stroke,
    pixels_per_point: f32,
) -> Vec<egui::Shape> {
    points.dedup();
    let mut shapes = Vec::new();
    for mut run in split_at_folds(points) {
        snap_conductor(&mut run, &stroke, pixels_per_point);
        run.dedup();
        if run.len() >= 2 {
            shapes.push(egui::Shape::line(run, stroke));
        }
    }
    shapes
}

/// Split a deduplicated polyline into runs that never reverse direction at a
/// vertex. Each fold vertex ends one run and starts the next.
fn split_at_folds(points: Vec<Pos2>) -> Vec<Vec<Pos2>> {
    let mut runs = Vec::new();
    let mut run: Vec<Pos2> = Vec::with_capacity(points.len());
    for point in points {
        if run.len() >= 2 {
            let (a, b) = (run[run.len() - 2], run[run.len() - 1]);
            let (u, v) = (b - a, point - b);
            let folds_back = (u.x * v.y - u.y * v.x).abs() <= f32::EPSILON && u.dot(v) < 0.0;
            if folds_back {
                runs.push(std::mem::replace(&mut run, vec![b]));
            }
        }
        run.push(point);
    }
    if run.len() >= 2 {
        runs.push(run);
    }
    runs
}

/// egui's `LineSegment` pixel snapping, applied to a whole polyline: the
/// across-axis coordinate of every axis-aligned segment goes to a pixel
/// centre or edge by stroke parity, and each open end is pulled a quarter
/// pixel inward before rounding so it does not gain a pixel at the fence post.
fn snap_conductor(points: &mut [Pos2], stroke: &Stroke, pixels_per_point: f32) {
    if points.len() < 2 {
        return;
    }
    for index in 0..points.len() - 1 {
        let (a, b) = (points[index], points[index + 1]);
        if a.x == b.x {
            let mut x = a.x;
            stroke.round_center_to_pixel(pixels_per_point, &mut x);
            points[index].x = x;
            points[index + 1].x = x;
        } else if a.y == b.y {
            let mut y = a.y;
            stroke.round_center_to_pixel(pixels_per_point, &mut y);
            points[index].y = y;
            points[index + 1].y = y;
        }
    }
    let quarter_pixel = 0.25 / pixels_per_point;
    let last = points.len() - 1;
    let inward = points[1];
    snap_open_end(&mut points[0], inward, quarter_pixel, pixels_per_point);
    let inward = points[last - 1];
    snap_open_end(&mut points[last], inward, quarter_pixel, pixels_per_point);
}

fn snap_open_end(end: &mut Pos2, inward: Pos2, quarter_pixel: f32, pixels_per_point: f32) {
    if end.x == inward.x && end.y != inward.y {
        let shrunk = end.y + quarter_pixel * (inward.y - end.y).signum();
        end.y = shrunk.round_to_pixel_center(pixels_per_point);
    } else if end.y == inward.y && end.x != inward.x {
        let shrunk = end.x + quarter_pixel * (inward.x - end.x).signum();
        end.x = shrunk.round_to_pixel_center(pixels_per_point);
    }
}

/// Paint a conductor polyline as one mitered path.
pub fn paint_conductor(painter: &Painter, points: Vec<Pos2>, stroke: Stroke) {
    for shape in conductor_shapes(points, stroke, painter.pixels_per_point()) {
        painter.add(shape);
    }
}

/// Chain conductors that meet end to end into single polylines, so the corner
/// two wires form is one mitered join rather than two butt ends with a notch
/// between them. Ends chain only where exactly two conductor ends meet, in a
/// corner or a collinear continuation; a T-junction, a pin, a dangling end and
/// an end on another conductor's interior vertex keep their butt end, which
/// is either open or hidden inside the through conductor. A continuation that
/// folds straight back is never chained.
pub fn chain_conductors<'a>(polylines: impl IntoIterator<Item = &'a [Point]>) -> Vec<Vec<Point>> {
    let mut chains: Vec<Vec<Point>> = polylines
        .into_iter()
        .map(|points| {
            let mut points = points.to_vec();
            points.dedup();
            points
        })
        .filter(|points| points.len() >= 2)
        .collect();
    let mut ends: HashMap<Point, Vec<(usize, bool)>> = HashMap::new();
    for (index, chain) in chains.iter().enumerate() {
        ends.entry(chain[0]).or_default().push((index, false));
        ends.entry(chain[chain.len() - 1])
            .or_default()
            .push((index, true));
    }
    let mut consumed = vec![false; chains.len()];
    let mut output = Vec::with_capacity(chains.len());
    for start in 0..chains.len() {
        if consumed[start] {
            continue;
        }
        consumed[start] = true;
        let mut chain = std::mem::take(&mut chains[start]);
        // Grow from the tail, then turn the chain around and grow again, so
        // both ends are extended with one piece of bookkeeping.
        for _ in 0..2 {
            loop {
                let tail = chain[chain.len() - 1];
                let Some(incident) = ends.get(&tail) else {
                    break;
                };
                if incident.len() != 2 {
                    break;
                }
                let Some(&(other, at_end)) = incident.iter().find(|(index, _)| !consumed[*index])
                else {
                    break;
                };
                let candidate = &chains[other];
                let second = if at_end {
                    candidate[candidate.len() - 2]
                } else {
                    candidate[1]
                };
                if folds_back(chain[chain.len() - 2], tail, second) {
                    break;
                }
                let mut next = std::mem::take(&mut chains[other]);
                if at_end {
                    next.reverse();
                }
                consumed[other] = true;
                chain.extend_from_slice(&next[1..]);
            }
            chain.reverse();
        }
        output.push(chain);
    }
    output
}

/// Whether `b -> c` reverses straight back along `a -> b`.
fn folds_back(a: Point, b: Point, c: Point) -> bool {
    let (ux, uy) = (
        i64::from(b.x) - i64::from(a.x),
        i64::from(b.y) - i64::from(a.y),
    );
    let (vx, vy) = (
        i64::from(c.x) - i64::from(b.x),
        i64::from(c.y) - i64::from(b.y),
    );
    ux * vy == uy * vx && ux * vx + uy * vy < 0
}

/// Draw a typed multi-conductor bus. Buses deliberately use the same
/// conductor color as scalar nets, with the mockup's three parallel strokes
/// so type remains legible in monochrome exports and color-vision variants.
pub fn draw_bus(
    painter: &Painter,
    viewport: &Viewport,
    bus: &Bus,
    selected: bool,
    palette: &Palette,
) {
    let color = if selected {
        palette.canvas_select
    } else {
        palette.wire
    };
    let ppp = painter.pixels_per_point();
    let emphasis = Emphasis::raised_if(selected);
    let centerline: Vec<Pos2> = bus
        .points
        .iter()
        .map(|point| viewport.schematic_to_screen(*point))
        .collect();
    if lod::bus_collapses(viewport.zoom, ppp) {
        // The strands would merge into a smear: one stroke says "bus".
        painter.add(egui::Shape::line(
            centerline,
            Stroke::new(
                lod::stroke_pt(StrokeRole::BusCollapsed, viewport.zoom, ppp, emphasis),
                color,
            ),
        ));
    } else {
        let width = lod::stroke_pt(StrokeRole::BusStrand, viewport.zoom, ppp, emphasis);
        for offset in [-lod::BUS_STRAND_OFFSET_WU, 0.0, lod::BUS_STRAND_OFFSET_WU] {
            painter.add(egui::Shape::line(
                offset_polyline(&centerline, offset * viewport.zoom),
                Stroke::new(width, color),
            ));
        }
    }

    if let (Some(declaration), Some(anchor)) = (&bus.declaration, bus.points.last()) {
        draw_small_electrical_text(
            painter,
            viewport,
            *anchor,
            BUS_DECLARATION_OFFSET_WU,
            &declaration.to_string(),
            // Text never takes the selection colour.
            palette.net_label,
        );
    }
}

/// A bus declaration or tap slice: 9-wu mono text whose bottom-left corner
/// sits `offset_world` from `anchor`. Below the legibility floor it greeks
/// into a bar in the same place, so the reader still sees a name there.
fn draw_small_electrical_text(
    painter: &Painter,
    viewport: &Viewport,
    anchor: Point,
    offset_world: Vec2,
    text: &str,
    color: egui::Color32,
) {
    let ppp = painter.pixels_per_point();
    let corner = viewport.schematic_to_screen(anchor) + offset_world * viewport.zoom;
    match lod::text_lod(SMALL_TEXT_WORLD, viewport.zoom, ppp, TextClass::Electrical) {
        TextLod::Draw(size) => {
            painter.text(
                corner,
                egui::Align2::LEFT_BOTTOM,
                text,
                rspice_ui_kit::theme::mono(size, rspice_ui_kit::theme::FontWeight::Medium),
                color,
            );
        }
        TextLod::Greek(bar) => {
            let line_height = SMALL_TEXT_WORLD * 13.0 / 11.0 * viewport.zoom;
            let width = lod::greek_bar_width_pt(
                text.chars().count(),
                SMALL_TEXT_GLYPH_WORLD,
                viewport.zoom,
                ppp,
            );
            let middle = corner.y - line_height * 0.5;
            painter.rect_filled(
                Rect::from_min_size(
                    Pos2::new(corner.x, middle - bar.height_pt * 0.5),
                    Vec2::new(width, bar.height_pt),
                ),
                0.0,
                color.gamma_multiply(lod::GREEK_ALPHA),
            );
        }
        TextLod::Hide => {}
    }
}

/// Draw a typed bus breakout. The selector is part of the durable electrical
/// intent and therefore appears beside the tap in the canvas and SVG.
pub fn draw_bus_tap(
    painter: &Painter,
    viewport: &Viewport,
    tap: &BusTap,
    selected: bool,
    palette: &Palette,
) {
    let color = if selected {
        palette.canvas_select
    } else {
        palette.wire
    };
    let width = lod::stroke_pt(
        StrokeRole::BusTap,
        viewport.zoom,
        painter.pixels_per_point(),
        Emphasis::raised_if(selected),
    );
    let route: Vec<Pos2> = crate::bus_geometry::bus_tap_route_points(tap)
        .into_iter()
        .map(|point| viewport.schematic_to_screen(point))
        .collect();
    painter.add(egui::Shape::line(route, Stroke::new(width, color)));

    draw_small_electrical_text(
        painter,
        viewport,
        tap.connection_point,
        TAP_SLICE_OFFSET_WU,
        &tap.slice.to_string(),
        palette.net_label,
    );
}

/// What a probe's flag says of it beyond its name: nothing while all is
/// well, and the problem when there is one. A flag waiting for its first run
/// is in its normal state and says nothing about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeVisualStatus {
    Materialized,
    Hidden,
    Pending,
    /// The run said it could not produce this probe's signal.
    Unavailable,
    /// The probe sits on nothing that conducts, so it measures no signal.
    NotConnected,
    Disabled,
}

impl ProbeVisualStatus {
    pub(crate) const fn suffix(self) -> &'static str {
        match self {
            Self::Materialized | Self::Hidden | Self::Pending => "",
            Self::Unavailable => " · unavailable",
            Self::NotConnected => " · not connected",
            Self::Disabled => " · off",
        }
    }

    /// Whether the flag reports a problem rather than a kept signal.
    const fn is_problem(self) -> bool {
        matches!(
            self,
            Self::Unavailable | Self::NotConnected | Self::Disabled
        )
    }
}

/// How a probe marker stands out from the sheet, the strongest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeEmphasis {
    /// It is selected: the selection fill.
    Selected,
    /// A click here would take it: the selection outline.
    Hovered,
    /// Its signal is the trace selected in Results: a ring in the net
    /// highlight's hue, apart from selection, so it never reads as selected.
    Traced,
    Plain,
}

/// The name a probe's flag shows: the net alone for a net's voltage, as the
/// wire it stands on already says it is a voltage, else the expression.
/// Each end of a two-net probe leads with its sign.
pub fn probe_flag_name(probe: &SchematicProbe) -> String {
    let reference = probe.reference.trim();
    let name = reference
        .strip_prefix("V(")
        .or_else(|| reference.strip_prefix("v("))
        .and_then(|inner| inner.strip_suffix(')'))
        .filter(|inner| !inner.contains(','))
        .unwrap_or(reference);
    match probe.difference_end {
        None => name.to_owned(),
        Some(DifferenceEnd::Plus) => format!("+{name}"),
        Some(DifferenceEnd::Minus) => format!("\u{2212}{name}"),
    }
}

/// The tag's padding round a probe's name, in world units.
const PROBE_TAG_PAD_WU: Vec2 = Vec2::new(
    rspice_design::schematic::probe::PROBE_TAG_PAD.x,
    rspice_design::schematic::probe::PROBE_TAG_PAD.y,
);
const PROBE_DOT_WU: f32 = 2.5;

/// Where a probe's stem ends, from its dot, in world units.
fn probe_stem(probe: &SchematicProbe) -> Vec2 {
    Vec2::new(probe.flag_stem.x as f32, probe.flag_stem.y as f32)
}

/// Paint a kept probe: a dot on the signal, a short stem, and a small tag
/// with the probe's name, in the colour of its trace while the plot shows
/// it. A flag whose signal is not plotted is drawn hollow in ink, and one
/// with a problem names it in the problem's colour. The flag scales with the
/// drawing so it stays on its authored point at every zoom.
pub fn draw_probe(
    painter: &Painter,
    viewport: &Viewport,
    probe: &SchematicProbe,
    status: ProbeVisualStatus,
    emphasis: ProbeEmphasis,
    trace: Option<egui::Color32>,
    palette: &Palette,
) {
    let ppp = painter.pixels_per_point();
    let zoom = viewport.zoom;
    let at = viewport.schematic_to_screen(probe.position);
    let colour = match status {
        ProbeVisualStatus::Unavailable => palette.err,
        ProbeVisualStatus::NotConnected | ProbeVisualStatus::Disabled => palette.text_faint,
        ProbeVisualStatus::Materialized
        | ProbeVisualStatus::Hidden
        | ProbeVisualStatus::Pending => trace.unwrap_or(palette.text_dim),
    };
    let filled = trace.is_some() && !status.is_problem();
    let stem = lod::stroke_pt(
        StrokeRole::Probe,
        zoom,
        ppp,
        Emphasis::raised_if(emphasis == ProbeEmphasis::Traced),
    );
    let corner = at + probe_stem(probe) * zoom;
    painter.line_segment([at, corner], Stroke::new(stem, colour));
    painter.circle_filled(at, (PROBE_DOT_WU * zoom).max(2.0), colour);

    // Below the floor the tag hides and the dot and stem stay.
    let Some(size) = lod::annotation_size(SMALL_TEXT_WORLD, zoom, ppp) else {
        if emphasis != ProbeEmphasis::Plain {
            draw_probe_emphasis(
                painter,
                Rect::from_center_size(at, Vec2::splat(PROBE_RADIUS * zoom)),
                emphasis,
                zoom,
                ppp,
                palette,
            );
        }
        return;
    };
    let text_colour = if filled { palette.canvas_bg } else { colour };
    let galley = painter.layout_no_wrap(
        format!("{}{}", probe_flag_name(probe), status.suffix()),
        rspice_ui_kit::theme::mono(size, rspice_ui_kit::theme::FontWeight::Medium),
        text_colour,
    );
    let pad = PROBE_TAG_PAD_WU * zoom;
    let tag = probe_tag(corner, probe_stem(probe), galley.size(), zoom);
    let rounding = 2.0 * zoom;
    if emphasis != ProbeEmphasis::Plain {
        draw_probe_emphasis(
            painter,
            tag.union(Rect::from_center_size(
                at,
                Vec2::splat(2.0 * PROBE_DOT_WU * zoom),
            )),
            emphasis,
            zoom,
            ppp,
            palette,
        );
    }
    if filled {
        painter.rect_filled(tag, rounding, colour);
    } else {
        painter.rect_filled(tag, rounding, palette.canvas_bg);
        painter.rect_stroke(
            tag,
            rounding,
            Stroke::new(lod::mark_outline_pt(ppp), colour),
            egui::StrokeKind::Inside,
        );
    }
    painter.galley(tag.min + pad, galley, text_colour);
}

/// The tag of a probe's flag on screen, holding a name laid out `text`
/// big, from `corner`, where the stem ends: it hangs from there away from
/// the dot, as [`rspice_design::schematic::probe::flag_tag_at`] lays it out.
fn probe_tag(corner: Pos2, stem: Vec2, text: Vec2, zoom: f32) -> Rect {
    let size = text + 2.0 * PROBE_TAG_PAD_WU * zoom;
    let min = Pos2::new(
        if stem.x < 0.0 {
            corner.x - size.x
        } else {
            corner.x
        },
        if stem.y > 0.0 {
            corner.y
        } else {
            corner.y - size.y
        },
    );
    Rect::from_min_size(min, size)
}

/// The ring around a probe's flag that says it is selected or under the
/// pointer, one outline as every other selected object takes, or that its
/// trace is the one selected in Results.
fn draw_probe_emphasis(
    painter: &Painter,
    around: Rect,
    emphasis: ProbeEmphasis,
    zoom: f32,
    ppp: f32,
    palette: &Palette,
) {
    let ring = around.expand(2.0 * zoom);
    let rounding = 3.0 * zoom;
    match emphasis {
        ProbeEmphasis::Selected | ProbeEmphasis::Hovered => {
            painter.rect_stroke(
                ring,
                rounding,
                Stroke::new(lod::mark_outline_pt(ppp), palette.canvas_select),
                egui::StrokeKind::Outside,
            );
        }
        ProbeEmphasis::Traced => {
            painter.rect_stroke(
                ring,
                rounding,
                Stroke::new(
                    lod::stroke_pt(StrokeRole::Probe, zoom, ppp, Emphasis::Raised),
                    palette.canvas_net_highlight,
                ),
                egui::StrokeKind::Outside,
            );
        }
        ProbeEmphasis::Plain => {}
    }
}

/// Conservative zoom-independent authored bounds for fitting and culling.
/// The label font scales with the schematic, so its screen-space advance maps
/// to a stable world-space estimate just like component labels.
pub fn probe_world_bounds(probe: &SchematicProbe) -> (Point, Point) {
    probe.world_bounds()
}

/// The bounds of the marker and the label [`draw_probe`] paints for it in
/// `status`: what a ring around the probe hugs.
pub fn probe_drawn_bounds(probe: &SchematicProbe, status: ProbeVisualStatus) -> (Point, Point) {
    probe.drawn_bounds(probe_flag_name(probe).chars().count() + status.suffix().chars().count())
}

/// Resolve a retained probe marker in screen space: its dot, or the tag
/// with its name [`draw_probe`] paints. The minimum radius keeps the dot
/// usable when zoomed far out while the upper range still follows the
/// authored drawing scale.
pub fn probe_at_screen(
    viewport: &Viewport,
    probes: &[SchematicProbe],
    pointer: Pos2,
) -> Option<u64> {
    let zoom = viewport.zoom;
    let radius = (PROBE_RADIUS * zoom).max(8.0) + 4.0;
    probes
        .iter()
        .enumerate()
        .filter_map(|(index, probe)| {
            let at = viewport.schematic_to_screen(probe.position);
            let characters = probe_flag_name(probe).chars().count() as f32;
            let text = Vec2::new(
                SMALL_TEXT_GLYPH_WORLD * characters,
                SMALL_TEXT_WORLD * label_layout::LINE_BOX_EM,
            ) * zoom;
            let stem = probe_stem(probe);
            let tag = probe_tag(at + stem * zoom, stem, text, zoom);
            let to_dot = at.distance_sq(pointer);
            (to_dot <= radius * radius || tag.contains(pointer)).then_some((
                to_dot.min(tag.distance_sq_to_pos(pointer)),
                index,
                probe.id,
            ))
        })
        .min_by(|left, right| {
            left.0
                .total_cmp(&right.0)
                .then_with(|| left.1.cmp(&right.1))
        })
        .map(|(_, _, id)| id)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WireScreenHit {
    pub wire_id: u64,
    /// Integer schematic attachment on the conductor when representable,
    /// quantized along the conductor to the grid pitch when one is given. A
    /// visual hit on a malformed/non-integral conductor deliberately has no
    /// attachment.
    pub attachment: Option<Point>,
    distance_sq: f32,
    authored_index: usize,
}

/// Nearest conductor under a screen-space pointer, with an attachment point
/// only when one is representable in integer schematic coordinates.
///
/// With a `grid_pitch`, the coordinate along an axis-aligned conductor is
/// quantized to that pitch (the conductor's own position fixes the other
/// coordinate, so the attachment stays on its body), and the nearer of that
/// grid point and the segment's endpoints wins. Without one the exact pointer
/// projection is the attachment, which is the `Free` grid contract.
pub fn nearest_wire_screen_hit(
    viewport: &Viewport,
    wires: &[Wire],
    pointer: Pos2,
    radius: f32,
    grid_pitch: Option<i32>,
) -> Option<WireScreenHit> {
    let radius_sq = radius.max(0.0).powi(2);
    wires
        .iter()
        .enumerate()
        .flat_map(|(authored_index, wire)| {
            wire.points.windows(2).filter_map(move |segment| {
                let start = viewport.schematic_to_screen(segment[0]);
                let end = viewport.schematic_to_screen(segment[1]);
                let vector = end - start;
                let length_sq = vector.length_sq();
                if length_sq <= f32::EPSILON {
                    return None;
                }
                let t = ((pointer - start).dot(vector) / length_sq).clamp(0.0, 1.0);
                let closest = start + vector * t;
                let distance_sq = closest.distance_sq(pointer);
                if distance_sq > radius_sq {
                    return None;
                }

                let a = segment[0];
                let b = segment[1];
                let world_x =
                    (closest.x - viewport.bounds.min.x - viewport.offset.x) / viewport.zoom;
                let world_y =
                    (closest.y - viewport.bounds.min.y - viewport.offset.y) / viewport.zoom;
                let quantize = |value: f32| match grid_pitch {
                    Some(pitch) if pitch > 0 => (value / pitch as f32).round() * pitch as f32,
                    _ => value.round(),
                };
                let distance_to = |point: Point| {
                    (point.x as f32 - world_x).powi(2) + (point.y as f32 - world_y).powi(2)
                };
                let attachment = if a.y == b.y || a.x == b.x {
                    let horizontal = a.y == b.y;
                    let (low, high) = if horizontal {
                        (a.x.min(b.x), a.x.max(b.x))
                    } else {
                        (a.y.min(b.y), a.y.max(b.y))
                    };
                    let along = quantize(if horizontal { world_x } else { world_y });
                    let on_segment = (along >= low as f32 && along <= high as f32).then(|| {
                        if horizontal {
                            Point::new(along as i32, a.y)
                        } else {
                            Point::new(a.x, along as i32)
                        }
                    });
                    // The grid point leads so it wins a tie against an endpoint
                    // it coincides with; an endpoint wins only when the pointer
                    // is genuinely nearer to it.
                    on_segment
                        .into_iter()
                        .chain([a, b])
                        .min_by(|left, right| distance_to(*left).total_cmp(&distance_to(*right)))
                } else {
                    let on_grid = grid_pitch
                        .map(|_| Point::new(quantize(world_x) as i32, quantize(world_y) as i32));
                    let exact = Point::new(world_x.round() as i32, world_y.round() as i32);
                    on_grid
                        .into_iter()
                        .chain([exact])
                        .find(|candidate| wire.contains_point(*candidate))
                };
                Some(WireScreenHit {
                    wire_id: wire.id,
                    attachment,
                    distance_sq,
                    authored_index,
                })
            })
        })
        .min_by(|left, right| {
            left.distance_sq
                .total_cmp(&right.distance_sq)
                .then_with(|| left.authored_index.cmp(&right.authored_index))
        })
}

fn offset_polyline(points: &[Pos2], offset: f32) -> Vec<Pos2> {
    if points.len() < 2 || offset == 0.0 {
        return points.to_vec();
    }
    let normal = |start: Pos2, end: Pos2| {
        let direction = end - start;
        let length = direction.length().max(f32::EPSILON);
        Vec2::new(-direction.y / length, direction.x / length)
    };
    let mut result = Vec::with_capacity(points.len());
    for (index, point) in points.iter().copied().enumerate() {
        let shifted = if index == 0 {
            point + normal(points[0], points[1]) * offset
        } else if index + 1 == points.len() {
            point + normal(points[index - 1], points[index]) * offset
        } else {
            let previous = normal(points[index - 1], points[index]);
            let next = normal(points[index], points[index + 1]);
            let sum = previous + next;
            if sum.length_sq() <= f32::EPSILON {
                point + next * offset
            } else {
                let miter = sum.normalized();
                let scale = offset / miter.dot(next).abs().max(0.25);
                point + miter * scale
            }
        };
        result.push(shifted);
    }
    result
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusHit {
    pub bus_id: u64,
    pub point: Point,
    pub segment_start: Point,
    pub segment_end: Point,
}

/// Find the nearest bus segment and project the cursor onto it. The search is
/// deterministic (distance then durable id), so overlapping malformed buses
/// never cause frame-to-frame target flicker.
pub fn nearest_bus_hit(buses: &[Bus], requested: Point, radius: i32) -> Option<BusHit> {
    let radius_sq = i128::from(radius.max(0)).pow(2);
    buses
        .iter()
        .flat_map(|bus| {
            bus.points.windows(2).filter_map(move |segment| {
                let point = rspice_design::schematic::bus::nearest_lattice_point_on_segment(
                    requested, segment[0], segment[1],
                );
                let dx = i128::from(point.x) - i128::from(requested.x);
                let dy = i128::from(point.y) - i128::from(requested.y);
                let distance_sq = dx * dx + dy * dy;
                (distance_sq <= radius_sq).then_some((
                    distance_sq,
                    bus.id,
                    BusHit {
                        bus_id: bus.id,
                        point,
                        segment_start: segment[0],
                        segment_end: segment[1],
                    },
                ))
            })
        })
        .min_by_key(|(distance, bus_id, _)| (*distance, *bus_id))
        .map(|(_, _, hit)| hit)
}

pub fn bus_tap_at(taps: &[BusTap], requested: Point, radius: i32) -> Option<u64> {
    let radius_sq = i128::from(radius.max(0)).pow(2);
    taps.iter()
        .filter_map(|tap| {
            crate::bus_geometry::bus_tap_route_points(tap)
                .windows(2)
                .map(|segment| {
                    let point = rspice_design::schematic::bus::nearest_lattice_point_on_segment(
                        requested, segment[0], segment[1],
                    );
                    let dx = i128::from(point.x) - i128::from(requested.x);
                    let dy = i128::from(point.y) - i128::from(requested.y);
                    dx * dx + dy * dy
                })
                .min()
                .filter(|distance_sq| *distance_sq <= radius_sq)
                .map(|distance_sq| (distance_sq, tap.id))
        })
        .min()
        .map(|(_, id)| id)
}

/// Draw a component on the canvas
#[expect(
    clippy::too_many_arguments,
    reason = "Independent canvas transform, symbol source, and paint inputs."
)]
pub fn draw_component(
    painter: &Painter,
    viewport: &Viewport,
    component: &Component,
    selected: bool,
    symbol_library: Option<&SymbolLibrary>,
    symbol_context: &SchematicSymbolContext,
    parameter_labels: SchematicParameterLabelVisibility,
    palette: &Palette,
) {
    // Component uses `pos` not `position`, `kind` not `component_type`
    let pos = viewport.schematic_to_screen(component.pos);
    let scale = viewport.zoom;

    // Grid lines now visible through components (no opaque background)

    let outline_color = if selected {
        palette.canvas_select
    } else {
        palette.symbol
    };

    let ppp = painter.pixels_per_point();
    let stroke = Stroke::new(
        lod::stroke_pt(
            StrokeRole::Symbol,
            scale,
            ppp,
            Emphasis::raised_if(selected),
        ),
        outline_color,
    );

    let rotation_degrees = component.rotation.degrees();
    let resolved_cell_symbol = component.source_symbol().or_else(|| {
        (component.kind == ComponentType::CellInstance)
            .then(|| symbol_context.resolved_symbol(component))
            .flatten()
    });
    let terminals = component
        .terminal_positions_resolved(resolved_cell_symbol)
        .into_iter()
        .map(|(_, terminal)| viewport.schematic_to_screen(terminal))
        .collect::<Vec<_>>();
    let leads = PinLeads::new(
        &terminals,
        conductor_width_pt(scale, ppp, Emphasis::raised_if(selected)),
        scale,
    );

    // Authored symbols are the sole component-body source. Missing library or
    // instance resolution is rendered as an explicit error marker; it must
    // never silently change the circuit's visual semantics.
    let symbol_drew_its_own_labels = if component.is_drawn_from_a_symbol_document() {
        if symbol_library
            .and_then(|library| compatible_builtin_xspice_asset(component, library))
            .and_then(|(library, filename, width, height)| {
                library.baked_asset(
                    filename,
                    width,
                    height,
                    rotation_degrees,
                    component.mirror_h,
                    component.mirror_v,
                )
            })
            .is_some_and(|baked| {
                let centre = artwork_centre(component, pos, scale);
                draw_baked(painter, &baked, centre, scale, stroke, &leads);
                draw_artwork_lead_extensions(painter, pos, scale, component, stroke, &leads);
                true
            })
        {
            false
        } else if let Some(symbol) = resolved_cell_symbol
            && symbol.source() == ResolvedSymbolSource::Authored
            && resolved_symbol_world_bounds(component, symbol).is_some()
        {
            draw_resolved_symbol_with_visibility(
                painter,
                pos,
                scale,
                component,
                symbol,
                stroke,
                parameter_labels,
                palette,
                &leads,
            );
            true
        } else {
            draw_symbol_resolution_error(painter, pos, scale, &missing_symbol_name(component));
            false
        }
    } else if let Some((library, symbol, adjusted_rotation)) = symbol_library.and_then(|library| {
        library
            .component_symbol(component)
            .map(|(symbol, rotation)| (library, symbol, rotation))
    }) {
        let symbol_stroke = if component.kind == ComponentType::Port {
            port_symbol_stroke(stroke, scale, ppp, selected, component.port_spec().as_ref())
        } else {
            stroke
        };
        let baked = library.baked(
            symbol,
            adjusted_rotation,
            component.mirror_h,
            component.mirror_v,
        );
        draw_baked(painter, &baked, pos, scale, symbol_stroke, &leads);
        draw_symbol_letters(painter, pos, scale, component, symbol_stroke.color);
        if component.kind == ComponentType::Port {
            draw_port_direction_overlay(
                painter,
                pos,
                scale,
                adjusted_rotation,
                component.mirror_h,
                component.mirror_v,
                component
                    .port_spec()
                    .map(|port| port.direction)
                    .unwrap_or_default(),
                symbol_stroke,
            );
        }
        false
    } else {
        draw_symbol_resolution_error(painter, pos, scale, crate::primitive_name(component.kind));
        false
    };

    // Smart label placement based on component type, rotation, and dimensions
    // Commercial EDA tools (Cadence Virtuoso) place labels to avoid overlapping
    // terminals and component body, with name/value on opposite sides.
    //
    // A resolved authored cell symbol prints its own name and value against
    // the anchors in its symbol document. Canonical catalog artwork and error
    // states use the ordinary instance labels here.
    if !symbol_drew_its_own_labels && parameter_labels != SchematicParameterLabelVisibility::Hidden
    {
        draw_component_labels(painter, pos, scale, component, parameter_labels, palette);
    }
}

/// The text a primitive's symbol letters in its body, upright at every turn
/// and centred on its anchor: the load's "Load" in the body's ink and its
/// terminals' names lighter, as a code model's artwork names its terminals.
fn draw_symbol_letters(
    painter: &Painter,
    pos: Pos2,
    scale: f32,
    component: &Component,
    ink: egui::Color32,
) {
    let ppp = painter.pixels_per_point();
    for run in component.kind.symbol_letters() {
        let Some(size) = lod::annotation_size(run.size, scale, ppp) else {
            continue;
        };
        let (weight, color) = if run.title {
            (rspice_ui_kit::theme::FontWeight::SemiBold, ink)
        } else {
            (
                rspice_ui_kit::theme::FontWeight::Regular,
                ink.gamma_multiply(0.75),
            )
        };
        let (x, y) = component.transform_offset(run.at);
        painter.text(
            pos + Vec2::new(x, y + run.ink_drop) * scale,
            egui::Align2::CENTER_CENTER,
            run.text,
            rspice_ui_kit::theme::mono(size, weight),
            color,
        );
    }
}

/// The palette an instance is drawn in while its master's interface has
/// moved on since it was placed: its symbol and labels in the warning
/// colour, so the parts the deck will refuse stand out on the sheet until
/// they are updated. A selected one keeps the selection's colour.
pub fn stale_instance_palette(palette: &Palette) -> Palette {
    Palette {
        symbol: palette.warn,
        text: palette.warn,
        text_dim: palette.warn,
        ..*palette
    }
}

pub fn port_symbol_stroke(
    symbol_stroke: Stroke,
    zoom: f32,
    pixels_per_point: f32,
    selected: bool,
    spec: Option<&PortSpec>,
) -> Stroke {
    if spec.is_none_or(|port| port.vector().is_none()) {
        return symbol_stroke;
    }
    Stroke::new(
        lod::stroke_pt(
            StrokeRole::VectorPort,
            zoom,
            pixels_per_point,
            Emphasis::raised_if(selected),
        ),
        symbol_stroke.color,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "Independent canvas transform, port direction, and paint inputs."
)]
pub fn draw_port_direction_overlay(
    painter: &Painter,
    pos: Pos2,
    scale: f32,
    rotation_degrees: i32,
    mirror_h: bool,
    mirror_v: bool,
    direction: PortDirection,
    stroke: Stroke,
) {
    let screen_point = |point| {
        let point =
            crate::port_overlay::transform_point(point, rotation_degrees, mirror_h, mirror_v);
        Pos2::new(pos.x + point.x * scale, pos.y + point.y * scale)
    };
    for segment in crate::port_overlay::direction_segments(direction) {
        painter.line_segment(
            [screen_point(segment.start), screen_point(segment.end)],
            stroke,
        );
    }
}

/// What a part with no symbol to draw is called on its placeholder: a cell
/// by its library and cell, as Virtuoso letters a missing master, and any
/// other part by its kind.
pub fn missing_symbol_name(component: &Component) -> String {
    component.library_cell.as_ref().map_or_else(
        || crate::primitive_name(component.kind).to_owned(),
        |binding| format!("{}/{}", binding.library, binding.cell),
    )
}

/// The crossed box drawn where a part's symbol cannot be found, lettered
/// "`name`: no symbol" in the theme's error colour.
pub fn draw_symbol_resolution_error(painter: &Painter, pos: Pos2, scale: f32, name: &str) {
    let color = rspice_ui_kit::tokens::Tokens::get(painter.ctx()).color.err;
    let half = 12.0 * scale.max(0.25);
    let rect = Rect::from_center_size(pos, Vec2::splat(half * 2.0));
    let stroke = Stroke::new(
        lod::stroke_pt(
            StrokeRole::Symbol,
            scale,
            painter.pixels_per_point(),
            Emphasis::Raised,
        ),
        color,
    );
    painter.rect_stroke(rect, 1.0, stroke, egui::StrokeKind::Inside);
    painter.line_segment([rect.left_top(), rect.right_bottom()], stroke);
    painter.line_segment([rect.right_top(), rect.left_bottom()], stroke);
    painter.text(
        pos + egui::vec2(0.0, half + 4.0 * scale.max(0.5)),
        egui::Align2::CENTER_TOP,
        format!("{name}: no symbol"),
        egui::FontId::monospace(9.0 * scale.max(0.75)),
        color,
    );
}

/// Resolve authored artwork only when every visible lead anchor is exactly
/// the same point as the frozen executable terminal layout. A mismatch uses
/// another authored cell symbol when available, otherwise an explicit error.
pub fn compatible_builtin_xspice_asset<'a>(
    component: &'a Component,
    library: &'a SymbolLibrary,
) -> Option<(&'a SymbolLibrary, &'a str, f32, f32)> {
    if component.source_symbol().is_some() {
        return None;
    }
    let asset = component.builtin_artwork()?;
    let (width, height) = component.artwork_dimensions();
    library
        .artwork_fits(component, asset, width as f32, height as f32)
        .then_some((library, asset, width as f32, height as f32))
}

/// Where the centre of a component's authored artwork lands on screen: its
/// position, moved for the icon a code model's grown box centres in the box.
pub(crate) fn artwork_centre(component: &Component, pos: Pos2, scale: f32) -> Pos2 {
    let (x, y) = component.transform_offset(component.artwork_offset());
    pos + Vec2::new(x, y) * scale
}

/// Carry artwork leads out to terminals the drawing itself does not reach,
/// which happens when a long interface widens the block past the size the
/// artwork was authored for, draw a device glyph's extras and the box, leads
/// and marks a code model's grown box draws round its icon, and letter the
/// terminals the artwork names.
pub fn draw_artwork_lead_extensions(
    painter: &Painter,
    pos: Pos2,
    scale: f32,
    component: &Component,
    stroke: Stroke,
    leads: &PinLeads<'_>,
) {
    let to_screen = |point: Point| {
        let transformed = component.transform_point(point);
        Pos2::new(
            pos.x + transformed.x as f32 * scale,
            pos.y + transformed.y as f32 * scale,
        )
    };
    for (edge, terminal) in component.artwork_lead_extensions() {
        let points = [to_screen(edge), to_screen(terminal)];
        if leads.paint_leads(painter, &points, stroke).len() == 2 {
            painter.line_segment(points, stroke);
        }
    }
    let strokes = component.artwork_strokes();
    if !strokes.is_empty() {
        let baked = bake_polylines(strokes.into_iter().map(|line| {
            let mut points = line
                .points
                .iter()
                .map(|&point| {
                    let (x, y) = component.transform_offset(point);
                    Vec2::new(x, y)
                })
                .collect::<Vec<_>>();
            if line.closed
                && let Some(&first) = points.first()
            {
                points.push(first);
            }
            points
        }));
        draw_baked(painter, &baked, pos, scale, stroke, leads);
    }
    let Some(size) = lod::annotation_size(
        rspice_design::symbol_generation::GENERATED_PIN_LABEL_SIZE,
        scale,
        painter.pixels_per_point(),
    ) else {
        return;
    };
    let font = rspice_ui_kit::theme::mono(size, rspice_ui_kit::theme::FontWeight::Regular);
    let color = stroke.color.gamma_multiply(0.75);
    for name in component.artwork_terminal_names() {
        let (along, across, upward) = component.artwork_name_setting(name.reach);
        let align = text_align(along, across);
        if upward {
            paint_upward_text(
                painter,
                to_screen(name.at),
                align,
                &name.text,
                font.clone(),
                color,
            );
        } else {
            painter.text(to_screen(name.at), align, &name.text, font.clone(), color);
        }
    }
}

/// Where a primitive's name and value sit and how they hang off their
/// anchors, and whether each reads upward, turned a quarter counter-clockwise
/// about its anchor. Linear in `pos` and `scale`, so the SVG evaluates it in
/// its own units.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LabelLayout {
    pub(crate) name_pos: Pos2,
    pub(crate) name_align: egui::Align2,
    pub(crate) name_upward: bool,
    pub(crate) value_pos: Pos2,
    pub(crate) value_align: egui::Align2,
    pub(crate) value_upward: bool,
}

/// A run of text read upward: hung off `at` as `align` hangs it upright,
/// then turned a quarter counter-clockwise about `at`, as LTspice letters a
/// vertical window. Returns the box it takes.
pub(crate) fn paint_upward_text(
    painter: &Painter,
    at: Pos2,
    align: egui::Align2,
    text: &str,
    font: egui::FontId,
    color: egui::Color32,
) -> Rect {
    let galley =
        painter.fonts_mut(|fonts| rspice_ui_kit::text::layout_no_wrap(fonts, text, font, color));
    let upright = align.anchor_size(at, galley.size());
    let shape = egui::epaint::TextShape::new(upright.min, galley, color)
        .with_angle_and_anchor(-std::f32::consts::FRAC_PI_2, align);
    let bounds = shape.visual_bounding_rect();
    painter.add(shape);
    bounds
}

/// The box `upright`, hung off `at`, takes once turned a quarter
/// counter-clockwise about `at`: what a run read upward covers.
pub(crate) fn upward_rect(at: Pos2, upright: Rect) -> Rect {
    Rect::from_min_max(
        Pos2::new(at.x + (upright.min.y - at.y), at.y - (upright.max.x - at.x)),
        Pos2::new(at.x + (upright.max.y - at.y), at.y - (upright.min.x - at.x)),
    )
}

/// How a run of the shared layout's text hangs off its anchor, as egui
/// aligns a galley.
pub(crate) const fn text_align(horizontal: TextEdge, vertical: TextEdge) -> egui::Align2 {
    const fn align(edge: TextEdge) -> egui::Align {
        match edge {
            TextEdge::Start => egui::Align::Min,
            TextEdge::Center => egui::Align::Center,
            TextEdge::End => egui::Align::Max,
        }
    }
    egui::Align2([align(horizontal), align(vertical)])
}

/// The shared instance label layout (`label_layout::instance_label_layout`)
/// evaluated at `pos` with `scale` points per world unit.
pub(crate) fn compute_label_layout(pos: Pos2, scale: f32, component: &Component) -> LabelLayout {
    let layout =
        label_layout::instance_label_layout(LayoutPoint::new(pos.x, pos.y), scale, component);
    LabelLayout {
        name_pos: layout_pos(layout.name.anchor),
        name_align: text_align(layout.name.horizontal, layout.name.vertical),
        name_upward: layout.name.upward,
        value_pos: layout_pos(layout.value.anchor),
        value_align: text_align(layout.value.horizontal, layout.value.vertical),
        value_upward: layout.value.upward,
    }
}

/// The palette a part left out of simulation is drawn in: its symbol, value
/// and markings faded toward the canvas, as QSPICE fades a part it does not
/// stuff, and its name kept at full strength, so the sheet still says which
/// part it is. A selected one keeps the selection's colour.
pub fn excluded_from_simulation_palette(palette: &Palette) -> Palette {
    let faded = |colour: egui::Color32| colour.gamma_multiply(EXCLUDED_FROM_SIMULATION_FADE);
    Palette {
        symbol: faded(palette.symbol),
        text_dim: faded(palette.text_dim),
        text_faint: faded(palette.text_faint),
        net_label: faded(palette.net_label),
        warn: faded(palette.warn),
        ..*palette
    }
}

/// How much of its colour a part left out of simulation keeps.
const EXCLUDED_FROM_SIMULATION_FADE: f32 = 0.35;

fn draw_component_labels(
    painter: &Painter,
    pos: Pos2,
    scale: f32,
    component: &Component,
    visibility: SchematicParameterLabelVisibility,
    palette: &Palette,
) {
    // Skip labels for Ground (too small, clutters schematic)
    if matches!(component.kind, ComponentType::Ground) {
        return;
    }

    // Below the legibility floor labels are unreadable smudge — commercial
    // EDA tools hide them; so do we, and zoomed-out paint cost drops with them.
    let ppp = painter.pixels_per_point();
    let layout = compute_label_layout(pos, scale, component);

    // Draw component name (reference designator)
    if let Some(size) = lod::annotation_size(
        component.name_label_pos.size_world(INSTANCE_NAME_WORLD),
        scale,
        ppp,
    ) && component.display_mode.show_name(visibility)
        && !component.name.is_empty()
    {
        let font = rspice_ui_kit::theme::sans(size, rspice_ui_kit::theme::FontWeight::Medium);
        if layout.name_upward {
            paint_upward_text(
                painter,
                layout.name_pos,
                layout.name_align,
                &component.name,
                font,
                palette.text,
            );
        } else {
            painter.text(
                layout.name_pos,
                layout.name_align,
                &component.name,
                font,
                palette.text,
            );
        }
    }

    // Draw component value, or a port's name, which is an electrical name.
    if !component.display_mode.show_value(visibility) {
        return;
    }
    match label_layout::instance_value_class(component) {
        label_layout::ValueClass::Value => {
            if let Some(pieces) = rspice_design::schematic::value_label::value_pieces(component) {
                draw_value_pieces(painter, pos, scale, pieces, palette);
            } else if let Some(size) = lod::companion_size(
                component.value_label_pos.size_world(INSTANCE_VALUE_WORLD),
                component.name_label_pos.size_world(INSTANCE_NAME_WORLD),
                scale,
                ppp,
            ) {
                let value_text =
                    super::super::source_labels::component_value_label_cached(component);
                if !value_text.is_empty() {
                    let font =
                        rspice_ui_kit::theme::sans(size, rspice_ui_kit::theme::FontWeight::Regular);
                    if layout.value_upward {
                        paint_upward_text(
                            painter,
                            layout.value_pos,
                            layout.value_align,
                            value_text.as_ref(),
                            font,
                            palette.text_dim,
                        );
                    } else {
                        rspice_ui_kit::text::paint_text(
                            painter,
                            layout.value_pos,
                            layout.value_align,
                            value_text.as_ref(),
                            font,
                            palette.text_dim,
                        );
                    }
                }
            }
        }
        label_layout::ValueClass::NetName => {
            let name = super::super::source_labels::component_value_label_cached(component);
            if !name.is_empty() {
                draw_electrical_name(
                    painter,
                    layout.value_pos,
                    layout.value_align,
                    name.as_ref(),
                    scale,
                    palette.net_label,
                );
            }
        }
    }
}

/// The stimulus a follower follows, lettered on the line after its value's
/// last line and in the value's own colour: the name is one more fact about
/// the part, not a mark on it, and the canvas's accent is its selection. A
/// source whose stimulus the project no longer has says so in the warning
/// colour, because it drives nothing.
///
/// The value's own anchor and alignment place it, so the name keeps to the
/// side of the value away from the symbol however the part is turned, and it
/// is hidden wherever the value is.
pub(crate) fn draw_stimulus_name(
    painter: &Painter,
    viewport: &Viewport,
    component: &Component,
    stimulus: Option<&str>,
    visibility: SchematicParameterLabelVisibility,
    palette: &Palette,
) {
    if !component.display_mode.show_value(visibility)
        || label_layout::instance_value_class(component) != label_layout::ValueClass::Value
    {
        return;
    }
    let pos = viewport.schematic_to_screen(component.pos);
    let scale = viewport.zoom;
    let Some(size) = lod::companion_size(
        component.value_label_pos.size_world(INSTANCE_VALUE_WORLD),
        component.name_label_pos.size_world(INSTANCE_NAME_WORLD),
        scale,
        painter.pixels_per_point(),
    ) else {
        return;
    };
    let (text, color) = match stimulus {
        Some(name) => (name, palette.text_dim),
        None => ("deleted stimulus", palette.warn),
    };
    let font = rspice_ui_kit::theme::sans(size, rspice_ui_kit::theme::FontWeight::Regular);
    let height = |text: &str| {
        painter
            .fonts_mut(|fonts| {
                rspice_ui_kit::text::layout_no_wrap(fonts, text, font.clone(), color)
            })
            .size()
            .y
    };
    let line = height(text);
    // The value's whole block, every line of it: a source's value is lettered
    // one parameter to a line.
    let block = if rspice_design::schematic::value_label::value_pieces(component).is_some() {
        line
    } else {
        let value = super::super::source_labels::component_value_label_cached(component);
        if value.is_empty() {
            0.0
        } else {
            height(value.as_ref())
        }
    };
    let layout = compute_label_layout(pos, scale, component);
    // Past the block's far edge: a value that stands on its anchor grows
    // upward, one hung from it grows downward, and one centred on it has
    // the name centred a half line beyond its lower edge.
    let step = match layout.value_align.y() {
        egui::Align::Max => -block,
        egui::Align::Min => block,
        egui::Align::Center => (block + line) / 2.0,
    };
    if layout.value_upward {
        // Turned a quarter counter-clockwise, the next line is to the right.
        paint_upward_text(
            painter,
            layout.value_pos + Vec2::new(step, 0.0),
            layout.value_align,
            text,
            font,
            color,
        );
    } else {
        rspice_ui_kit::text::paint_text(
            painter,
            layout.value_pos + Vec2::new(0.0, step),
            layout.value_align,
            text,
            font,
            color,
        );
    }
}

/// A value a drawing lettered in several texts, each where and as large as
/// the drawing set it.
pub(super) fn draw_value_pieces(
    painter: &Painter,
    pos: Pos2,
    scale: f32,
    pieces: &[rspice_design::schematic::label_position::ValuePiece],
    palette: &Palette,
) {
    let ppp = painter.pixels_per_point();
    for piece in pieces {
        let Some(placed) = piece
            .position
            .placed_text(LayoutPoint::new(pos.x, pos.y), scale)
        else {
            continue;
        };
        if let Some(size) = lod::annotation_size(piece.size_world(), scale, ppp)
            && !piece.text.trim().is_empty()
        {
            let (at, align) = (
                layout_pos(placed.anchor),
                text_align(placed.horizontal, placed.vertical),
            );
            let font = rspice_ui_kit::theme::sans(size, rspice_ui_kit::theme::FontWeight::Regular);
            if placed.upward {
                paint_upward_text(painter, at, align, &piece.text, font, palette.text_dim);
            } else {
                rspice_ui_kit::text::paint_text(
                    painter,
                    at,
                    align,
                    &piece.text,
                    font,
                    palette.text_dim,
                );
            }
        }
    }
}

/// A port's name: an electrical name in a net label's type (Plex Mono Medium,
/// 11 wu), hung off `at` as `align` says. Below the legibility floor it
/// greeks into a bar where the text would be, as a net label's name does, so
/// a zoomed-out sheet still shows that a name is there (D1 section 1).
fn draw_electrical_name(
    painter: &Painter,
    at: Pos2,
    align: egui::Align2,
    text: &str,
    zoom: f32,
    color: egui::Color32,
) {
    let ppp = painter.pixels_per_point();
    let world = label_layout::ValueClass::NetName.size_world();
    match lod::text_lod(world, zoom, ppp, TextClass::Electrical) {
        TextLod::Draw(size) => {
            painter.text(
                at,
                align,
                text,
                rspice_ui_kit::theme::mono(size, rspice_ui_kit::theme::FontWeight::Medium),
                color,
            );
        }
        TextLod::Greek(bar) => {
            let width = lod::greek_bar_width_pt(
                text.chars().count(),
                label_layout::NET_LABEL_GLYPH_WIDTH_WORLD,
                zoom,
                ppp,
            );
            let text_box = align.anchor_size(
                at,
                Vec2::new(width, label_layout::LINE_BOX_EM * world * zoom),
            );
            painter.rect_filled(
                Rect::from_center_size(text_box.center(), Vec2::new(width, bar.height_pt)),
                0.0,
                color.gamma_multiply(lod::GREEK_ALPHA),
            );
        }
        TextLod::Hide => {}
    }
}

/// How a junction dot is painted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JunctionPaint {
    /// The junction itself is selected: selection fill and a ring.
    pub selected: bool,
    pub hovered: bool,
    /// The most emphasized conductor that meets the dot. The dot takes its
    /// colour and is sized from its drawn width, so a selected or
    /// highlighted wire never swallows its own junction.
    pub incident: ConductorInk,
}

impl JunctionPaint {
    pub const fn plain() -> Self {
        Self {
            selected: false,
            hovered: false,
            incident: ConductorInk::Plain,
        }
    }

    /// The dot's fill: the junction's own selection, else the ink of the
    /// conductors it joins.
    pub fn fill(&self, palette: &rspice_ui_kit::palette::Palette) -> egui::Color32 {
        if self.selected {
            palette.canvas_select
        } else {
            self.incident.colour(palette)
        }
    }
}

/// Draw a junction (net connection point).
pub fn draw_junction(
    painter: &Painter,
    viewport: &Viewport,
    position: Point,
    paint: JunctionPaint,
    palette: &Palette,
) {
    let ppp = painter.pixels_per_point();
    let pos = viewport.schematic_to_screen(position);
    let incident_width = conductor_width_pt(viewport.zoom, ppp, paint.incident.emphasis());
    let radius = lod::junction_radius_pt(viewport.zoom, incident_width);

    if paint.selected {
        painter.circle_stroke(
            pos,
            radius + 2.0,
            Stroke::new(lod::mark_outline_pt(ppp), palette.canvas_select),
        );
    } else if paint.hovered {
        painter.circle_stroke(
            pos,
            radius + 3.0,
            Stroke::new(lod::hover_ring_pt(ppp), palette.canvas_select),
        );
    }

    painter.circle_filled(pos, radius, paint.fill(palette));
}

/// How far a hover outline stands off what it outlines, in points.
const HOVER_OUTSET: f32 = 3.0;
const HOVER_DASH: f32 = 3.0;
const HOVER_GAP: f32 = 2.0;
const HOVER_ALPHA: f32 = 0.85;
/// The hover halo under a conductor: this much wider than the stroke, in
/// points, at this alpha.
const HOVER_HALO_WIDEN: f32 = 4.0;
const HOVER_HALO_ALPHA: f32 = 0.35;

/// The hover pre-highlight of an object with an area (an instance's pick
/// bounds, a label's decoration rect, a note or shape's bounds): a dashed
/// 1-dpx outline in the selection colour, 3 pt outside `rect`, with square
/// corners. Dashed, so it reads apart from both selection (a solid
/// recolour) and a window band (a solid edge).
pub fn draw_hover_outline(painter: &Painter, rect: Rect) {
    let ppp = painter.pixels_per_point();
    let rect = rect.expand(HOVER_OUTSET);
    let crisp = |value: f32| ((value * ppp).floor() + 0.5) / ppp;
    let rect = Rect::from_min_max(
        Pos2::new(crisp(rect.min.x), crisp(rect.min.y)),
        Pos2::new(crisp(rect.max.x), crisp(rect.max.y)),
    );
    let stroke = Stroke::new(
        1.0 / ppp,
        Tokens::get(painter.ctx())
            .color
            .canvas_select
            .gamma_multiply(HOVER_ALPHA),
    );
    painter.extend(egui::Shape::dashed_line(
        &[
            rect.left_top(),
            rect.right_top(),
            rect.right_bottom(),
            rect.left_bottom(),
            rect.left_top(),
        ],
        stroke,
        HOVER_DASH,
        HOVER_GAP,
    ));
}

/// The hover pre-highlight of a conductor: a halo beneath it along the same
/// path, 4 pt wider than `width_pt`, in the selection colour at alpha 0.35.
pub fn draw_hover_halo(painter: &Painter, viewport: &Viewport, points: &[Point], width_pt: f32) {
    let points = points
        .iter()
        .map(|point| viewport.schematic_to_screen(*point))
        .collect();
    paint_conductor(
        painter,
        points,
        Stroke::new(
            width_pt + HOVER_HALO_WIDEN,
            Tokens::get(painter.ctx())
                .color
                .canvas_select
                .gamma_multiply(HOVER_HALO_ALPHA),
        ),
    );
}

/// An instance's open pins: a hollow square centred on each terminal nothing
/// meets, 3 wu a side held between 4 and 7 pt, outlined 1 pt in the
/// instance's own stroke colour. A connected pin has no mark. A ghost never
/// draws it; print draws the same square, so the page shows what the window
/// shows.
pub fn draw_open_pin_marks(
    painter: &Painter,
    viewport: &Viewport,
    open: &[Point],
    colour: egui::Color32,
) {
    let ppp = painter.pixels_per_point().max(f32::EPSILON);
    // A whole, odd number of device pixels between the outline's centres:
    // with the centre on the pixel corner a lead's crisp stroke is centred
    // on, the 1-dpx edges then land on pixel centres, square about the lead.
    let side_px = (lod::open_pin_side_pt(viewport.zoom) * ppp)
        .round()
        .max(1.0);
    let side = (side_px + 1.0 - side_px % 2.0) / ppp;
    let stroke = Stroke::new(lod::mark_outline_pt(ppp), colour);
    for terminal in open {
        let centre = viewport.schematic_to_screen(*terminal);
        let snap = |value: f32| (value * ppp).round() / ppp;
        painter.rect_stroke(
            Rect::from_center_size(Pos2::new(snap(centre.x), snap(centre.y)), Vec2::splat(side)),
            0.0,
            stroke,
            egui::StrokeKind::Middle,
        );
    }
}

/// A pin marked no-connect: a cross centred on its end, in the drawing's
/// wire ink at a wire's weight, reaching
/// [`drawing_metrics::NO_CONNECT_HALF_WORLD`] each way, so it scales with the
/// pin it sits on. Print draws the same cross.
pub fn draw_no_connect_marks(
    painter: &Painter,
    viewport: &Viewport,
    terminals: &[Point],
    colour: egui::Color32,
) {
    let half = drawing_metrics::NO_CONNECT_HALF_WORLD * viewport.zoom.max(0.0);
    let stroke = Stroke::new(
        conductor_width_pt(viewport.zoom, painter.pixels_per_point(), Emphasis::Plain),
        colour,
    );
    for terminal in terminals {
        let centre = viewport.schematic_to_screen(*terminal);
        for (from, to) in [
            (Vec2::new(-half, -half), Vec2::new(half, half)),
            (Vec2::new(half, -half), Vec2::new(-half, half)),
        ] {
            painter.line_segment([centre + from, centre + to], stroke);
        }
    }
}

/// The drawn width of a bus as one band, in points: its outer strands'
/// span, or its collapsed stroke.
pub fn bus_band_width_pt(zoom: f32, pixels_per_point: f32) -> f32 {
    if lod::bus_collapses(zoom, pixels_per_point) {
        lod::stroke_pt(
            StrokeRole::BusCollapsed,
            zoom,
            pixels_per_point,
            Emphasis::Plain,
        )
    } else {
        2.0 * lod::BUS_STRAND_OFFSET_WU * zoom
            + lod::stroke_pt(
                StrokeRole::BusStrand,
                zoom,
                pixels_per_point,
                Emphasis::Plain,
            )
    }
}

/// The drawn width of a bus tap, in points.
pub fn bus_tap_width_pt(zoom: f32, pixels_per_point: f32) -> f32 {
    lod::stroke_pt(StrokeRole::BusTap, zoom, pixels_per_point, Emphasis::Plain)
}

#[cfg(test)]
mod curve_stroke_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Shape;
    use rspice_design::schematic::bus::BusTapOrientation;
    use rspice_design_model::bus::{BusDeclaration, BusSlice};

    #[test]
    fn catalog_svg_is_used_only_when_its_leads_match_every_electrical_terminal() {
        let library = SymbolLibrary::load_embedded().expect("symbol library");
        let binding = |model_type: &str| {
            let descriptor = rspice_design::schematic::device_catalog::engine_only_xspice_devices()
                .iter()
                .find(|descriptor| descriptor.model_type == model_type)
                .expect("catalog descriptor");
            rspice_design::schematic::device_catalog::builtin_xspice_library_binding(descriptor)
                .expect("catalog binding")
        };
        let component = |binding| {
            Component::new(1, ComponentType::CellInstance, Point::origin())
                .with_library_cell(binding)
        };

        assert!(compatible_builtin_xspice_asset(&component(binding("astate")), &library).is_some());
        let nco = component(binding("nco"));
        assert!(compatible_builtin_xspice_asset(&nco, &library).is_some());
        assert_eq!(
            nco.artwork_pin_offsets().len(),
            8,
            "the NCO draws a lead for each of its seven control bits and its output"
        );
        let mut mismatched = binding("astate");
        mismatched
            .builtin_xspice
            .as_mut()
            .expect("built-in contract")
            .symbol_asset = "xspice_nco.svg".to_owned();
        assert!(
            compatible_builtin_xspice_asset(&component(mismatched), &library).is_none(),
            "artwork whose leads miss the terminals must not impersonate them"
        );
    }

    /// Every code model the Component shelf offers draws its own artwork at
    /// every width it takes: each of its leads ends on a terminal, every
    /// terminal is on the grid, and none is left without a lead. Past the
    /// widths its artwork was drawn for, a part draws its icon in a box that
    /// holds every terminal one lead length off its edge.
    #[test]
    fn every_shelf_code_model_draws_its_artwork_at_every_width_it_takes() {
        use rspice_design::schematic::device_catalog::{
            builtin_xspice_library_binding_with_vector_widths, builtin_xspice_vector_ports,
            engine_only_xspice_devices,
        };
        use rspice_design_model::symbol_pin::SymbolPinSide;
        use std::collections::BTreeMap;

        let library = SymbolLibrary::load_embedded().expect("symbol library");
        let mut shelf = 0;
        for descriptor in engine_only_xspice_devices()
            .iter()
            .filter(|descriptor| descriptor.category.is_some())
        {
            shelf += 1;
            let vectors = builtin_xspice_vector_ports(descriptor).expect("vector contract");
            // The catalog's own widths, then each vector port alone at each
            // width from its fewest past every lead its artwork draws, and at
            // its most.
            let mut placements = vec![BTreeMap::new()];
            for port in &vectors {
                let most = port.maximum.unwrap_or(port.default_width);
                let widths = (port.minimum..=most.min(port.minimum + 8)).chain([most]);
                placements.extend(widths.map(|width| BTreeMap::from([(port.name.clone(), width)])));
            }
            let grows = vectors
                .iter()
                .any(|port| port.maximum != Some(port.minimum));
            for widths in placements {
                let binding =
                    builtin_xspice_library_binding_with_vector_widths(descriptor, &widths)
                        .unwrap_or_else(|error| panic!("{}: {error}", descriptor.model_type));
                let component = Component::new(1, ComponentType::CellInstance, Point::origin())
                    .with_library_cell(binding);
                let name = format!("{} at {widths:?}", descriptor.model_type);
                assert!(
                    compatible_builtin_xspice_asset(&component, &library).is_some(),
                    "{name}: its artwork must end its leads on its terminals"
                );
                let pins = component.instance_block_pins();
                assert_eq!(
                    pins.len(),
                    component
                        .library_cell
                        .as_ref()
                        .map_or(0, |cell| cell.terminal_order.len())
                );
                for pin in &pins {
                    assert_eq!(
                        (pin.offset.x % 10, pin.offset.y % 10),
                        (0, 0),
                        "{name}: {pin:?} is off the grid"
                    );
                }
                let grown = component
                    .catalog_artwork()
                    .and_then(|artwork| artwork.grown_box());
                let at_catalog_widths = widths.iter().all(|(port, &width)| {
                    vectors
                        .iter()
                        .any(|vector| vector.name == *port && vector.default_width == width)
                });
                assert!(
                    grown.is_some() || !grows || at_catalog_widths,
                    "{name}: past its drawn widths a part draws its icon in a box"
                );
                let Some(((low, high), [left, right, top, bottom])) = grown else {
                    continue;
                };
                for pin in &pins {
                    let (x, y) = (pin.offset.x, pin.offset.y);
                    let on_box = match pin.side {
                        SymbolPinSide::Left => x == low.x - left && (low.y..=high.y).contains(&y),
                        SymbolPinSide::Right => {
                            x == high.x + right && (low.y..=high.y).contains(&y)
                        }
                        SymbolPinSide::Top => y == low.y - top && (low.x..=high.x).contains(&x),
                        SymbolPinSide::Bottom => {
                            y == high.y + bottom && (low.x..=high.x).contains(&x)
                        }
                    };
                    assert!(
                        on_box,
                        "{name}: {pin:?} must stand one lead off the box {low:?}-{high:?}"
                    );
                }
            }
        }
        assert!(shelf > 0, "the shelf offers code models");
    }

    /// Every functional part, drawn with each input count it takes, is drawn
    /// from its own artwork, undistorted, with each lead ending on a terminal.
    #[test]
    fn every_functional_part_draws_its_artwork_on_its_terminals() {
        use rspice_design::schematic::functional_catalog::{
            conform_functional_inputs, functional_library_binding, functional_parts,
        };
        let library = SymbolLibrary::load_embedded().expect("symbol library");
        for descriptor in functional_parts() {
            let counts = descriptor
                .inputs
                .map_or(0..=0, |inputs| inputs.fewest..=inputs.most);
            for inputs in counts {
                let mut component = Component::new(1, ComponentType::CellInstance, Point::origin())
                    .with_library_cell(functional_library_binding(descriptor));
                if inputs > 0 {
                    component.params = format!("INPUTS={inputs}");
                    conform_functional_inputs(&mut component).expect("a count it takes");
                }
                let name = format!("{} with {inputs} inputs", descriptor.display_name);
                assert!(
                    compatible_builtin_xspice_asset(&component, &library).is_some(),
                    "{name}: its artwork must end its leads on the part's terminals"
                );
                let asset = component
                    .builtin_artwork()
                    .and_then(|asset| library.get_asset(asset))
                    .expect("an embedded asset");
                assert_eq!(
                    component.artwork_dimensions(),
                    (asset.width() as i32, asset.height() as i32),
                    "{name}: its artwork must be drawn in the box it was authored for"
                );
            }
        }
    }

    /// A block widened for its pin names still carries its artwork out to the
    /// terminals, so nothing is left floating off the drawing.
    #[test]
    fn artwork_leads_extend_to_terminals_the_drawing_does_not_reach() {
        let descriptor = rspice_design::schematic::device_catalog::engine_only_xspice_devices()
            .iter()
            .find(|descriptor| descriptor.model_type == "d_fdiv")
            .expect("catalog descriptor");
        let binding =
            rspice_design::schematic::device_catalog::builtin_xspice_library_binding(descriptor)
                .expect("catalog binding");
        let component = Component::new(1, ComponentType::CellInstance, Point::origin())
            .with_library_cell(binding);

        let (width, _) = component.symbol_dimensions();
        assert!(
            width > rspice_design::symbol_generation::GENERATED_WIDTH,
            "freq_in/freq_out do not fit the nominal body"
        );
        let extensions = component.artwork_lead_extensions();
        assert_eq!(extensions.len(), 2, "{extensions:?}");
        for (edge, terminal) in extensions {
            assert_eq!(edge.y, terminal.y, "a lead extension must run straight");
            assert_eq!(
                edge.x.abs(),
                rspice_design::symbol_generation::GENERATED_WIDTH / 2
            );
            assert_eq!(terminal.x.abs(), width / 2);
        }
    }

    #[test]
    fn retained_probe_bounds_include_crosshair_and_reference_label() {
        let probe =
            SchematicProbe::new(8, Point::new(100, 50), "V(OUT)", Some("V(OUT)".to_owned()))
                .unwrap();
        let (min, max) = probe_world_bounds(&probe);

        assert!(min.x < probe.position.x);
        assert!(min.y < probe.position.y);
        assert!(max.y > probe.position.y);
        assert!(
            max.x - probe.position.x
                > i32::try_from(probe.reference.chars().count()).unwrap_or(i32::MAX),
            "fit and culling bounds must retain the complete reference label"
        );
    }

    #[test]
    fn probe_hit_target_remains_usable_at_low_and_high_zoom() {
        let probe = SchematicProbe::new(8, Point::new(10, 20), "V(OUT)", None).unwrap();
        for zoom in [0.1, 3.0] {
            let viewport = Viewport {
                offset: Pos2::new(7.0, 11.0),
                zoom,
                bounds: Rect::from_min_size(Pos2::new(100.0, 200.0), Vec2::splat(400.0)),
            };
            let pointer = viewport.schematic_to_screen(probe.position) + Vec2::new(10.0, 0.0);

            assert_eq!(
                probe_at_screen(&viewport, std::slice::from_ref(&probe), pointer),
                Some(8)
            );
        }
    }

    /// The name tag up and right of a probe's dot is what the eye goes to;
    /// a click on it took nothing once the tag stood clear of the circle
    /// round the dot. It takes the probe at every working zoom, and a click
    /// past the tag's end still takes nothing.
    #[test]
    fn a_click_on_a_probes_name_takes_the_probe() {
        let probe = SchematicProbe::new(8, Point::new(10, 20), "V(OUT)", None).unwrap();
        for zoom in [1.0, 2.0, 4.0] {
            let viewport = Viewport {
                offset: Pos2::new(7.0, 11.0),
                zoom,
                bounds: Rect::from_min_size(Pos2::new(100.0, 200.0), Vec2::splat(400.0)),
            };
            let at = viewport.schematic_to_screen(probe.position);
            let on_name = at + Vec2::new(17.0, -14.0) * zoom;
            let past_name = at + Vec2::new(40.0, -14.0) * zoom;
            assert_eq!(
                probe_at_screen(&viewport, std::slice::from_ref(&probe), on_name),
                Some(8),
                "a click on the name at zoom {zoom}"
            );
            assert_eq!(
                probe_at_screen(&viewport, std::slice::from_ref(&probe), past_name),
                None,
                "a click past the name at zoom {zoom}"
            );
        }
    }

    #[test]
    fn a_conductor_is_one_path_snapped_like_a_line_segment() {
        // A one-pixel stroke snaps its centreline to pixel centres, and each
        // open end is pulled a quarter pixel inward before rounding: exactly
        // what egui does to a `LineSegment`, so wires and pin leads agree.
        let stroke = Stroke::new(1.0, egui::Color32::WHITE);
        let shapes = conductor_shapes(
            vec![
                Pos2::new(10.0, 10.0),
                Pos2::new(10.0, 10.0),
                Pos2::new(10.0, 50.0),
                Pos2::new(50.0, 50.0),
            ],
            stroke,
            1.0,
        );
        let [Shape::Path(path)] = shapes.as_slice() else {
            panic!("a conductor is one path, never a segment per vertex pair");
        };
        assert!(!path.closed);
        assert_eq!(
            path.points,
            vec![
                Pos2::new(10.5, 10.5),
                Pos2::new(10.5, 50.5),
                Pos2::new(49.5, 50.5)
            ]
        );
        assert!((path.stroke.width - 1.0).abs() < f32::EPSILON);

        assert!(
            conductor_shapes(vec![Pos2::new(3.0, 3.0), Pos2::new(3.0, 3.0)], stroke, 1.0)
                .is_empty(),
            "a degenerate conductor paints nothing"
        );

        // A path that folds straight back is two runs, never one flared join.
        let folded = conductor_shapes(
            vec![
                Pos2::new(10.0, 10.0),
                Pos2::new(10.0, 50.0),
                Pos2::new(10.0, 30.0),
            ],
            stroke,
            1.0,
        );
        assert_eq!(folded.len(), 2);
    }

    #[test]
    fn conductors_chain_only_where_exactly_two_ends_meet() {
        let corner = [Point::new(0, 0), Point::new(0, 10)];
        let continuation = [Point::new(0, 10), Point::new(10, 10)];
        let chained = chain_conductors([&corner[..], &continuation[..]]);
        assert_eq!(
            chained,
            vec![vec![
                Point::new(0, 0),
                Point::new(0, 10),
                Point::new(10, 10)
            ]]
        );

        // Authoring direction does not matter: a continuation drawn towards
        // the shared end is turned around.
        let reversed = [Point::new(10, 10), Point::new(0, 10)];
        let chained = chain_conductors([&corner[..], &reversed[..]]);
        assert_eq!(
            chained,
            vec![vec![
                Point::new(0, 0),
                Point::new(0, 10),
                Point::new(10, 10)
            ]]
        );

        // Three ends at a point are a junction; nothing chains there.
        let third = [Point::new(0, 10), Point::new(0, 20)];
        let chained = chain_conductors([&corner[..], &continuation[..], &third[..]]);
        assert_eq!(chained.len(), 3);

        // An end on another conductor's interior vertex is not a shared end.
        let bent = [Point::new(0, 0), Point::new(0, 10), Point::new(10, 10)];
        let onto_vertex = [Point::new(-10, 10), Point::new(0, 10)];
        assert_eq!(chain_conductors([&bent[..], &onto_vertex[..]]).len(), 2);

        // A continuation that folds straight back keeps both conductors apart.
        let fold = [Point::new(0, 10), Point::new(0, 5)];
        assert_eq!(chain_conductors([&corner[..], &fold[..]]).len(), 2);

        // Collinear pieces, a wire split at a former junction, become one run.
        let left = [Point::new(0, 0), Point::new(10, 0)];
        let right = [Point::new(10, 0), Point::new(20, 0)];
        assert_eq!(
            chain_conductors([&left[..], &right[..]]),
            vec![vec![Point::new(0, 0), Point::new(10, 0), Point::new(20, 0)]]
        );
    }

    #[test]
    fn wire_screen_hit_quantizes_along_the_conductor_to_the_grid_pitch() {
        let viewport = Viewport {
            offset: Pos2::ZERO,
            zoom: 2.0,
            bounds: Rect::from_min_size(Pos2::ZERO, Vec2::splat(400.0)),
        };

        let on_grid = Wire::segment(5, Point::new(0, 10), Point::new(40, 10));
        let pointer = viewport.schematic_to_screen(Point::new(17, 10)) + Vec2::new(0.0, 2.0);
        let hit = nearest_wire_screen_hit(&viewport, &[on_grid], pointer, 4.0, Some(10)).unwrap();
        assert_eq!(hit.attachment, Some(Point::new(20, 10)));

        // Only the coordinate along the conductor is quantized: a conductor
        // that is itself off the grid keeps the attachment on its body.
        let off_grid = Wire::segment(6, Point::new(0, 13), Point::new(40, 13));
        let pointer = viewport.schematic_to_screen(Point::new(17, 13));
        let hit = nearest_wire_screen_hit(&viewport, &[off_grid], pointer, 4.0, Some(10)).unwrap();
        assert_eq!(hit.attachment, Some(Point::new(20, 13)));

        // An endpoint the pointer is nearer to beats the grid point.
        let stub = Wire::segment(7, Point::new(3, 0), Point::new(3, 4));
        let pointer = viewport.schematic_to_screen(Point::new(3, 4)) + Vec2::new(0.0, 6.0);
        let hit = nearest_wire_screen_hit(&viewport, &[stub], pointer, 8.0, Some(10)).unwrap();
        assert_eq!(hit.attachment, Some(Point::new(3, 4)));

        // A diagonal conductor between grid points attaches on a grid point
        // of its own body.
        let diagonal = Wire::segment(8, Point::new(0, 0), Point::new(40, 40));
        let pointer = viewport.schematic_to_screen(Point::new(18, 18));
        let hit = nearest_wire_screen_hit(&viewport, &[diagonal], pointer, 4.0, Some(10)).unwrap();
        assert_eq!(hit.attachment, Some(Point::new(20, 20)));
    }

    #[test]
    fn wire_screen_hit_respects_viewport_origin_and_rejects_fractional_diagonal_attachment() {
        let viewport = Viewport {
            offset: Pos2::new(17.0, 23.0),
            zoom: 2.0,
            bounds: Rect::from_min_size(Pos2::new(100.0, 200.0), Vec2::splat(400.0)),
        };
        let horizontal = Wire::segment(5, Point::new(0, 10), Point::new(20, 10));
        let pointer = viewport.schematic_to_screen(Point::new(7, 10)) + Vec2::new(0.0, 2.0);

        let hit = nearest_wire_screen_hit(&viewport, &[horizontal], pointer, 4.0, None).unwrap();
        assert_eq!(hit.wire_id, 5);
        assert_eq!(hit.attachment, Some(Point::new(7, 10)));

        let diagonal = Wire::segment(6, Point::new(0, 0), Point::new(2, 1));
        let fractional = viewport.schematic_to_screen(Point::origin()) + Vec2::new(2.0, 1.0);
        let hit = nearest_wire_screen_hit(&viewport, &[diagonal], fractional, 1.0, None).unwrap();
        assert_eq!(hit.wire_id, 6);
        assert_eq!(hit.attachment, None);
    }

    #[test]
    fn nearest_lattice_point_handles_extreme_diagonal_coordinates() {
        assert_eq!(
            rspice_design::schematic::bus::nearest_lattice_point_on_segment(
                Point::origin(),
                Point::new(i32::MIN, i32::MIN),
                Point::new(i32::MAX, i32::MAX),
            ),
            Point::origin()
        );
    }

    #[test]
    fn bus_hit_testing_uses_radius_projection_and_durable_tie_breaking() {
        let declaration = BusDeclaration::parse("DATA[7:0]").unwrap();
        let buses = vec![
            Bus::segment(
                9,
                Point::new(0, 0),
                Point::new(20, 0),
                Some(declaration.clone()),
            )
            .unwrap(),
            Bus::segment(4, Point::new(0, 0), Point::new(20, 0), Some(declaration)).unwrap(),
        ];

        assert_eq!(
            nearest_bus_hit(&buses, Point::new(7, 2), 2),
            Some(BusHit {
                bus_id: 4,
                point: Point::new(7, 0),
                segment_start: Point::new(0, 0),
                segment_end: Point::new(20, 0),
            })
        );
        assert!(nearest_bus_hit(&buses, Point::new(7, 2), 1).is_none());
    }

    #[test]
    fn bus_tap_hit_testing_covers_the_routed_path_and_breaks_ties_by_id() {
        let bus = Bus::segment(
            1,
            Point::new(0, 0),
            Point::new(20, 0),
            Some(BusDeclaration::parse("DATA[7:0]").unwrap()),
        )
        .unwrap();
        let make_tap = |id| {
            BusTap::new(
                id,
                &bus,
                Point::new(10, 0),
                Point::new(10, 10),
                BusSlice::parse("DATA[3]").unwrap(),
                BusTapOrientation::Down,
            )
            .unwrap()
        };
        let taps = vec![make_tap(8), make_tap(3)];

        assert_eq!(bus_tap_at(&taps, Point::new(11, 6), 1), Some(3));
        assert_eq!(bus_tap_at(&taps, Point::new(12, 6), 1), None);
    }
}
