//! Net-label canvas geometry, painting, and exact pointer hit testing.
//!
//! The mockup presents net names as compact amber monospace text offset just
//! above their electrical attachment point.  One layout function owns both
//! paint and hit geometry so selection never depends on an approximate
//! character-count box.
//!
//! An off-sheet connector is the same object with a direction tab drawn at
//! the far end of its name from its point. The tab reads the way the
//! schematic's port glyph does: the arrow
//! points at the label when signal arrives on this sheet and away from it when
//! signal leaves for another. Because the tab is part of the one decoration
//! rect, selection, hover and marquee bounds follow it with no second path.

use std::sync::Arc;

use egui::{Color32, Context, Galley, Painter, Pos2, Rect, Stroke, vec2};

use rspice_design::schematic::{
    label_layout::{
        self, CONNECTOR_TAB_GAP_WORLD, CONNECTOR_TAB_WIDTH_WORLD, LayoutPoint, LayoutRect,
        NET_LABEL_GLYPH_WIDTH_WORLD as LABEL_GLYPH_WIDTH_WORLD,
    },
    net_label::{NetLabel, NetLabelDrawing, NetLabelKind, SupplyDirection},
};
use rspice_design_model::{Point, design_management::CrossSheetPortDirection};
use rspice_ui_kit::palette::Palette;
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens::Tokens;

use super::drawing::{ConductorInk, draw_hover_outline, layout_pos, upward_rect};
use super::lod::{self, TextClass, TextLod};
use super::viewport::Viewport;

pub(crate) const LABEL_FONT_WORLD_SIZE: f32 = label_layout::NET_LABEL_FONT_WORLD;
const LABEL_LINE_HEIGHT_WORLD: f32 = 13.0;
const POINTER_SLOP: f32 = 2.5;
const PREVIEW_ALPHA: f32 = 0.55;

/// What stands where the name is drawn.
#[derive(Clone)]
enum LabelText {
    /// The shaped name.
    Shaped(Arc<Galley>),
    /// The name is below the legibility floor: a bar of this rect stands in
    /// for it, so the reader still sees that a name is attached here.
    Greeked(Rect),
}

#[derive(Clone)]
struct NetLabelScreenLayout {
    text: LabelText,
    attachment: Pos2,
    /// Half the diagonal of the attachment diamond, in points.
    attachment_radius: f32,
    /// The text box: the shaped galley's rect, or where it would be.
    text_rect: Rect,
    /// The corner a name read upward turns about.
    upward_about: Option<Pos2>,
    /// Present only for an off-sheet connector, and always inside
    /// `decoration_rect`.
    connector_tab: Option<(Rect, CrossSheetPortDirection)>,
    /// A supply symbol's stem and bar or arrow, in screen points; empty for
    /// any other label, and always inside `decoration_rect`.
    supply_glyph: Vec<[Pos2; 2]>,
    decoration_rect: Rect,
    attachment_hit_rect: Rect,
}

fn label_pos(label: &NetLabel) -> Pos2 {
    Pos2::new(label.pos.x as f32, label.pos.y as f32)
}

fn display_name(label: &NetLabel) -> &str {
    label_layout::net_label_display_name(label)
}

fn layout_rect(rect: LayoutRect) -> Rect {
    Rect::from_min_max(layout_pos(rect.min), layout_pos(rect.max))
}

/// The world corner a label's name stands on: the canvas hangs the shaped
/// name above it at every zoom.
fn name_corner_world(label: &NetLabel) -> Pos2 {
    layout_pos(label_layout::net_label_name_corner(label))
}

