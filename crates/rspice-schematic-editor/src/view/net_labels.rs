//! Net-label canvas geometry, painting, and exact pointer hit testing.
//!
//! The mockup presents net names as compact amber monospace text offset just
//! above their electrical attachment point.  One layout function owns both
//! paint and hit geometry so selection never depends on an approximate
//! character-count box.
//!
//! An off-sheet connector is a flag on the end of its wire, its name inside
//! ([`label_layout::net_label_flag`]), and so is a drawing's global label.
//! The flag is the one decoration rect, so selection, hover and marquee
//! bounds follow it with no second path.

use std::borrow::Borrow;
use std::sync::Arc;

use egui::{Color32, Context, Galley, Painter, Pos2, Rect, Stroke, vec2};

use rspice_design::schematic::{
    label_layout::{self, LayoutRect, NET_LABEL_GLYPH_WIDTH_WORLD as LABEL_GLYPH_WIDTH_WORLD},
    net_label::{NetLabel, NetLabelDrawing, NetLabelKind, SupplyDirection},
    off_sheet_references::PartnerReference,
};
use rspice_design_model::Point;
use rspice_ui_kit::palette::Palette;
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens::Tokens;

use super::drawing::{draw_hover_outline, layout_pos, text_align, upward_rect};
use super::lod::{self, TextClass, TextLod};
use super::viewport::Viewport;

pub(crate) const LABEL_FONT_WORLD_SIZE: f32 = label_layout::NET_LABEL_FONT_WORLD;
const LABEL_LINE_HEIGHT_WORLD: f32 = 13.0;
const POINTER_SLOP: f32 = 2.5;
/// How far outside its own box a label still takes the pointer, in points:
/// its diamond at the largest it is drawn, the slop round it, and the
/// rounding of its marks to the screen.
pub(super) const PICK_REACH_POINTS: f32 = 10.0;
const PREVIEW_ALPHA: f32 = 0.55;
/// How far a flag's fill stands off the canvas, toward its text: enough to
/// hide the grid behind the name.
const FLAG_FILL_TINT: f32 = 0.06;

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
    /// The corners of the flag the name stands in, on whole pixels, with
    /// `decoration_rect` round them; `None` for a label that is no flag.
    flag: Option<[Pos2; 6]>,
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
        .map(|marks| marks.map(|mark| anchor + (layout_pos(mark) - label_pos(label)) * zoom))
        .collect::<Vec<_>>();
    let attachment_radius = lod::diamond_half_pt(zoom);
    let attachment_rect =
        Rect::from_center_size(anchor, egui::Vec2::splat(attachment_radius * 2.0));
    let flag = label_layout::net_label_flag(label).map(|flag| {
        // Its edges on whole pixels, and its point on the ones its wire is
        // drawn on.
        let stroke = symbol_stroke(zoom, ppp, color);
        let mut foot = anchor;
        stroke.round_center_to_pixel(ppp, &mut foot.x);
        stroke.round_center_to_pixel(ppp, &mut foot.y);
        flag.corners.map(|corner| {
            foot + ((layout_pos(corner) - label_pos(label)) * zoom * ppp).round() / ppp
        })
    });
    let painted = match (&text, flag) {
        (_, Some(corners)) => Rect::from_points(&corners),
        (LabelText::Greeked(bar), None) => *bar,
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
        flag,
        supply_glyph,
        decoration_rect: painted.expand(POINTER_SLOP),
        attachment_hit_rect: attachment_rect.expand(POINTER_SLOP),
    }
}

/// The stroke of a label's own marks: a rail's symbol or a flag's outline, at
/// the weight the level of detail gives a part's body at this zoom.
fn symbol_stroke(zoom: f32, ppp: f32, color: Color32) -> Stroke {
    let width = lod::stroke_pt(lod::StrokeRole::Symbol, zoom, ppp, lod::Emphasis::Plain);
    Stroke::new(width, color)
}

/// Where a connector's partners stand, lettered by its flag in the dimmer ink
/// of derived text, as KiCad letters intersheet references beside a global
/// label.
struct LetteredReference {
    galley: Arc<Galley>,
    /// The point it hangs from, and how.
    at: Pos2,
    align: egui::Align2,
    /// It reads upward, turned about `at`.
    upward: bool,
}