/// The one layout paint and hit testing share. A name below the legibility
/// floor greeks rather than disappearing, so a label is drawn, hoverable,
/// selectable and draggable at every zoom.
fn screen_layout(
    ctx: &Context,
    viewport: &Viewport,
    label: &NetLabel,
    color: Color32,
) -> NetLabelScreenLayout {
    let ppp = ctx.pixels_per_point();
    let zoom = viewport.zoom;
    let anchor = viewport.schematic_to_screen(label.pos);
    let corner = anchor + (name_corner_world(label) - label_pos(label)) * zoom;
    let name = display_name(label);
    let font_world = label_layout::net_label_font_world(label);
    let (text, text_rect) = match lod::text_lod(font_world, zoom, ppp, TextClass::Electrical) {
        TextLod::Draw(font_size) => {
            let galley = ctx.fonts_mut(|fonts| {
                rspice_ui_kit::text::layout_no_wrap(
                    fonts,
                    name,
                    theme::mono(font_size, FontWeight::Medium),
                    color,
                )
            });
            let text_min = corner - vec2(0.0, galley.size().y);
            let rect = Rect::from_min_size(text_min, galley.size());
            (LabelText::Shaped(galley), rect)
        }
        greek @ (TextLod::Greek(_) | TextLod::Hide) => {
            // An electrical name greeks rather than hides; `Hide` cannot
            // come back for it, and would take the thinnest bar if it did.
            let bar_height = match greek {
                TextLod::Greek(bar) => bar.height_pt,
                TextLod::Draw(_) | TextLod::Hide => 1.0 / ppp.max(f32::EPSILON),
            };
            let box_height = LABEL_LINE_HEIGHT_WORLD * font_world / LABEL_FONT_WORLD_SIZE * zoom;
            let text_min = corner - vec2(0.0, box_height);
            let width = lod::greek_bar_width_pt(
                name.chars().count(),
                LABEL_GLYPH_WIDTH_WORLD * font_world / LABEL_FONT_WORLD_SIZE,
                zoom,
                ppp,
            );
            let rect = Rect::from_min_size(text_min, vec2(width, box_height));
            let bar = Rect::from_min_size(
                Pos2::new(rect.left(), rect.center().y - bar_height * 0.5),
                vec2(width, bar_height),
            );
            (LabelText::Greeked(bar), rect)
        }
    };
    // A supply's name is centred on its pin, or ends short of a symbol
    // pointing left, by the shaped width, which the shared layout can only
    // estimate; past a symbol pointing right it starts where the layout says.
    let direction = label
        .kind
        .supply_direction()
        .filter(|_| label.drawing.is_native());
    let (text, text_rect) = if let Some(direction) = direction {
        let estimated_right =
            corner.x + display_name(label).chars().count() as f32 * LABEL_GLYPH_WIDTH_WORLD * zoom;
        let shift = match direction {
            SupplyDirection::Up | SupplyDirection::Down => {
                vec2(anchor.x - text_rect.center().x, 0.0)
            }
            SupplyDirection::Right => egui::Vec2::ZERO,
            SupplyDirection::Left => vec2(estimated_right - text_rect.right(), 0.0),
        };
        let text = match text {
            LabelText::Greeked(bar) => LabelText::Greeked(bar.translate(shift)),
            shaped @ LabelText::Shaped(_) => shaped,
        };
        (text, text_rect.translate(shift))
    } else {
        (text, text_rect)
    };
    let upward_about = label_layout::net_label_layout(label)
        .upward
        .then_some(corner);
    let (text, text_rect) = match upward_about {
        Some(corner) => (
            match text {
                LabelText::Greeked(bar) => LabelText::Greeked(upward_rect(corner, bar)),
                shaped @ LabelText::Shaped(_) => shaped,
            },
            upward_rect(corner, text_rect),
        ),
        None => (text, text_rect),
    };
    let mut supply_glyph = label_layout::supply_glyph_marks(label)
        .into_iter()
        .chain(label_layout::net_label_outline(label))
        .map(|marks| marks.map(|mark| anchor + (layout_pos(mark) - label_pos(label)) * zoom))
        .collect::<Vec<_>>();
    let attachment_radius = lod::diamond_half_pt(zoom);
    let attachment_rect =
        Rect::from_center_size(anchor, egui::Vec2::splat(attachment_radius * 2.0));
    let greeked = matches!(text, LabelText::Greeked(_));
    let connector_tab = label.kind.off_sheet_direction().map(|direction| {
        let width = if greeked {
            lod::greek_tab_width_pt(CONNECTOR_TAB_WIDTH_WORLD, zoom, ppp)
        } else {
            (CONNECTOR_TAB_WIDTH_WORLD * zoom).max(1.0)
        };
        let gap = CONNECTOR_TAB_GAP_WORLD * zoom;
        let min = if label_layout::connector_tab_leads(label) {
            text_rect.left_top() - vec2(gap + width, 0.0)
        } else {
            text_rect.right_top() + vec2(gap, 0.0)
        };
        let rect = Rect::from_min_size(min, egui::Vec2::new(width, text_rect.height()));
        (rect, direction)
    });
    let painted = match (&text, connector_tab) {
        (LabelText::Greeked(bar), Some((tab, _))) => bar.union(tab),
        (LabelText::Greeked(bar), None) => *bar,
        (LabelText::Shaped(_), Some((tab, _))) => text_rect.union(tab),
        (LabelText::Shaped(_), None) => text_rect,
    };
    let painted = supply_glyph
        .iter()
        .flatten()
        .fold(painted, |rect, point| rect.union(Rect::from_pos(*point)));
    // A leader paints behind the name. Its bounding box must not steal
    // clicks from every object between the text and the anchor.
    if let Some(leader) = label_layout::net_label_leader(label) {
        supply_glyph
            .push(leader.map(|point| anchor + (layout_pos(point) - label_pos(label)) * zoom));
    }
    NetLabelScreenLayout {
        text,
        attachment: anchor,
        attachment_radius,
        text_rect,
        upward_about,
        connector_tab,
        supply_glyph,
        decoration_rect: painted.expand(POINTER_SLOP),
        attachment_hit_rect: attachment_rect.expand(POINTER_SLOP),
    }
}

/// Paint the direction tab of an off-sheet connector.
///
/// The marks are the schematic port glyph's, scaled to the tab: an arrow whose
/// head sits at the end the signal travels toward, both heads when the net is
/// bidirectional, and a barred stem for a supply.
///
/// The tab is the connector's symbol, so it is stroked at the symbol weight
/// the level of detail gives this zoom: whole device pixels while thin, as
/// crisp as the body of the part beside it. (Paper, which has no pixels,
/// strokes it in proportion to its height.)
fn paint_connector_tab(
    painter: &Painter,
    zoom: f32,
    (rect, direction): (Rect, CrossSheetPortDirection),
    leads: bool,
    color: Color32,
) {
    let stroke = Stroke::new(
        lod::stroke_pt(
            lod::StrokeRole::Symbol,
            zoom,
            painter.pixels_per_point(),
            lod::Emphasis::Plain,
        ),
        color,
    );
    painter.rect_stroke(rect, 2.0, stroke, egui::StrokeKind::Inside);
    for segment in connector_tab_marks(rect, direction, leads) {
        painter.line_segment(segment, stroke);
    }
}

/// Letter where an off-sheet connector's partners stand beyond its tab, in
/// the dimmer ink of derived text and at the name's size, as KiCad letters
/// intersheet references beside a global label: after the tab, or before
/// one that `leads` its name.
fn paint_partner_reference(
    painter: &Painter,
    viewport: &Viewport,
    tab: Rect,
    leads: bool,
    partners: &str,
    font_size: f32,
    palette: &Palette,
) {
    let (at, galley) = partner_reference_galley(
        painter.ctx(),
        viewport,
        tab,
        leads,
        partners,
        font_size,
        palette.canvas_text_dim,
    );
    painter.galley(at, galley, palette.canvas_text_dim);
}

/// Where [`paint_partner_reference`] letters `partners`, and the lettering.
fn partner_reference_galley(
    ctx: &Context,
    viewport: &Viewport,
    tab: Rect,
    leads: bool,
    partners: &str,
    font_size: f32,
    color: Color32,
) -> (Pos2, Arc<Galley>) {
    let galley = ctx.fonts_mut(|fonts| {
        rspice_ui_kit::text::layout_no_wrap(
            fonts,
            partners,
            theme::mono(font_size, FontWeight::Regular),
            color,
        )
    });
    let gap = CONNECTOR_TAB_GAP_WORLD * viewport.zoom;
    let at = if leads {
        tab.left_top() - vec2(gap + galley.size().x, 0.0)
    } else {
        tab.right_top() + vec2(gap, 0.0)
    };
    let at = at + vec2(0.0, (tab.height() - galley.size().y) * 0.5);
    (at, galley)
}

/// Where the canvas letters `partners` after `label`'s tab, on screen;
/// `None` for a label without a tab, or where the lettering is too small to
/// draw at this zoom.
pub fn partner_reference_rect(
    ctx: &Context,
    viewport: &Viewport,
    label: &NetLabel,
    partners: &str,
) -> Option<Rect> {
    partner_reference_layout(ctx, viewport, label, partners)
        .map(|(at, galley)| Rect::from_min_size(at, galley.size()))
}

/// Which of the places an off-sheet connector's reference letters stands
/// under `pointer`, counted from the first, where the canvas letters
/// `partners` after `label`'s tab; `None` off the lettering. The places are
/// the reference's comma-separated items, such as `p2 B3` in
/// `[p2 B3, p4 A1]`.
pub fn partner_reference_at(
    ctx: &Context,
    viewport: &Viewport,
    label: &NetLabel,
    partners: &str,
    pointer: Pos2,
) -> Option<usize> {
    let (at, galley) = partner_reference_layout(ctx, viewport, label, partners)?;
    if !Rect::from_min_size(at, galley.size()).contains(pointer) {
        return None;
    }
    let index: usize = galley.cursor_from_pos(pointer - at).index.into();
    Some(
        partners
            .chars()
            .take(index)
            .filter(|character| *character == ',')
            .count(),
    )
}