impl LetteredReference {
    /// `None` for a label that is no connector, or where the lettering is too
    /// small to read at this zoom.
    fn of(
        ctx: &Context,
        viewport: &Viewport,
        label: &NetLabel,
        reference: &PartnerReference,
        color: Color32,
    ) -> Option<Self> {
        let placed = label_layout::partner_reference_placement(label, reference.place)?;
        let size = lod::annotation_size(
            label_layout::partner_reference_size(label),
            viewport.zoom,
            ctx.pixels_per_point(),
        )?;
        let galley = ctx.fonts_mut(|fonts| {
            rspice_ui_kit::text::layout_no_wrap(
                fonts,
                &reference.text,
                theme::mono(size, FontWeight::Regular),
                color,
            )
        });
        let offset = (layout_pos(placed.anchor) - label_pos(label)) * viewport.zoom;
        Some(Self {
            galley,
            at: viewport.schematic_to_screen(label.pos) + offset,
            align: text_align(placed.horizontal, placed.vertical),
            upward: placed.upward,
        })
    }

    /// The box it would take read level.
    fn upright(&self) -> Rect {
        self.align.anchor_size(self.at, self.galley.size())
    }

    fn rect(&self) -> Rect {
        if self.upward {
            upward_rect(self.at, self.upright())
        } else {
            self.upright()
        }
    }

    fn paint(self, painter: &Painter, color: Color32) {
        let turn = if self.upward {
            -std::f32::consts::FRAC_PI_2
        } else {
            0.0
        };
        let corner = self.upright().min;
        painter.add(
            egui::epaint::TextShape::new(corner, self.galley, color)
                .with_angle_and_anchor(turn, self.align),
        );
    }

    /// The character of it under `pointer`.
    fn character_at(&self, pointer: Pos2) -> Option<usize> {
        if !self.rect().contains(pointer) {
            return None;
        }
        let along = if self.upward {
            let from = pointer - self.at;
            self.at + vec2(-from.y, from.x)
        } else {
            pointer
        };
        let cursor = self.galley.cursor_from_pos(along - self.upright().min);
        Some(cursor.index.into())
    }
}

/// Where the canvas letters `reference` by `label`'s flag, on screen;
/// `None` for a label that is no connector, or where the lettering is too
/// small to draw at this zoom.
pub fn partner_reference_rect(
    ctx: &Context,
    viewport: &Viewport,
    label: &NetLabel,
    reference: &PartnerReference,
) -> Option<Rect> {
    LetteredReference::of(ctx, viewport, label, reference, Color32::WHITE)
        .map(|reference| reference.rect())
}

/// Which of the places an off-sheet connector's reference letters stands
/// under `pointer`, counted from the first, where the canvas letters
/// `reference` by `label`'s flag; `None` off the lettering. The places are
/// the reference's comma-separated items, such as `p2 B3` in
/// `p2 B3, p4 A1`.
pub fn partner_reference_at(
    ctx: &Context,
    viewport: &Viewport,
    label: &NetLabel,
    reference: &PartnerReference,
    pointer: Pos2,
) -> Option<usize> {
    let index = LetteredReference::of(ctx, viewport, label, reference, Color32::WHITE)?
        .character_at(pointer)?;
    Some(
        (reference.text)
            .chars()
            .take(index)
            .filter(|character| *character == ',')
            .count(),
    )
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
    preview: bool,
    palette: &Palette,
) {
    draw_net_label_attached(
        painter,
        viewport,
        label,
        NetLabelPaint {
            selected,
            preview,
            partners: None,
        },
        palette,
    );
}

/// How a net label is painted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetLabelPaint<'a> {
    pub selected: bool,
    /// A ghost of a label being placed or moved.
    pub preview: bool,
    /// Where an off-sheet connector's partners stand, such as `p2 B3`,
    /// lettered after its flag. It names other sheets, not this label, so it
    /// takes no part in selection; a click on it follows the connector
    /// ([`partner_reference_at`]).
    pub partners: Option<&'a PartnerReference>,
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
        preview,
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
    }

    if let Some(corners) = layout.flag {
        let fill = theme::mix(palette.canvas_bg, palette.canvas_text, FLAG_FILL_TINT);
        let fill = if preview {
            fill.gamma_multiply(PREVIEW_ALPHA)
        } else {
            fill
        };
        painter.add(egui::Shape::convex_polygon(
            corners.to_vec(),
            fill,
            symbol_stroke(viewport.zoom, painter.pixels_per_point(), text_color),
        ));
    }
    match label.drawing {
        NetLabelDrawing::Native if layout.flag.is_some() => {}
        NetLabelDrawing::Native => {
            // As on a bus, keep the diamond in the label's ink above the
            // conductor. Matching the trace colour would hide the attachment.
            draw_name_anchor(
                painter,
                layout.attachment,
                layout.attachment_radius,
                text_color,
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
        let stroke = symbol_stroke(viewport.zoom, painter.pixels_per_point(), text_color);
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
        }
        LabelText::Greeked(bar) => {
            painter.rect_filled(bar, 0.0, text_color.gamma_multiply(lod::GREEK_ALPHA));
        }
    }
    if let Some(partners) = partners.filter(|_| !preview)
        && let Some(reference) = LetteredReference::of(
            painter.ctx(),
            viewport,
            label,
            partners,
            palette.canvas_text_dim,
        )
    {
        reference.paint(painter, palette.canvas_text_dim);
    }
}