/// [`partner_reference_galley`] for `label` as the canvas paints it.
fn partner_reference_layout(
    ctx: &Context,
    viewport: &Viewport,
    label: &NetLabel,
    partners: &str,
) -> Option<(Pos2, Arc<Galley>)> {
    let layout = screen_layout(ctx, viewport, label, Color32::WHITE);
    let (tab, _) = layout.connector_tab?;
    let TextLod::Draw(font_size) = lod::text_lod(
        label_layout::net_label_font_world(label),
        viewport.zoom,
        ctx.pixels_per_point(),
        TextClass::Electrical,
    ) else {
        return None;
    };
    Some(partner_reference_galley(
        ctx,
        viewport,
        tab,
        label_layout::connector_tab_leads(label),
        partners,
        font_size,
        Color32::WHITE,
    ))
}

/// The shared connector-tab marks (`label_layout::connector_tab_marks`), in
/// whatever space `rect` is in.
pub(crate) fn connector_tab_marks(
    rect: Rect,
    direction: CrossSheetPortDirection,
    leads: bool,
) -> Vec<[Pos2; 2]> {
    let rect = LayoutRect {
        min: LayoutPoint::new(rect.min.x, rect.min.y),
        max: LayoutPoint::new(rect.max.x, rect.max.y),
    };
    label_layout::connector_tab_marks(rect, direction, leads)
        .into_iter()
        .map(|[start, end]| [layout_pos(start), layout_pos(end)])
        .collect()
}

pub(super) fn draw_name_anchor(
    painter: &egui::Painter,
    anchor: egui::Pos2,
    radius: f32,
    color: egui::Color32,
) {
    painter.add(egui::Shape::convex_polygon(
        vec![
            anchor + vec2(0.0, -radius),
            anchor + vec2(radius, 0.0),
            anchor + vec2(0.0, radius),
            anchor + vec2(-radius, 0.0),
        ],
        color,
        Stroke::NONE,
    ));
}

pub fn draw_net_label(
    painter: &Painter,
    viewport: &Viewport,
    label: &NetLabel,
    selected: bool,
    hovered: bool,
    preview: bool,
    palette: &Palette,
) {
    draw_net_label_attached(
        painter,
        viewport,
        label,
        NetLabelPaint {
            selected,
            hovered,
            preview,
            attachment: None,
            partners: None,
        },
        palette,
    );
}

/// How a net label is painted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetLabelPaint<'a> {
    pub selected: bool,
    pub hovered: bool,
    /// A ghost of a label being placed or moved.
    pub preview: bool,
    /// The ink of the conductor the label attaches to, when it is drawn
    /// other than plain: the attachment diamond takes it, as a junction
    /// would. The text keeps its own colour.
    pub attachment: Option<ConductorInk>,
    /// Where an off-sheet connector's partners stand, such as `[p2 B3]`,
    /// lettered after its tab. It names other sheets, not this label, so it
    /// takes no part in selection; a click on it follows the connector
    /// ([`partner_reference_at`]).
    pub partners: Option<&'a str>,
}

/// The fill behind a selected label's text, over the canvas.
const SELECTION_FILL_ALPHA: f32 = 0.12;