/// Outline the label the pointer is on.
pub fn draw_net_label_hover(painter: &Painter, viewport: &Viewport, label: &NetLabel) {
    let color = Tokens::get(painter.ctx()).color.net_label;
    let layout = screen_layout(painter.ctx(), viewport, label, color);
    draw_hover_outline(painter, layout.decoration_rect.shrink(POINTER_SLOP));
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
pub fn net_label_at<L: Borrow<NetLabel>>(
    ctx: &Context,
    viewport: &Viewport,
    labels: &[L],
    pointer: Pos2,
) -> Option<u64> {
    let color = Tokens::get(ctx).color.net_label;
    labels.iter().rev().map(Borrow::borrow).find_map(|label| {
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
    if let Some(flag) = label_layout::net_label_flag(label) {
        return whole_units(layout_rect(flag.bounds()));
    }
    let glyphs = display_name(label).chars().count() as f32;
    let corner = name_corner_world(label);
    let font_ratio = label_layout::net_label_font_world(label) / LABEL_FONT_WORLD_SIZE;
    let text = Rect::from_min_max(
        Pos2::new(corner.x, corner.y - LABEL_LINE_HEIGHT_WORLD * font_ratio),
        Pos2::new(
            corner.x + glyphs * LABEL_GLYPH_WIDTH_WORLD * font_ratio,
            corner.y,
        ),
    );
    let mut bounds = text.union(Rect::from_pos(label_pos(label)));
    if let Some(glyph) = label_layout::supply_glyph_rect(label) {
        bounds = bounds.union(layout_rect(glyph));
    }
    whole_units(bounds)
}

/// The smallest box of whole world units round `bounds`.
fn whole_units(bounds: Rect) -> (Point, Point) {
    (
        Point::new(bounds.min.x.floor() as i32, bounds.min.y.floor() as i32),
        Point::new(bounds.max.x.ceil() as i32, bounds.max.y.ceil() as i32),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Id, LayerId, Order, Vec2};
    use rspice_design_model::design_management::CrossSheetPortDirection;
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
    /// greeks into a bar and stays under the pointer: a label keeps its
    /// attachment diamond at the floor size, a connector its flag.
    #[test]
    fn a_greeked_label_keeps_its_mark_and_stays_pickable() {
        let viewport = Viewport {
            offset: Pos2::new(40.0, 60.0),
            zoom: 0.25,
            bounds: Rect::from_min_size(Pos2::ZERO, Vec2::new(160.0, 100.0)),
        };
        let local = NetLabel::new(11, Point::new(0, 0), "VOUT");
        let output = CrossSheetPortDirection::Output;
        let connector = NetLabel::off_sheet(11, Point::new(0, 0), "VOUT", output);
        for label in [local, connector] {
            greeked_label_is_drawn_and_picked(&viewport, &label);
        }
    }

    fn greeked_label_is_drawn_and_picked(viewport: &Viewport, label: &NetLabel) {
        let mut layout = None;
        let canvas = rspice_ui_kit::raster::render(Vec2::new(160.0, 100.0), |ui, background| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(background))
                .show(ui, |ui| {
                    let painter = ui.painter();
                    let palette = Tokens::get(painter.ctx()).color;
                    let color = palette.net_label;
                    layout = Some(screen_layout(painter.ctx(), viewport, label, color));
                    draw_net_label(painter, viewport, label, false, false, &palette);
                });
        });
        let layout = layout.expect("laid out");
        let LabelText::Greeked(bar) = layout.text else {
            panic!("a quarter-zoom net name greeks");
        };
        assert_eq!(layout.attachment_radius, 3.0, "the diamond is at its floor");

        let ink = |rect: Rect| {
            canvas
                .pixels_in(rect)
                .filter(|pixel| *pixel != canvas.background())
                .count()
        };
        let mark = match layout.flag {
            Some(corners) => Rect::from_points(&corners),
            None => Rect::from_center_size(layout.attachment, Vec2::splat(4.0)),
        };
        assert!(ink(mark) >= 4, "the mark is painted");
        assert!(ink(bar.expand(0.5)) >= 3, "the bar is painted");

        let ctx = initialized_context();
        let labels = std::slice::from_ref(label);
        for (what, point) in [
            ("bar", bar.center()),
            ("mark", mark.center()),
            ("point", layout.attachment),
        ] {
            assert_eq!(
                net_label_at(&ctx, viewport, labels, point),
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

        draw_net_label(&painter, &viewport, &label, true, false, &palette);
        draw_net_label(&painter, &viewport, &label, false, true, &palette);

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

    /// A connector's flag holds its shaped name whichever way it runs, is all
    /// the pointer hits, and is the box a marquee and a fit read.
    #[test]
    fn a_connectors_flag_holds_its_name_and_is_what_the_pointer_hits() {
        use rspice_design::schematic::net_label::NetLabelSide;
        let ctx = initialized_context();
        let viewport = viewport();
        let color = Tokens::get(&ctx).color.net_label;
        for side in [
            NetLabelSide::Right,
            NetLabelSide::Left,
            NetLabelSide::Above,
            NetLabelSide::Below,
        ] {
            let output = CrossSheetPortDirection::Output;
            let mut connector = NetLabel::off_sheet(5, Point::new(90, 90), "BIAS", output);
            connector.side = side;
            let layout = screen_layout(&ctx, &viewport, &connector, color);
            let flag = Rect::from_points(&layout.flag.expect("a connector is a flag"));
            // The line box includes blank leading, rounded up to a whole
            // pixel. The glyphs themselves must stay inside the flag.
            let LabelText::Shaped(galley) = &layout.text else {
                panic!("the name is legible at this zoom");
            };
            let ink = if let Some(corner) = layout.upward_about {
                let upright = corner - vec2(0.0, galley.size().y);
                upward_rect(corner, galley.mesh_bounds.translate(upright.to_vec2()))
            } else {
                galley.mesh_bounds.translate(layout.text_rect.min.to_vec2())
            };
            assert!(
                flag.contains_rect(ink),
                "{side:?}: {ink:?} outside {flag:?}"
            );
            assert_eq!(
                layout.decoration_rect,
                flag.expand(POINTER_SLOP),
                "{side:?}"
            );
            let labels = std::slice::from_ref(&connector);
            assert_eq!(
                net_label_at(&ctx, &viewport, labels, flag.center()),
                Some(5)
            );
            let outside = layout.decoration_rect.right_bottom() + Vec2::splat(1.0);
            assert_eq!(net_label_at(&ctx, &viewport, labels, outside), None);
            let (min, max) = world_bounds(&connector);
            let world = Rect::from_min_max(
                viewport.schematic_to_screen(min),
                viewport.schematic_to_screen(max),
            );
            assert!(
                world.expand(1.0).contains_rect(flag),
                "{side:?}: a fit holds it"
            );
        }
        let local = NetLabel::new(5, Point::new(90, 90), "BIAS");
        assert!(screen_layout(&ctx, &viewport, &local, color).flag.is_none());
    }

    /// Each place a connector's reference letters is under the pointer where
    /// it is drawn, along a level flag and along one that stands up.
    #[test]
    fn a_click_on_a_reference_finds_the_place_it_letters() {
        use rspice_design::schematic::net_label::NetLabelSide;
        let ctx = initialized_context();
        let viewport = viewport();
        let partners = PartnerReference {
            text: "p2 B3, p4 A1".to_owned(),
            place: label_layout::PartnerReferencePlace::Behind,
        };
        for side in [
            NetLabelSide::Right,
            NetLabelSide::Left,
            NetLabelSide::Above,
            NetLabelSide::Below,
        ] {
            let mut connector = NetLabel::off_sheet(
                5,
                Point::new(90, 90),
                "BIAS",
                CrossSheetPortDirection::InOut,
            );
            connector.side = side;
            let color = Color32::WHITE;
            let layout = screen_layout(&ctx, &viewport, &connector, color);
            let flag = Rect::from_points(&layout.flag.expect("a connector is a flag"));
            let rect = partner_reference_rect(&ctx, &viewport, &connector, &partners)
                .expect("the reference is lettered");
            assert!(!rect.intersects(flag), "{side:?}: past the flag");
            // It reads along the flag: level, or upward from its foot.
            let along = |share: f32| match side {
                NetLabelSide::Above | NetLabelSide::Below => {
                    Pos2::new(rect.center().x, rect.bottom() - share * rect.height())
                }
                _ => Pos2::new(rect.left() + share * rect.width(), rect.center().y),
            };
            for (share, place) in [(0.1, 0), (0.4, 0), (0.6, 1), (0.9, 1)] {
                assert_eq!(
                    partner_reference_at(&ctx, &viewport, &connector, &partners, along(share)),
                    Some(place),
                    "{side:?} at {share}"
                );
            }
            assert_eq!(
                partner_reference_at(&ctx, &viewport, &connector, &partners, flag.center()),
                None
            );
        }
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
}