pub fn draw_net_label_attached(
    painter: &Painter,
    viewport: &Viewport,
    label: &NetLabel,
    paint: NetLabelPaint<'_>,
    palette: &Palette,
) {
    let NetLabelPaint {
        selected,
        hovered,
        preview,
        attachment,
        partners,
    } = paint;
    // Text never takes the selection colour: a selected label keeps its
    // text colour and gets the selection rect.
    let text_color = if label.name.trim().is_empty() {
        palette.err
    } else if preview {
        palette.net_label.gamma_multiply(PREVIEW_ALPHA)
    } else {
        palette.net_label
    };
    let layout = screen_layout(painter.ctx(), viewport, label, text_color);

    if selected {
        painter.rect_filled(
            layout.decoration_rect,
            2.0,
            palette.canvas_select.gamma_multiply(SELECTION_FILL_ALPHA),
        );
        painter.rect_stroke(
            layout.decoration_rect,
            2.0,
            Stroke::new(1.0, palette.canvas_select),
            egui::StrokeKind::Inside,
        );
    } else if hovered && !preview {
        draw_hover_outline(painter, layout.decoration_rect.shrink(POINTER_SLOP));
    }

    let diamond = match attachment {
        Some(ink) if !preview => ink.colour(palette),
        Some(_) | None => text_color,
    };
    match label.drawing {
        NetLabelDrawing::Native => {
            draw_name_anchor(
                painter,
                layout.attachment,
                layout.attachment_radius,
                diamond,
            );
        }
        NetLabelDrawing::Lettered { .. }
        | NetLabelDrawing::Outlined { .. }
        | NetLabelDrawing::Artwork(_) => {}
        NetLabelDrawing::OpenPin => {
            let side = lod::open_pin_side_pt(viewport.zoom);
            painter.rect_stroke(
                Rect::from_center_size(layout.attachment, egui::Vec2::splat(side)),
                0.0,
                Stroke::new(
                    lod::stroke_pt(
                        lod::StrokeRole::Symbol,
                        viewport.zoom,
                        painter.pixels_per_point(),
                        lod::Emphasis::Plain,
                    ),
                    text_color,
                ),
                egui::StrokeKind::Middle,
            );
        }
    }
    // The filled marks of a drawing's power symbol, such as the solid
    // arrowhead of a negative rail: one mesh, so no seam shows between its
    // triangles, its edges smoothed by the strokes drawn over them.
    let fills = label_layout::net_label_fills(label);
    if !fills.is_empty() {
        let mut mesh = egui::Mesh::default();
        for triangle in fills {
            let first = mesh.vertices.len() as u32;
            for point in triangle {
                mesh.colored_vertex(
                    layout.attachment + (layout_pos(point) - label_pos(label)) * viewport.zoom,
                    text_color,
                );
            }
            mesh.add_triangle(first, first + 1, first + 2);
        }
        painter.add(egui::Shape::mesh(mesh));
    }
    if !layout.supply_glyph.is_empty() {
        // The rail's symbol, at the weight the level of detail gives a part's
        // body at this zoom.
        let stroke = Stroke::new(
            lod::stroke_pt(
                lod::StrokeRole::Symbol,
                viewport.zoom,
                painter.pixels_per_point(),
                lod::Emphasis::Plain,
            ),
            text_color,
        );
        for segment in &layout.supply_glyph {
            painter.line_segment(*segment, stroke);
        }
    }
    match layout.text {
        LabelText::Shaped(galley) => {
            if let Some(corner) = layout.upward_about {
                let upright = corner - vec2(0.0, galley.size().y);
                painter.add(
                    egui::epaint::TextShape::new(upright, galley, text_color)
                        .with_angle_and_anchor(
                            -std::f32::consts::FRAC_PI_2,
                            egui::Align2::LEFT_BOTTOM,
                        ),
                );
            } else {
                painter.galley(layout.text_rect.min, galley, text_color);
            }
            if let Some(connector_tab) = layout.connector_tab {
                let leads = label_layout::connector_tab_leads(label);
                paint_connector_tab(painter, viewport.zoom, connector_tab, leads, text_color);
                if let Some(partners) = partners.filter(|_| !preview)
                    && let TextLod::Draw(font_size) = lod::text_lod(
                        label_layout::net_label_font_world(label),
                        viewport.zoom,
                        painter.pixels_per_point(),
                        TextClass::Electrical,
                    )
                {
                    paint_partner_reference(
                        painter,
                        viewport,
                        connector_tab.0,
                        leads,
                        partners,
                        font_size,
                        palette,
                    );
                }
            }
        }
        LabelText::Greeked(bar) => {
            let ink = text_color.gamma_multiply(lod::GREEK_ALPHA);
            painter.rect_filled(bar, 0.0, ink);
            if let Some((tab, _)) = layout.connector_tab {
                // The tab keeps its outline; its arrow is below legibility.
                painter.rect_stroke(
                    tab,
                    0.0,
                    Stroke::new(1.0 / painter.pixels_per_point(), ink),
                    egui::StrokeKind::Inside,
                );
            }
        }
    }
}

/// Only the lettering can start a text-only drag. The attachment diamond
/// still picks up the label itself, even when the two are very close.
pub(super) fn draggable_name_at(
    ctx: &Context,
    viewport: &Viewport,
    label: &NetLabel,
    at: Pos2,
) -> bool {
    if label.kind != NetLabelKind::Local || !label.drawing.is_native() {
        return false;
    }
    let layout = screen_layout(ctx, viewport, label, Tokens::get(ctx).color.net_label);
    layout.text_rect.expand(POINTER_SLOP).contains(at) && !layout.attachment_hit_rect.contains(at)
}

/// The same displacement drives the preview and the single edit on release.
/// Going back to the starting point preserves an automatic placement.
pub fn dragged_name_offset(label: &NetLabel, delta: Point) -> Option<Point> {
    if delta == Point::origin() {
        return label.text_offset;
    }
    let at = label.text_offset.unwrap_or(Point::origin());
    Some(Point::new(
        at.x.saturating_add(delta.x).clamp(-1000, 1000),
        at.y.saturating_add(delta.y).clamp(-1000, 1000),
    ))
}

/// Return the topmost label whose exact shaped-text bounds contain the pointer.
/// Reverse order matches paint order when labels overlap.
pub fn net_label_at(
    ctx: &Context,
    viewport: &Viewport,
    labels: &[NetLabel],
    pointer: Pos2,
) -> Option<u64> {
    let color = Tokens::get(ctx).color.net_label;
    labels.iter().rev().find_map(|label| {
        let layout = screen_layout(ctx, viewport, label, color);
        (layout.decoration_rect.contains(pointer) || layout.attachment_hit_rect.contains(pointer))
            .then_some(label.id)
    })
}

#[cfg(any(test, feature = "test-support"))]
pub fn hit_bounds(ctx: &Context, viewport: &Viewport, label: &NetLabel) -> Option<Rect> {
    let layout = screen_layout(ctx, viewport, label, Tokens::get(ctx).color.net_label);
    Some(layout.decoration_rect.union(layout.attachment_hit_rect))
}

/// Intrinsic world-space bounds used by fit-to-content and marquee selection.
/// Pointer hit testing deliberately uses the exact shaped screen galley above.
pub fn world_bounds(label: &NetLabel) -> (Point, Point) {
    let glyphs = display_name(label).chars().count() as f32;
    let corner = name_corner_world(label);
    let font_ratio = label_layout::net_label_font_world(label) / LABEL_FONT_WORLD_SIZE;
    let tab_width = if label.kind.off_sheet_direction().is_some() {
        CONNECTOR_TAB_GAP_WORLD + CONNECTOR_TAB_WIDTH_WORLD
    } else {
        0.0
    };
    // A tab that leads its name stands before it, any other after it.
    let (before, after) = if label_layout::connector_tab_leads(label) {
        (tab_width, 0.0)
    } else {
        (0.0, tab_width)
    };
    let text = Rect::from_min_max(
        Pos2::new(
            corner.x - before,
            corner.y - LABEL_LINE_HEIGHT_WORLD * font_ratio,
        ),
        Pos2::new(
            corner.x + glyphs * LABEL_GLYPH_WIDTH_WORLD * font_ratio + after,
            corner.y,
        ),
    );
    let mut bounds = text.union(Rect::from_pos(label_pos(label)));
    if let Some(glyph) = label_layout::supply_glyph_rect(label) {
        bounds = bounds.union(layout_rect(glyph));
    }
    for point in label_layout::net_label_outline(label).iter().flatten() {
        bounds = bounds.union(Rect::from_pos(layout_pos(*point)));
    }
    (
        Point::new(bounds.min.x.floor() as i32, bounds.min.y.floor() as i32),
        Point::new(bounds.max.x.ceil() as i32, bounds.max.y.ceil() as i32),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Id, LayerId, Order, Vec2};
    use rspice_ui_kit::raster::HeadlessContext as _;

    fn viewport() -> Viewport {
        Viewport {
            offset: Pos2::ZERO,
            zoom: 2.0,
            bounds: Rect::from_min_size(Pos2::ZERO, Vec2::splat(400.0)),
        }
    }

    fn initialized_context() -> Context {
        let ctx = Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        let _ = ctx.run_headless(egui::RawInput::default(), |_| {});
        ctx
    }

    #[test]
    fn net_text_drag_excludes_the_diamond_and_space_under_a_leader() {
        let ctx = initialized_context();
        let view = viewport();
        let mut label = NetLabel::new(42, Point::new(40, 40), "SCLK");
        assert_eq!(dragged_name_offset(&label, Point::origin()), None);
        label.text_offset = dragged_name_offset(&label, Point::new(40, 40));
        assert_eq!(
            dragged_name_offset(&label, Point::new(-5, -5)),
            Some(Point::new(35, 35))
        );
        let layout = screen_layout(&ctx, &view, &label, Tokens::get(&ctx).color.net_label);
        assert!(draggable_name_at(
            &ctx,
            &view,
            &label,
            layout.text_rect.center()
        ));
        assert!(!draggable_name_at(&ctx, &view, &label, layout.attachment));
        let gap = layout.attachment.lerp(layout.text_rect.center(), 0.5);
        assert_eq!(
            net_label_at(&ctx, &view, std::slice::from_ref(&label), gap),
            None
        );
        label.kind =
            NetLabel::off_sheet(44, Point::origin(), "out", CrossSheetPortDirection::Output).kind;
        assert!(!draggable_name_at(
            &ctx,
            &view,
            &label,
            layout.text_rect.center()
        ));
    }

    #[test]
    fn shaped_text_bounds_are_the_single_pointer_hit_authority() {
        let ctx = initialized_context();
        let viewport = viewport();
        let label = NetLabel::new(41, Point::new(40, 30), "afe_out");
        let color = Tokens::get(&ctx).color.net_label;
        let layout = screen_layout(&ctx, &viewport, &label, color);
        let hit_bounds = layout.decoration_rect.union(layout.attachment_hit_rect);

        assert_eq!(
            net_label_at(
                &ctx,
                &viewport,
                std::slice::from_ref(&label),
                layout.text_rect.center()
            ),
            Some(41)
        );
        assert_eq!(
            net_label_at(
                &ctx,
                &viewport,
                std::slice::from_ref(&label),
                hit_bounds.right_bottom() + Vec2::splat(0.1),
            ),
            None
        );
    }

    /// Zoomed out to a quarter, a net name is below the legibility floor. It
    /// greeks into a bar, keeps its attachment diamond at the floor size, and
    /// stays under the pointer: bar, tab and diamond are all hit.
    #[test]
    fn a_greeked_label_keeps_its_diamond_and_stays_pickable() {
        let viewport = Viewport {
            offset: Pos2::new(40.0, 60.0),
            zoom: 0.25,
            bounds: Rect::from_min_size(Pos2::ZERO, Vec2::new(160.0, 100.0)),
        };
        let label = NetLabel::off_sheet(
            11,
            Point::new(0, 0),
            "VOUT",
            rspice_design_model::design_management::CrossSheetPortDirection::Output,
        );
        let mut layout = None;
        let canvas = rspice_ui_kit::raster::render(Vec2::new(160.0, 100.0), |ui, background| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(background))
                .show(ui, |ui| {
                    let painter = ui.painter();
                    let palette = Tokens::get(painter.ctx()).color;
                    let color = palette.net_label;
                    layout = Some(screen_layout(painter.ctx(), &viewport, &label, color));
                    draw_net_label(painter, &viewport, &label, false, false, false, &palette);
                });
        });
        let layout = layout.expect("laid out");
        let LabelText::Greeked(bar) = layout.text else {
            panic!("a quarter-zoom net name greeks");
        };
        assert_eq!(layout.attachment_radius, 3.0, "the diamond is at its floor");
        let (tab, _) = layout.connector_tab.expect("connector tab");
        assert!(tab.width() >= 4.0, "the tab is at least 4 dpx wide");

        let ink = |rect: Rect| {
            canvas
                .pixels_in(rect)
                .filter(|pixel| *pixel != canvas.background())
                .count()
        };
        let diamond = Rect::from_center_size(layout.attachment, Vec2::splat(4.0));
        assert!(ink(diamond) >= 4, "the diamond is painted");
        assert!(ink(bar.expand(0.5)) >= 3, "the bar is painted");

        let ctx = initialized_context();
        let labels = std::slice::from_ref(&label);
        for (what, point) in [
            ("bar", bar.center()),
            ("tab", tab.center()),
            ("diamond", layout.attachment),
        ] {
            assert_eq!(
                net_label_at(&ctx, &viewport, labels, point),
                Some(11),
                "the greeked {what} is pickable"
            );
        }
    }

    #[test]
    fn selected_and_preview_treatments_do_not_change_label_geometry() {
        let ctx = initialized_context();
        let viewport = viewport();
        let label = NetLabel::new(7, Point::new(20, 20), "sensor_p");
        let painter = Painter::new(
            ctx.clone(),
            LayerId::new(Order::Foreground, Id::new("net-label-treatment-test")),
            viewport.bounds,
        );
        let before = hit_bounds(&ctx, &viewport, &label).expect("visible label");
        let palette = Tokens::get(&ctx).color;

        draw_net_label(&painter, &viewport, &label, true, false, false, &palette);
        draw_net_label(&painter, &viewport, &label, false, false, true, &palette);

        let after = hit_bounds(&ctx, &viewport, &label).expect("visible label");
        assert_eq!(before, after);
    }

    #[test]
    fn intrinsic_bounds_include_the_mockup_text_offset() {
        let label = NetLabel::new(3, Point::new(100, 80), "OUT");
        let (min, max) = world_bounds(&label);
        assert_eq!(min.x, label.pos.x);
        assert!(max.x > min.x);
        assert_eq!(max.y, label.pos.y);
        assert!(min.y < max.y);
    }

    #[test]
    fn invalid_empty_label_remains_visible_and_pointer_addressable() {
        let ctx = initialized_context();
        let viewport = viewport();
        let label = NetLabel::new(9, Point::new(30, 30), "   ");
        let bounds = hit_bounds(&ctx, &viewport, &label).expect("invalid label stays visible");

        assert_eq!(
            net_label_at(
                &ctx,
                &viewport,
                std::slice::from_ref(&label),
                bounds.center()
            ),
            Some(label.id)
        );
        let (min, max) = world_bounds(&label);
        assert!(max.x - min.x > 1);
    }

    #[test]
    fn the_connector_tab_is_inside_the_one_decoration_rect_that_hit_testing_reads() {
        let ctx = initialized_context();
        let viewport = viewport();
        let connector = NetLabel::off_sheet(
            5,
            Point::new(50, 40),
            "BIAS",
            rspice_design_model::design_management::CrossSheetPortDirection::Output,
        );
        let color = Tokens::get(&ctx).color.net_label;
        let layout = screen_layout(&ctx, &viewport, &connector, color);
        let (tab, _) = layout
            .connector_tab
            .expect("an off-sheet connector has a tab");

        assert!(tab.left() > layout.text_rect.right());
        assert!(layout.decoration_rect.contains_rect(tab));
        assert_eq!(
            net_label_at(
                &ctx,
                &viewport,
                std::slice::from_ref(&connector),
                tab.center()
            ),
            Some(5),
            "the painted tab must be pointer-addressable"
        );
        assert_eq!(
            net_label_at(
                &ctx,
                &viewport,
                std::slice::from_ref(&connector),
                Pos2::new(layout.decoration_rect.right() + 1.0, tab.center().y),
            ),
            None,
            "one pixel outside the decoration rect must miss"
        );

        let local = NetLabel::new(5, Point::new(50, 40), "BIAS");
        let plain = screen_layout(&ctx, &viewport, &local, color);
        assert!(plain.connector_tab.is_none());
        assert!(plain.decoration_rect.width() < layout.decoration_rect.width());
        assert_eq!(plain.text_rect, layout.text_rect);
    }

    /// A supply symbol's stem and bar or arrow stand inside the one rect hit
    /// testing reads, whichever way it is turned; its name stands level past
    /// the bar or arrow, centred on the pin above or below it or beside it;
    /// and the marquee and fit bounds reach the glyph's far end.
    #[test]
    fn a_supply_glyph_is_inside_the_decoration_rect_and_the_world_bounds() {
        use rspice_design::schematic::net_label::{NetLabelKind, SupplyDirection, SupplyGlyph};
        use rspice_design::schematic::rotation::Rotation;
        let ctx = initialized_context();
        let viewport = viewport();
        let color = Tokens::get(&ctx).color.net_label;
        for glyph in [SupplyGlyph::Bar, SupplyGlyph::Arrow, SupplyGlyph::Down] {
            for rotation in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
                let mut label = NetLabel::supply(9, Point::new(50, 40), "VDD", glyph);
                label.kind = NetLabelKind::Supply { glyph, rotation };
                let case = format!("{glyph:?} turned {rotation:?}");
                let layout = screen_layout(&ctx, &viewport, &label, color);
                assert!(
                    layout.supply_glyph.len() >= 2,
                    "{case}: a stem and a bar or arrow"
                );
                for point in layout.supply_glyph.iter().flatten() {
                    assert!(layout.decoration_rect.contains(*point), "{case}: {point:?}");
                }
                let stem_end = layout.supply_glyph[0][1];
                let text = layout.text_rect;
                let pin = layout.attachment;
                match SupplyDirection::of(glyph, rotation) {
                    SupplyDirection::Up => assert!(
                        (text.center().x - pin.x).abs() < 0.5 && text.bottom() < stem_end.y,
                        "{case}: the name is centred over the symbol"
                    ),
                    SupplyDirection::Down => assert!(
                        (text.center().x - pin.x).abs() < 0.5 && text.top() > stem_end.y,
                        "{case}: the name is centred under the symbol"
                    ),
                    SupplyDirection::Right => assert!(
                        text.left() > stem_end.x && text.top() < pin.y && text.bottom() > pin.y,
                        "{case}: the name stands right of the symbol"
                    ),
                    SupplyDirection::Left => assert!(
                        text.right() < stem_end.x && text.top() < pin.y && text.bottom() > pin.y,
                        "{case}: the name stands left of the symbol"
                    ),
                }
                let (min, max) = world_bounds(&label);
                let glyph_rect =
                    label_layout::supply_glyph_rect(&label).expect("a supply has a glyph");
                assert!(min.x as f32 <= glyph_rect.min.x && max.x as f32 >= glyph_rect.max.x);
                assert!(min.y as f32 <= glyph_rect.min.y && max.y as f32 >= glyph_rect.max.y);
            }
        }
        let plain = NetLabel::new(9, Point::new(50, 40), "VDD");
        assert!(
            screen_layout(&ctx, &viewport, &plain, color)
                .supply_glyph
                .is_empty()
        );
    }

    #[test]
    fn intrinsic_bounds_reserve_the_connector_tab_so_marquee_and_fit_agree_with_paint() {
        let local = NetLabel::new(1, Point::new(0, 0), "BIAS");
        let connector = NetLabel::off_sheet(
            1,
            Point::new(0, 0),
            "BIAS",
            rspice_design_model::design_management::CrossSheetPortDirection::Input,
        );
        let (local_min, local_max) = world_bounds(&local);
        let (connector_min, connector_max) = world_bounds(&connector);

        assert_eq!(local_min, connector_min);
        assert!(connector_max.x > local_max.x);
    }
}
