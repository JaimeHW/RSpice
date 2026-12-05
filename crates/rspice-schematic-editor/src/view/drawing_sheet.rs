//! Permanent authored drawing-sheet geometry and canvas presentation.
//!
//! The sheet is document geometry behind the schematic, not a print-preview
//! overlay. It never participates in hit testing, so wiring, selection, and
//! context-menu gestures behave identically on paper and on the surrounding
//! unbounded desk.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use egui::{
    Align2, Color32, FontId, Mesh, Painter, Pos2, Rect, Shape, Stroke, StrokeKind,
    epaint::{TessellationOptions, Tessellator},
    pos2, vec2,
};

use crate::session::visibility::DrawingSheetLayerVisibility;
use rspice_design::schematic::{
    bus::{Bus, BusTap},
    component::Component,
    design_note::DesignNote,
    documentation_shape::DocumentationShape,
    net_label::NetLabel,
};
use rspice_design_model::Point;
use rspice_design_model::design_management::{
    DRAWING_SHEET_MANAGED_LOGO_COORDINATE_BASIS, DRAWING_SHEET_TITLE_BLOCK_LETTERING,
    DRAWING_SHEET_TITLE_RULE_UM, DrawingSheetDisplayUnit, DrawingSheetFrameArtwork,
    DrawingSheetFrameLayer, DrawingSheetFrameMark,
    DrawingSheetGeometry as AuthoredDrawingSheetGeometry, DrawingSheetLettering,
    DrawingSheetOwnerLogo, DrawingSheetRect, DrawingSheetTitleAlign, DrawingSheetTitleLettering,
    DrawingSheetTitleLetteringRole, DrawingSheetTitleMeasure, DrawingSheetZoneLayout,
    ResolvedDrawingSheetTitleField, SchematicSheetFormat, SheetCatalog, SheetId,
    drawing_sheet_mono_em_um, drawing_sheet_title_layout_with_owner_logo,
};
use rspice_ui_kit::theme;
use rspice_ui_kit::tokens::{Mode, Tokens};

use super::design_view::DesignView;
use super::grid::{GridStyle, draw_grid};
use super::symbol_context::SchematicSymbolContext;
use super::viewport::Viewport;

/// Canonical mockup calibration: four schematic world units per millimetre.
pub const DRAWING_SHEET_UNITS_PER_MM: f64 = 4.0;
/// Exact physical calibration paired with [`DRAWING_SHEET_UNITS_PER_MM`].
pub const DRAWING_SHEET_WORLD_UNIT_UM: u64 = 250;
/// Stable authored page origin. Format changes grow or shrink to the right and
/// bottom, so an existing object's sheet coordinates never move.
pub const DRAWING_SHEET_ORIGIN: (f64, f64) = (-140.0, -40.0);

pub const FIT_SCREEN_INSET: f64 = 26.0;

/// The clearance between a drawing set on a sheet and the edge of the area
/// it is set in, in world units: 10 mm.
const PLACEMENT_CLEARANCE: f64 = 40.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldRect {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl WorldRect {
    fn from_physical(rect: DrawingSheetRect) -> Self {
        let unit_um = DRAWING_SHEET_WORLD_UNIT_UM as f64;
        let min_x = DRAWING_SHEET_ORIGIN.0 + rect.x_um as f64 / unit_um;
        let min_y = DRAWING_SHEET_ORIGIN.1 + rect.y_um as f64 / unit_um;
        Self {
            min_x,
            min_y,
            max_x: min_x + rect.width_um as f64 / unit_um,
            max_y: min_y + rect.height_um as f64 / unit_um,
        }
    }

    /// The rectangle of world bounds given as `(min_x, min_y, max_x, max_y)`.
    pub fn from_bounds((min_x, min_y, max_x, max_y): (i32, i32, i32, i32)) -> Self {
        Self {
            min_x: f64::from(min_x),
            min_y: f64::from(min_y),
            max_x: f64::from(max_x),
            max_y: f64::from(max_y),
        }
    }

    pub const fn as_tuple(self) -> (f64, f64, f64, f64) {
        (self.min_x, self.min_y, self.max_x, self.max_y)
    }

    fn contains_rect(self, other: Self) -> bool {
        other.min_x >= self.min_x
            && other.min_y >= self.min_y
            && other.max_x <= self.max_x
            && other.max_y <= self.max_y
    }

    fn contains_point(self, x: f64, y: f64) -> bool {
        x >= self.min_x && x <= self.max_x && y >= self.min_y && y <= self.max_y
    }

    fn intersects(self, other: Self) -> bool {
        self.min_x <= other.max_x
            && self.max_x >= other.min_x
            && self.min_y <= other.max_y
            && self.max_y >= other.min_y
    }

    pub fn screen_rect(self, viewport: &Viewport) -> Rect {
        let screen = |x: f64, y: f64| {
            pos2(
                viewport.bounds.min.x + viewport.offset.x + x as f32 * viewport.zoom,
                viewport.bounds.min.y + viewport.offset.y + y as f32 * viewport.zoom,
            )
        };
        Rect::from_min_max(
            screen(self.min_x, self.min_y),
            screen(self.max_x, self.max_y),
        )
    }

    fn from_points(min: Point, max: Point) -> Self {
        Self {
            min_x: f64::from(min.x.min(max.x)),
            min_y: f64::from(min.y.min(max.y)),
            max_x: f64::from(min.x.max(max.x)),
            max_y: f64::from(min.y.max(max.y)),
        }
    }
}

/// Exact physical and world-space rectangles consumed by the canvas,
/// inspector, and hardcopy adapters.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawingSheetGeometry {
    /// Validated integer-micrometre geometry from the durable domain.
    pub physical: AuthoredDrawingSheetGeometry,
    pub paper: WorldRect,
    pub drawing_area: WorldRect,
    pub content_area: WorldRect,
    pub title_block: Option<WorldRect>,
    /// The sheet's zones, from the one model every surface quotes them by.
    pub zones: Option<DrawingSheetZoneLayout>,
    /// Everything the sheet's frame draws, as the plot draws it.
    pub frame: DrawingSheetFrameArtwork,
}

/// The screen position of a point given in sheet micrometres.
fn sheet_point_to_screen(viewport: &Viewport, (x_um, y_um): (i64, i64)) -> Pos2 {
    let unit_um = DRAWING_SHEET_WORLD_UNIT_UM as f64;
    let world_x = DRAWING_SHEET_ORIGIN.0 + x_um as f64 / unit_um;
    let world_y = DRAWING_SHEET_ORIGIN.1 + y_um as f64 / unit_um;
    pos2(
        viewport.bounds.min.x + viewport.offset.x + world_x as f32 * viewport.zoom,
        viewport.bounds.min.y + viewport.offset.y + world_y as f32 * viewport.zoom,
    )
}

impl DrawingSheetGeometry {
    pub fn from_format(format: &SchematicSheetFormat) -> Self {
        // `SchematicSheetFormat` is only materialized through validated
        // constructors, deserialization, or `try_update`. If a caller ever
        // violates that invariant in memory, retain a usable canvas by falling
        // back to the independently validated built-in format.
        let (format, physical) = match format.geometry() {
            Ok(physical) => (Cow::Borrowed(format), physical),
            Err(error) => {
                debug_assert!(false, "invalid drawing-sheet geometry: {error}");
                let fallback = SchematicSheetFormat::default();
                let physical = fallback
                    .geometry()
                    .expect("the built-in drawing-sheet format must remain valid");
                (Cow::Owned(fallback), physical)
            }
        };
        Self {
            paper: WorldRect::from_physical(physical.paper),
            drawing_area: WorldRect::from_physical(physical.drawing_area),
            content_area: WorldRect::from_physical(physical.content_area),
            title_block: physical.title_block.map(WorldRect::from_physical),
            zones: format.zone_layout(&physical),
            frame: format.frame_artwork(&physical),
            physical,
        }
    }

    pub fn world_to_sheet_mm(&self, world_x: f64, world_y: f64) -> (f64, f64) {
        (
            (world_x - DRAWING_SHEET_ORIGIN.0) / DRAWING_SHEET_UNITS_PER_MM,
            (world_y - DRAWING_SHEET_ORIGIN.1) / DRAWING_SHEET_UNITS_PER_MM,
        )
    }

    fn zone_reference(&self, world_x: f64, world_y: f64) -> Option<String> {
        let (x_um, y_um) = world_to_sheet_um(world_x, world_y);
        self.zones.as_ref()?.reference_at(x_um, y_um)
    }

    /// The part of the drawing area clear of the title block that holds
    /// `drawing` with 10 mm to spare all round: the band above the block, or
    /// the one beside it, whichever leaves the drawing more room. `None` when
    /// neither holds it.
    pub fn holding_area(&self, drawing: WorldRect) -> Option<WorldRect> {
        let area = self.drawing_area;
        let regions = match self.title_block {
            None => vec![area],
            Some(block) => vec![
                WorldRect {
                    max_y: block.min_y,
                    ..area
                },
                WorldRect {
                    max_x: block.min_x,
                    ..area
                },
            ],
        };
        let width = drawing.max_x - drawing.min_x + 2.0 * PLACEMENT_CLEARANCE;
        let height = drawing.max_y - drawing.min_y + 2.0 * PLACEMENT_CLEARANCE;
        regions
            .into_iter()
            .filter(|region| {
                region.max_x - region.min_x >= width && region.max_y - region.min_y >= height
            })
            .max_by(|a, b| {
                let room = |region: &WorldRect| {
                    ((region.max_x - region.min_x) - width)
                        .min((region.max_y - region.min_y) - height)
                };
                room(a).total_cmp(&room(b))
            })
    }

    /// The whole-grid step that sets `drawing` on this sheet: into the
    /// middle of its [holding area](Self::holding_area), clear of the frame,
    /// the zones and the title block; a drawing too large for that, with its
    /// top left corner 10 mm inside the drawing area's.
    pub fn placement_step(&self, drawing: WorldRect, grid: i32) -> Point {
        let area = self.holding_area(drawing).unwrap_or_else(|| {
            let min_x = self.drawing_area.min_x + PLACEMENT_CLEARANCE;
            let min_y = self.drawing_area.min_y + PLACEMENT_CLEARANCE;
            WorldRect {
                min_x,
                min_y,
                max_x: min_x + (drawing.max_x - drawing.min_x),
                max_y: min_y + (drawing.max_y - drawing.min_y),
            }
        });
        let grid = f64::from(grid.max(1));
        let step = |from_min: f64, from_max: f64, to_min: f64, to_max: f64| {
            let shift = (to_min + to_max - from_min - from_max) / 2.0;
            // A step is at most the sheet's size, far inside `i32`.
            ((shift / grid).round() * grid) as i32
        };
        Point::new(
            step(drawing.min_x, drawing.max_x, area.min_x, area.max_x),
            step(drawing.min_y, drawing.max_y, area.min_y, area.max_y),
        )
    }
}

/// A world point in sheet micrometres from the page origin.
fn world_to_sheet_um(world_x: f64, world_y: f64) -> (i64, i64) {
    let unit_um = DRAWING_SHEET_WORLD_UNIT_UM as f64;
    (
        ((world_x - DRAWING_SHEET_ORIGIN.0) * unit_um).round() as i64,
        ((world_y - DRAWING_SHEET_ORIGIN.1) * unit_um).round() as i64,
    )
}

/// The zone `point` stands in on a sheet printed on `format`, such as `B3`;
/// `None` where the format draws no zones or the point is outside its frame.
/// It reads the zones alone, so another sheet's zones cost no frame artwork.
pub fn zone_on_format(format: &SchematicSheetFormat, point: Point) -> Option<String> {
    let physical = format.geometry().ok()?;
    let (x_um, y_um) = world_to_sheet_um(f64::from(point.x), f64::from(point.y));
    format.zone_layout(&physical)?.reference_at(x_um, y_um)
}

/// Resolved active-sheet presentation authority.
#[derive(Debug, Clone)]
pub struct ActiveDrawingSheet {
    pub format: SchematicSheetFormat,
    pub geometry: DrawingSheetGeometry,
    /// The design (cell) the sheet draws. An untitled block letters it, so
    /// every sheet of a multi-sheet drawing reads the same Title.
    pub design_name: String,
    pub page_label: String,
    /// The project's logo, which the title block seats in the cell that
    /// names the legal owner.
    pub owner_logo: Option<DrawingSheetOwnerLogo>,
}

impl ActiveDrawingSheet {
    /// The title block's rectangle on screen, when `pos` is on it.
    pub fn title_block_under(&self, viewport: &Viewport, pos: Pos2) -> Option<Rect> {
        self.geometry
            .title_block
            .map(|block| block.screen_rect(viewport))
            .filter(|block| block.contains(pos))
    }

    pub fn format_label(&self) -> String {
        format!(
            "{} \u{00b7} {}",
            self.format.authored_size.label(),
            self.format.orientation.label().to_lowercase()
        )
    }

    /// Status-bar readout in the authored sheet's configured display unit.
    /// Coordinates retain the permanent page origin even while the pointer is
    /// on the surrounding desk; the trailing state explains that condition.
    pub fn cursor_status(&self, world_x: f64, world_y: f64) -> String {
        let (x_mm, y_mm) = self.geometry.world_to_sheet_mm(world_x, world_y);
        let unit = self.format.display_unit;
        let coordinates = format!(
            "x {} \u{00b7} y {} {}",
            format_sheet_coordinate(x_mm, unit),
            format_sheet_coordinate(y_mm, unit),
            unit.suffix()
        );
        if !self.geometry.paper.contains_point(world_x, world_y) {
            return format!("{coordinates} \u{00b7} off sheet");
        }
        self.geometry
            .zone_reference(world_x, world_y)
            .map_or(coordinates.clone(), |zone| {
                format!("{coordinates} \u{00b7} zone {zone}")
            })
    }
}

fn format_sheet_coordinate(value_mm: f64, unit: DrawingSheetDisplayUnit) -> String {
    let (value, precision) = match unit {
        DrawingSheetDisplayUnit::Millimetres => (value_mm, 1),
        DrawingSheetDisplayUnit::Centimetres => (value_mm / 10.0, 2),
        DrawingSheetDisplayUnit::Inches => (value_mm / 25.4, 3),
    };
    let threshold = 0.5 * 10.0_f64.powi(-precision);
    let value = if value.abs() < threshold { 0.0 } else { value };
    let fixed = format!("{value:.precision$}", precision = precision as usize);
    fixed.trim_end_matches('0').trim_end_matches('.').to_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrawingSheetLodTier {
    Thumbnail,
    Outline,
    Working,
    Detail,
}

#[derive(Debug, Clone, Copy)]
struct DrawingSheetLod {
    tier: DrawingSheetLodTier,
    show_border: bool,
    show_zone_labels: bool,
    show_title_block_fields: bool,
    show_grid: bool,
    show_origin: bool,
    show_dimensions: bool,
}

/// Sheet lettering is paper annotation, exactly as it is on the plot: its
/// height is authored in millimetres on the page and simply magnifies with
/// the sheet. Nothing pins its size on screen, because a pinned size makes
/// the canvas disagree with hardcopy and overruns cells whose text budget was
/// derived from the authored height. Legibility at small zoom is the level of
/// detail's decision — it withholds text it cannot render legibly — not the
/// font's.
fn drawing_sheet_font_size(zoom: f32, authored_size: f32) -> f32 {
    // Quarter-pixel quantization keeps glyph rasterization stable across
    // wheel steps without decoupling the size from the page.
    ((authored_size * zoom.max(0.0) * 4.0).round() * 0.25).max(1.0)
}

/// Em size, in world units, that letters a field at the given ISO 3098
/// height — four world units spanning one millimetre.
///
/// The standard measures a height by its capitals and egui sizes a line by
/// its em, so the two are not the same number. The conversion between them
/// comes from the durable sheet domain rather than from here, so canvas and
/// hardcopy letter a field identically.
fn authored_lettering(lettering_um: u64) -> f32 {
    drawing_sheet_mono_em_um(lettering_um) as f32 * DRAWING_SHEET_UNITS_PER_MM as f32 / 1_000.0
}

/// Font frame lettering of the given height is painted in: the height and
/// weight the plot letters it at.
fn frame_lettering_font(lettering_um: u64, zoom: f32) -> FontId {
    theme::mono(
        drawing_sheet_font_size(zoom, authored_lettering(lettering_um)),
        theme::FontWeight::Regular,
    )
}

/// Width on screen, in points, of a frame line of the given physical width:
/// the width the plot prints it at, magnified with the sheet, and never
/// thinner than one physical pixel so a line the print carries never
/// vanishes from the screen.
fn frame_line_width(width_um: u64, zoom: f32, pixels_per_point: f32) -> f32 {
    let points = width_um as f32 / 1_000.0 * DRAWING_SHEET_UNITS_PER_MM as f32 * zoom.max(0.0);
    points.max(1.0 / pixels_per_point.max(0.5))
}

/// Smallest em height, in physical pixels, at which title-block lettering is
/// drawn as text. Below it the glyphs carry no readable detail, so each line
/// is drawn as a bar of its length instead: the block still reads as a filled
/// form, as KiCad's and Altium's blocks read at any zoom.
const DRAWING_SHEET_LEGIBLE_LETTERING_PX: f32 = 4.0;

impl DrawingSheetLod {
    fn resolve(zoom: f32, pixels_per_point: f32, lettering: DrawingSheetLettering) -> Self {
        let millimetre_pixels =
            DRAWING_SHEET_UNITS_PER_MM as f32 * zoom * pixels_per_point.max(0.5);
        let data_lettering_px =
            millimetre_pixels * drawing_sheet_mono_em_um(lettering.data_um) as f32 / 1_000.0;
        let tier = if millimetre_pixels < 0.55 {
            DrawingSheetLodTier::Thumbnail
        } else if millimetre_pixels < 1.5 {
            DrawingSheetLodTier::Outline
        } else if millimetre_pixels < 5.5 {
            DrawingSheetLodTier::Working
        } else {
            DrawingSheetLodTier::Detail
        };
        Self {
            tier,
            show_border: tier != DrawingSheetLodTier::Thumbnail,
            // Zone references are part of the frame, as the block's rules are,
            // and are drawn wherever the frame is: a large sheet fitted to the
            // window is read from as far away as the same sheet on a table,
            // and from there its zone letters are still there to be seen.
            show_zone_labels: tier != DrawingSheetLodTier::Thumbnail,
            // Title-block lettering is drawn at its authored paper height, so
            // it is legible only once that height resolves on screen. Below
            // that each line is greeked to a bar.
            show_title_block_fields: data_lettering_px >= DRAWING_SHEET_LEGIBLE_LETTERING_PX,
            show_grid: tier != DrawingSheetLodTier::Thumbnail,
            show_origin: tier == DrawingSheetLodTier::Detail,
            show_dimensions: tier == DrawingSheetLodTier::Detail,
        }
    }
}

/// Overflow is actionable document state, not decorative page detail. It
/// remains visible in fit/thumbnail views where off-sheet content is otherwise
/// easiest to overlook.
const fn overflow_advisories_visible(_tier: DrawingSheetLodTier) -> bool {
    true
}

/// The colours a drawing sheet is painted in: the desk around the paper,
/// the paper and its edge, and the frame, zones and title block printed on
/// it. The canvas and the sheet previews of the drawing-sheet dialogs share
/// them, so a preview shows the sheet the canvas shows.
#[derive(Clone, Copy)]
pub struct DrawingSheetPalette {
    pub desk: Color32,
    pub paper: Color32,
    pub edge: Color32,
    pub shadow: Color32,
    pub border: Color32,
    pub zone: Color32,
    pub zone_ink: Color32,
    pub block: Color32,
    pub block_ink: Color32,
    pub block_label: Color32,
    pub overflow: Color32,
    /// The grid's ink on the paper.
    pub grid: Color32,
    /// The paper an owner's logo stands on where the block is too dark to
    /// show it as it prints; `None` where the block is the paper's own tone.
    pub logo_plate: Option<Color32>,
}

impl DrawingSheetPalette {
    pub fn resolve(tokens: &Tokens) -> Self {
        if tokens.mode == Mode::Light {
            Self {
                desk: Color32::from_rgb(0xd5, 0xda, 0xdd),
                paper: Color32::WHITE,
                edge: Color32::from_rgb(0x99, 0xa2, 0xa7),
                shadow: Color32::from_black_alpha(64),
                border: Color32::from_rgb(0x4d, 0x54, 0x59),
                zone: Color32::from_rgb(0x8d, 0x95, 0x9a),
                zone_ink: Color32::from_rgb(0x45, 0x4b, 0x4f),
                block: Color32::from_rgb(0xf3, 0xf5, 0xf6),
                block_ink: Color32::from_rgb(0x1f, 0x25, 0x28),
                block_label: Color32::from_rgb(0x67, 0x6e, 0x72),
                overflow: tokens.color.warn,
                grid: paper_grid(tokens, Color32::WHITE),
                logo_plate: None,
            }
        } else {
            // The paper stands clear of the desk by its own fill, not by its
            // edge line alone: a sheet is a body on the desk, as a page is in
            // KiCad's and Altium's dark themes.
            let paper = Color32::from_rgb(0x14, 0x1c, 0x22);
            Self {
                desk: Color32::from_rgb(0x04, 0x07, 0x0a),
                paper,
                edge: Color32::from_rgb(0x5c, 0x69, 0x71),
                shadow: Color32::from_black_alpha(160),
                border: Color32::from_rgb(0x6f, 0x7f, 0x89),
                zone: Color32::from_rgb(0x41, 0x4e, 0x56),
                zone_ink: Color32::from_rgb(0x8e, 0x99, 0x9f),
                // Solid, as the light paper's block is: the grid stops at the
                // block's edge instead of showing through behind its lettering.
                block: theme::mix(paper, Color32::WHITE, 7.0 / 255.0),
                block_ink: Color32::from_rgb(0xc5, 0xcd, 0xd2),
                block_label: Color32::from_rgb(0x7f, 0x89, 0x8f),
                overflow: tokens.color.warn,
                grid: paper_grid(tokens, paper),
                // A paper tone held below white, so the plate previews the
                // printed page without glaring off the dark sheet.
                logo_plate: Some(Color32::from_rgb(0xe3, 0xe7, 0xe9)),
            }
        }
    }
}

/// The grid's ink on `paper`: the canvas grid's step off the bare canvas,
/// taken from the paper instead, so the grid stays the quietest layer on the
/// sheet, below its faintest lettering. It follows the canvas contrast
/// preference, which moves that step.
fn paper_grid(tokens: &Tokens, paper: Color32) -> Color32 {
    let (canvas, grid) = (tokens.color.canvas_bg, tokens.color.canvas_grid);
    let channel = |paper: u8, canvas: u8, grid: u8| {
        let step = f32::from(grid) - f32::from(canvas);
        (f32::from(paper) + step).round().clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(
        channel(paper.r(), canvas.r(), grid.r()),
        channel(paper.g(), canvas.g(), grid.g()),
        channel(paper.b(), canvas.b(), grid.b()),
    )
}

/// Local display inputs; authored sheet geometry remains in the design model.
/// The camera is the viewport's, so the grid and the content share it.
#[derive(Debug, Clone, Copy)]
pub struct DrawingSheetCanvas {
    pub layers: DrawingSheetLayerVisibility,
    pub grid: GridStyle,
    pub grid_size: i32,
}

/// Paint the permanent pointer-transparent paper and its optional supporting
/// layers. Schematic objects are painted by the caller afterwards.
pub fn draw_base(
    painter: &Painter,
    available: Rect,
    viewport: &Viewport,
    input: DrawingSheetCanvas,
    sheet: &ActiveDrawingSheet,
    resolve_title_fields: impl FnOnce() -> Vec<ResolvedDrawingSheetTitleField>,
) {
    let tokens = Tokens::get(painter.ctx());
    let palette = DrawingSheetPalette::resolve(&tokens);
    let layers = input.layers;
    let lettering = DRAWING_SHEET_TITLE_BLOCK_LETTERING;
    let lod = DrawingSheetLod::resolve(viewport.zoom, painter.ctx().pixels_per_point(), lettering);
    let paper = sheet.geometry.paper.screen_rect(viewport);
    let drawing_area = sheet.geometry.drawing_area.screen_rect(viewport);

    painter.rect_filled(available, 0.0, palette.desk);
    for (spread, alpha, y_offset) in [(12.0, 20, 5.0), (7.0, 34, 3.0), (3.0, 52, 1.5)] {
        let shadow = Rect::from_min_max(
            paper.min - vec2(spread, spread - y_offset),
            paper.max + vec2(spread, spread + y_offset),
        );
        painter.rect_filled(
            shadow,
            0.0,
            Color32::from_rgba_unmultiplied(
                palette.shadow.r(),
                palette.shadow.g(),
                palette.shadow.b(),
                alpha,
            ),
        );
    }
    painter.rect_filled(paper, 0.0, palette.paper);

    if lod.show_grid {
        // The lattice is phased on the viewport's own offset, which content
        // is placed with (rounded to device pixels), never on the raw pan:
        // a grid point and the pin end on it share one screen position.
        draw_grid(
            painter,
            viewport.bounds,
            drawing_area.intersect(available),
            input.grid,
            palette.grid,
            input.grid_size,
            (f64::from(viewport.offset.x), f64::from(viewport.offset.y)),
            f64::from(viewport.zoom),
        );
    }
    draw_frame(painter, viewport, sheet, lod, layers, palette);
    if layers.title_block
        && let Some(block) = sheet
            .geometry
            .title_block
            .map(|rect| rect.screen_rect(viewport))
    {
        draw_title_block(
            painter,
            block,
            lod,
            viewport.zoom,
            palette,
            resolve_title_fields,
            sheet,
        );
        draw_same_revision_note(painter, viewport, lod, palette, sheet);
    }
    if lod.show_origin {
        draw_origin(painter, paper, viewport.zoom, palette, lettering);
    }
    if lod.show_dimensions && layers.dimensions_at_detail_zoom {
        draw_dimensions(painter, paper, viewport.zoom, palette, sheet);
    }

    // The paper edge is permanent and is deliberately painted last.
    painter.rect_stroke(
        paper,
        0.0,
        Stroke::new(1.6, palette.edge),
        StrokeKind::Middle,
    );
}

/// Whether the canvas shows overflow advisories at this zoom. Asked before
/// the advisories are found, so a zoom that hides them costs nothing.
pub fn overflow_advisories_shown(painter: &Painter, viewport: &Viewport) -> bool {
    let lod = DrawingSheetLod::resolve(
        viewport.zoom,
        painter.ctx().pixels_per_point(),
        DRAWING_SHEET_TITLE_BLOCK_LETTERING,
    );
    overflow_advisories_visible(lod.tier)
}

/// Everything the advisory halos are painted from besides the advisories
/// themselves: where the sheet sits on screen, the canvas, the display
/// scale, the halo ink and how a stroke is tessellated.
#[derive(Clone, Copy, PartialEq)]
struct OverflowHaloPaint {
    offset: Pos2,
    zoom: f32,
    bounds: Rect,
    available: Rect,
    pixels_per_point: f32,
    ink: Color32,
    tessellation: TessellationOptions,
}

/// Everything one halo is tessellated from besides the paint: its outline
/// on screen, by the bits of its corners, and the severity its dash shows.
type HaloOutline = ([u32; 4], DrawingSheetOverflowSeverity);

/// Where one halo's triangles lie in a mesh: its vertices, then its
/// indices, which name only those vertices.
type HaloTriangles = (Range<usize>, Range<usize>);

/// The halos last painted, tessellated, with what they were painted from.
struct HeldOverflowHalos {
    /// Held, not just compared by address, so the address is never reused
    /// by other advisories while these halos stand for it.
    summary: Arc<DrawingSheetOverflowSummary>,
    paint: OverflowHaloPaint,
    mesh: Arc<Mesh>,
    /// Where each outline's triangles lie in `mesh`.
    halos: HashMap<HaloOutline, HaloTriangles>,
}

thread_local! {
    /// Painting is single-threaded; one canvas is live at a time.
    static HELD_OVERFLOW_HALOS: RefCell<Option<HeldOverflowHalos>> = const { RefCell::new(None) };
}

/// Paint advisory halos above authored objects. These never block saves,
/// checks, netlisting, or simulation.
///
/// A sheet whose content runs off it can carry thousands of advisories, each
/// a dashed outline of several dashes. They are tessellated once and the
/// mesh is painted again while the advisories and the view stand still, so
/// a hover frame neither re-dashes them nor hands the host thousands of
/// strokes to tessellate. When the advisories change and the view does not,
/// as on every frame of a drag, each halo whose outline was painted last
/// time is copied from the last mesh, and only the others are tessellated.
pub fn draw_overflow_advisories(
    painter: &Painter,
    available: Rect,
    viewport: &Viewport,
    summary: &Arc<DrawingSheetOverflowSummary>,
) {
    if summary.is_clear() || !overflow_advisories_shown(painter, viewport) {
        return;
    }
    let ctx = painter.ctx();
    let paint = OverflowHaloPaint {
        offset: viewport.offset,
        zoom: viewport.zoom,
        bounds: viewport.bounds,
        available,
        pixels_per_point: ctx.pixels_per_point(),
        ink: DrawingSheetPalette::resolve(&Tokens::get(ctx)).overflow,
        tessellation: ctx.tessellation_options(|options| *options),
    };
    let mesh = HELD_OVERFLOW_HALOS.with(|held| {
        let mut held = held.borrow_mut();
        if let Some(halos) = held
            .as_ref()
            .filter(|halos| Arc::ptr_eq(&halos.summary, summary) && halos.paint == paint)
        {
            return Arc::clone(&halos.mesh);
        }
        let painted = held.as_ref().filter(|halos| halos.paint == paint);
        let (mesh, halos) = overflow_halo_mesh(&paint, viewport, summary, painted);
        let mesh = Arc::new(mesh);
        *held = Some(HeldOverflowHalos {
            summary: Arc::clone(summary),
            paint,
            mesh: Arc::clone(&mesh),
            halos,
        });
        mesh
    });
    painter.add(Shape::Mesh(mesh));
}

/// Every advisory's dashed halo, tessellated as egui would tessellate the
/// dashes painted one by one, with where each outline's triangles lie.
///
/// `painted` is the last mesh when it was painted with this same paint: a
/// halo's triangles depend only on its outline and the paint, so a halo
/// whose outline it holds is copied from it, its indices moved to where its
/// vertices now start, and the mesh is the one tessellating every dash would
/// give.
fn overflow_halo_mesh(
    paint: &OverflowHaloPaint,
    viewport: &Viewport,
    summary: &DrawingSheetOverflowSummary,
    painted: Option<&HeldOverflowHalos>,
) -> (Mesh, HashMap<HaloOutline, HaloTriangles>) {
    // Dashes are strokes, which read neither the font texture's size nor
    // the prepared discs; epaint documents both as safe to leave unset.
    let mut tessellator = Tessellator::new(
        paint.pixels_per_point,
        paint.tessellation,
        [1, 1],
        Vec::new(),
    );
    let mut mesh = Mesh::default();
    if let Some(painted) = painted {
        mesh.vertices.reserve(painted.mesh.vertices.len());
        mesh.indices.reserve(painted.mesh.indices.len());
    }
    let mut halos = HashMap::new();
    let mut dashes = Vec::new();
    for item in &summary.items {
        let mut screen = item.bounds.screen_rect(viewport).expand(3.0);
        if screen.width() < 8.0 {
            screen = Rect::from_center_size(screen.center(), vec2(8.0, screen.height().max(8.0)));
        }
        if screen.height() < 8.0 {
            screen = Rect::from_center_size(screen.center(), vec2(screen.width().max(8.0), 8.0));
        }
        screen = screen.intersect(paint.available);
        if !screen.is_positive() {
            continue;
        }
        let outline: HaloOutline = (
            [
                screen.min.x.to_bits(),
                screen.min.y.to_bits(),
                screen.max.x.to_bits(),
                screen.max.y.to_bits(),
            ],
            item.severity,
        );
        let (vertices_from, indices_from) = (mesh.vertices.len(), mesh.indices.len());
        if let Some((painted, (vertices, indices))) = painted.and_then(|painted| {
            painted
                .halos
                .get(&outline)
                .map(|triangles| (&painted.mesh, triangles))
        }) {
            let (from, to) = (vertices.start as u32, vertices_from as u32);
            mesh.vertices
                .extend_from_slice(&painted.vertices[vertices.clone()]);
            mesh.indices.extend(
                painted.indices[indices.clone()]
                    .iter()
                    .map(|&index| index - from + to),
            );
        } else {
            let (dash, gap, width) = match item.severity {
                DrawingSheetOverflowSeverity::OutsideBorder => (5.0, 4.0, 1.4),
                DrawingSheetOverflowSeverity::OffPaper => (7.0, 3.0, 1.6),
                DrawingSheetOverflowSeverity::TitleBlockCollision => (2.0, 3.0, 1.4),
            };
            Shape::dashed_line_many(
                &rect_outline(screen),
                Stroke::new(width, paint.ink),
                dash,
                gap,
                &mut dashes,
            );
            for dash in dashes.drain(..) {
                tessellator.tessellate_shape(dash, &mut mesh);
            }
        }
        halos.entry(outline).or_insert((
            vertices_from..mesh.vertices.len(),
            indices_from..mesh.indices.len(),
        ));
    }
    (mesh, halos)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DrawingSheetOverflowTarget {
    Component(u64),
    Wire(u64),
    Bus(u64),
    BusTap(u64),
    Junction(u64),
    NetLabel(u64),
    DesignNote(u64),
    DocumentationShape(u64),
}

impl DrawingSheetOverflowTarget {
    pub const fn kind_label(self) -> &'static str {
        match self {
            Self::Component(_) => "Instance",
            Self::Wire(_) => "Wire",
            Self::Bus(_) => "Bus",
            Self::BusTap(_) => "Bus tap",
            Self::Junction(_) => "Junction",
            Self::NetLabel(_) => "Net label",
            Self::DesignNote(_) => "Design note",
            Self::DocumentationShape(_) => "Documentation",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DrawingSheetOverflowSeverity {
    OutsideBorder,
    OffPaper,
    TitleBlockCollision,
}

impl DrawingSheetOverflowSeverity {
    pub const fn label(self) -> &'static str {
        match self {
            Self::OutsideBorder => "Outside the drawing border",
            Self::OffPaper => "Beyond the paper edge",
            Self::TitleBlockCollision => "Overlapping the title block",
        }
    }
}

/// How an overflow report names its object. A part drag finds every report
/// afresh each frame and the list shows a few of them, so a name made of a
/// kind and an id keeps the two and is spelt only when it is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrawingSheetOverflowIdentity {
    /// The object's kind and id, spelt `wire:7`.
    Numbered { kind: &'static str, id: u64 },
    /// A name spelt from the object itself.
    Named(String),
}

impl std::fmt::Display for DrawingSheetOverflowIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Numbered { kind, id } => write!(formatter, "{kind}:{id}"),
            Self::Named(name) => formatter.write_str(name),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DrawingSheetOverflowItem {
    pub target: DrawingSheetOverflowTarget,
    pub identity: DrawingSheetOverflowIdentity,
    pub kind: &'static str,
    pub outside_border: bool,
    pub off_paper: bool,
    pub title_block_collision: bool,
    /// Primary row treatment only. Summary facts use the independent flags
    /// above so off-paper content remains part of the outside-border total
    /// and title-block collisions remain separately reviewable.
    pub severity: DrawingSheetOverflowSeverity,
    pub sheet_coordinates_mm: (f64, f64),
    pub zone: Option<String>,
    pub bounds: WorldRect,
}

impl DrawingSheetOverflowItem {
    pub fn center(&self) -> Point {
        Point::new(
            ((self.bounds.min_x + self.bounds.max_x) * 0.5).round() as i32,
            ((self.bounds.min_y + self.bounds.max_y) * 0.5).round() as i32,
        )
    }
}

#[derive(Debug, Clone)]
pub struct DrawingSheetOverflowSummary {
    pub outside_border: usize,
    pub off_paper: usize,
    pub title_block_collisions: usize,
    pub first_target: Option<DrawingSheetOverflowTarget>,
    pub items: Vec<DrawingSheetOverflowItem>,
}

impl DrawingSheetOverflowSummary {
    pub fn is_clear(&self) -> bool {
        self.items.is_empty()
    }

    pub fn finding_count(&self) -> usize {
        self.items.len()
    }
}

/// Resolve the non-blocking authored-content advisories used by both the
/// canvas and the Problems page. Keeping one report authority prevents their counts
/// and navigation targets from drifting.
pub fn drawing_sheet_overflow_summary(
    view: &DesignView<'_>,
    symbol_context: &SchematicSymbolContext,
    sheet: &ActiveDrawingSheet,
) -> DrawingSheetOverflowSummary {
    overflow_summary(overflow_items(view, symbol_context, &sheet.geometry))
}

/// The advisories of `sheet` of the view's catalog, drawn on `geometry`,
/// whichever sheet is in front: the objects the catalog assigns to it, and,
/// where it is the sheet in front, the objects it assigns to none.
pub fn catalog_sheet_overflow_summary(
    view: &DesignView<'_>,
    symbol_context: &SchematicSymbolContext,
    sheet: SheetId,
    geometry: &DrawingSheetGeometry,
) -> DrawingSheetOverflowSummary {
    let catalog = view.sheet_catalog;
    let active = catalog.and_then(SheetCatalog::active_sheet_id);
    let on_sheet = |object_id| {
        catalog
            .and_then(|catalog| catalog.sheet_for_object(object_id))
            .or(active)
            == Some(sheet)
    };
    overflow_summary(overflow_items_among(
        object_bounds(view, symbol_context, on_sheet),
        geometry,
    ))
}

fn overflow_summary(items: Vec<DrawingSheetOverflowItem>) -> DrawingSheetOverflowSummary {
    DrawingSheetOverflowSummary {
        outside_border: items.iter().filter(|item| item.outside_border).count(),
        off_paper: items.iter().filter(|item| item.off_paper).count(),
        title_block_collisions: items
            .iter()
            .filter(|item| item.title_block_collision)
            .count(),
        first_target: items.first().map(|item| item.target),
        items,
    }
}

/// The object a printable extent belongs to, kept so its name is spelt only
/// if it is reported. Every object's extent is measured; few overflow.
#[derive(Debug, Clone, Copy)]
enum PrintableObject<'a> {
    Component(&'a Component),
    Wire(u64),
    Bus(&'a Bus),
    BusTap(&'a BusTap),
    Junction(u64),
    NetLabel(&'a NetLabel),
    DesignNote(&'a DesignNote),
    DocumentationShape(&'a DocumentationShape),
}

impl PrintableObject<'_> {
    /// How an overflow report names the object.
    fn identity(self) -> DrawingSheetOverflowIdentity {
        use DrawingSheetOverflowIdentity::{Named, Numbered};
        match self {
            Self::Component(component) if component.name.trim().is_empty() => Numbered {
                kind: "instance",
                id: component.id,
            },
            Self::Component(component) => Named(component.name.clone()),
            Self::Wire(id) => Numbered { kind: "wire", id },
            Self::Bus(bus) => bus.declaration.as_ref().map_or(
                Numbered {
                    kind: "bus",
                    id: bus.id,
                },
                |declaration| Named(declaration.to_string()),
            ),
            Self::BusTap(tap) => Named(format!("tap:{} \u{00b7} {}", tap.id, tap.slice)),
            Self::Junction(id) => Numbered {
                kind: "junction",
                id,
            },
            Self::NetLabel(label) if label.name.trim().is_empty() => Numbered {
                kind: "net-label",
                id: label.id,
            },
            Self::NetLabel(label) => Named(label.name.clone()),
            Self::DesignNote(note) => {
                Named(format!("note:{} \u{00b7} {}", note.id, note.kind.label()))
            }
            Self::DocumentationShape(shape) => Named(format!(
                "shape:{} \u{00b7} {}",
                shape.id,
                shape.kind().label()
            )),
        }
    }
}

#[derive(Debug, Clone)]
struct PrintableObjectBounds<'a> {
    target: DrawingSheetOverflowTarget,
    object: PrintableObject<'a>,
    kind: &'static str,
    bounds: WorldRect,
    /// Conductors retain their exact routed centerline so concave route
    /// envelopes cannot manufacture title-block collisions. Instances use
    /// their symbol bounds because that rectangle is their printable extent.
    route: Option<Cow<'a, [Point]>>,
}

/// Compact, modal-safe snapshot of one durable object that hardcopy emits.
///
/// A sheet preview cannot borrow the live schematic while a modal holds its
/// own state, so the preview takes this owned representation from the same
/// object/bounds authority as canvas overflow detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawingSheetPrintablePreviewKind {
    Component,
    Conductor,
    Junction,
    NetLabel,
    DesignNote,
    DocumentationShape,
}

#[derive(Debug, Clone)]
pub struct DrawingSheetPrintablePreview {
    pub kind: DrawingSheetPrintablePreviewKind,
    pub bounds: WorldRect,
    pub path: Vec<Point>,
}

impl PrintableObjectBounds<'_> {
    fn is_contained_by(&self, rect: WorldRect) -> bool {
        self.route.as_ref().map_or_else(
            || rect.contains_rect(self.bounds),
            |route| {
                route
                    .iter()
                    .all(|point| rect.contains_point(f64::from(point.x), f64::from(point.y)))
            },
        )
    }

    fn intersects(&self, rect: WorldRect) -> bool {
        self.route.as_ref().map_or_else(
            || rect.intersects(self.bounds),
            |route| polyline_intersects_rect(route, rect),
        )
    }
}

fn overflow_items(
    view: &DesignView<'_>,
    symbol_context: &SchematicSymbolContext,
    geometry: &DrawingSheetGeometry,
) -> Vec<DrawingSheetOverflowItem> {
    overflow_items_among(active_object_bounds(view, symbol_context), geometry)
}

fn overflow_items_among(
    objects: Vec<PrintableObjectBounds<'_>>,
    geometry: &DrawingSheetGeometry,
) -> Vec<DrawingSheetOverflowItem> {
    objects
        .into_iter()
        .filter_map(|object| {
            let outside_border = !object.is_contained_by(geometry.content_area);
            let off_paper = !object.is_contained_by(geometry.paper);
            let title_block_collision = geometry
                .title_block
                .is_some_and(|title_block| object.intersects(title_block));
            (outside_border || title_block_collision).then_some(DrawingSheetOverflowItem {
                outside_border,
                off_paper,
                title_block_collision,
                severity: if off_paper {
                    DrawingSheetOverflowSeverity::OffPaper
                } else if title_block_collision {
                    DrawingSheetOverflowSeverity::TitleBlockCollision
                } else {
                    DrawingSheetOverflowSeverity::OutsideBorder
                },
                sheet_coordinates_mm: geometry
                    .world_to_sheet_mm(object.bounds.min_x, object.bounds.min_y),
                zone: geometry.zone_reference(
                    (object.bounds.min_x + object.bounds.max_x) * 0.5,
                    (object.bounds.min_y + object.bounds.max_y) * 0.5,
                ),
                target: object.target,
                identity: object.object.identity(),
                kind: object.kind,
                bounds: object.bounds,
            })
        })
        .collect()
}

fn active_object_bounds<'a>(
    view: &DesignView<'a>,
    symbol_context: &SchematicSymbolContext,
) -> Vec<PrintableObjectBounds<'a>> {
    object_bounds(view, symbol_context, view.visibility_test())
}

/// The printable extent of every object of the drawing `visible` keeps.
fn object_bounds<'a>(
    view: &DesignView<'a>,
    symbol_context: &SchematicSymbolContext,
    visible: impl Fn(u64) -> bool,
) -> Vec<PrintableObjectBounds<'a>> {
    let mut bounds = Vec::new();
    for component in &view.document.components {
        if visible(component.id) {
            let (min, max) = symbol_context.component_bounds(component);
            // Hardcopy always emits the retained instance name and value at
            // the instance anchor. Its semantic bounds authority gives the
            // longer label two world units per source character, so include
            // the same deterministic horizontal extent in sheet previews and
            // canvas overflow rather than reviewing only the symbol body. A
            // source letters its waveform as a summary, line by line, not its
            // whole table, so its longest lettered line is what is measured.
            let value = rspice_design::schematic::value_label::component_value_label(component);
            let value_width = value.lines().map(str::len).max().unwrap_or(0);
            let label_width = component
                .name
                .len()
                .max(value_width)
                .saturating_mul(2)
                .min(i32::MAX as usize) as i32;
            let label_max =
                Point::new(component.pos.x.saturating_add(label_width), component.pos.y);
            bounds.push(PrintableObjectBounds {
                target: DrawingSheetOverflowTarget::Component(component.id),
                object: PrintableObject::Component(component),
                kind: DrawingSheetOverflowTarget::Component(component.id).kind_label(),
                bounds: WorldRect::from_points(
                    Point::new(min.x.min(component.pos.x), min.y.min(component.pos.y)),
                    Point::new(max.x.max(label_max.x), max.y.max(label_max.y)),
                ),
                route: None,
            });
        }
    }
    for wire in &view.document.wires {
        let bridged = wire.drawn_bridge().map(|bridge| {
            let ([low_x, low_y], [high_x, high_y]) = bridge.stroke_bounds();
            let first = wire.points[0];
            [
                first + Point::new(low_x.floor() as i32, low_y.floor() as i32),
                first + Point::new(high_x.ceil() as i32, high_y.ceil() as i32),
            ]
        });
        let rect = points_bounds(bridged.as_ref().map_or(&wire.points[..], |ends| &ends[..]));
        if visible(wire.id)
            && let Some(rect) = rect
        {
            bounds.push(PrintableObjectBounds {
                target: DrawingSheetOverflowTarget::Wire(wire.id),
                object: PrintableObject::Wire(wire.id),
                kind: DrawingSheetOverflowTarget::Wire(wire.id).kind_label(),
                bounds: rect,
                route: Some(Cow::Borrowed(&wire.points)),
            });
        }
    }
    for bus in &view.document.buses {
        if visible(bus.id)
            && let Some(rect) = points_bounds(&bus.points)
        {
            bounds.push(PrintableObjectBounds {
                target: DrawingSheetOverflowTarget::Bus(bus.id),
                object: PrintableObject::Bus(bus),
                kind: DrawingSheetOverflowTarget::Bus(bus.id).kind_label(),
                bounds: rect,
                route: Some(Cow::Borrowed(&bus.points)),
            });
        }
    }
    for tap in &view.document.bus_taps {
        if visible(tap.id) {
            let route = crate::bus_geometry::bus_tap_route_points(tap);
            let Some(rect) = points_bounds(&route) else {
                continue;
            };
            bounds.push(PrintableObjectBounds {
                target: DrawingSheetOverflowTarget::BusTap(tap.id),
                object: PrintableObject::BusTap(tap),
                kind: DrawingSheetOverflowTarget::BusTap(tap.id).kind_label(),
                bounds: rect,
                route: Some(Cow::Owned(route)),
            });
        }
    }
    for junction in &view.document.junctions {
        if visible(junction.id) {
            // Hardcopy renders an exact 900 µm filled junction dot. Include
            // that physical radius rather than treating the junction as a
            // dimensionless point at the paper edge.
            const JUNCTION_RADIUS_WORLD: f64 = 900.0 / DRAWING_SHEET_WORLD_UNIT_UM as f64;
            bounds.push(PrintableObjectBounds {
                target: DrawingSheetOverflowTarget::Junction(junction.id),
                object: PrintableObject::Junction(junction.id),
                kind: DrawingSheetOverflowTarget::Junction(junction.id).kind_label(),
                bounds: WorldRect {
                    min_x: f64::from(junction.pos.x) - JUNCTION_RADIUS_WORLD,
                    min_y: f64::from(junction.pos.y) - JUNCTION_RADIUS_WORLD,
                    max_x: f64::from(junction.pos.x) + JUNCTION_RADIUS_WORLD,
                    max_y: f64::from(junction.pos.y) + JUNCTION_RADIUS_WORLD,
                },
                route: None,
            });
        }
    }
    for label in &view.document.net_labels {
        if visible(label.id) {
            let (min, max) = super::net_labels::world_bounds(label);
            bounds.push(PrintableObjectBounds {
                target: DrawingSheetOverflowTarget::NetLabel(label.id),
                object: PrintableObject::NetLabel(label),
                kind: DrawingSheetOverflowTarget::NetLabel(label.id).kind_label(),
                bounds: WorldRect::from_points(min, max),
                route: None,
            });
        }
    }
    for note in &view.document.design_notes {
        if visible(note.id) {
            let (min, max) = super::design_notes::conservative_world_bounds(note);
            bounds.push(PrintableObjectBounds {
                target: DrawingSheetOverflowTarget::DesignNote(note.id),
                object: PrintableObject::DesignNote(note),
                kind: DrawingSheetOverflowTarget::DesignNote(note.id).kind_label(),
                bounds: WorldRect::from_points(min, max),
                route: None,
            });
        }
    }
    for shape in &view.document.documentation_shapes {
        if visible(shape.id) {
            let (min, max) = super::documentation_shapes::world_bounds(shape);
            bounds.push(PrintableObjectBounds {
                target: DrawingSheetOverflowTarget::DocumentationShape(shape.id),
                object: PrintableObject::DocumentationShape(shape),
                kind: DrawingSheetOverflowTarget::DocumentationShape(shape.id).kind_label(),
                bounds: WorldRect::from_points(min, max),
                route: None,
            });
        }
    }
    bounds
}

pub fn drawing_sheet_printable_preview(
    view: &DesignView<'_>,
    symbol_context: &SchematicSymbolContext,
) -> Vec<DrawingSheetPrintablePreview> {
    active_object_bounds(view, symbol_context)
        .into_iter()
        .map(|object| {
            let kind = match object.target {
                DrawingSheetOverflowTarget::Component(_) => {
                    DrawingSheetPrintablePreviewKind::Component
                }
                DrawingSheetOverflowTarget::Wire(_)
                | DrawingSheetOverflowTarget::Bus(_)
                | DrawingSheetOverflowTarget::BusTap(_) => {
                    DrawingSheetPrintablePreviewKind::Conductor
                }
                DrawingSheetOverflowTarget::Junction(_) => {
                    DrawingSheetPrintablePreviewKind::Junction
                }
                DrawingSheetOverflowTarget::NetLabel(_) => {
                    DrawingSheetPrintablePreviewKind::NetLabel
                }
                DrawingSheetOverflowTarget::DesignNote(_) => {
                    DrawingSheetPrintablePreviewKind::DesignNote
                }
                DrawingSheetOverflowTarget::DocumentationShape(_) => {
                    DrawingSheetPrintablePreviewKind::DocumentationShape
                }
            };
            DrawingSheetPrintablePreview {
                kind,
                bounds: object.bounds,
                path: object.route.map(Cow::into_owned).unwrap_or_default(),
            }
        })
        .collect()
}

fn points_bounds(points: &[Point]) -> Option<WorldRect> {
    let first = *points.first()?;
    let mut min = first;
    let mut max = first;
    for point in &points[1..] {
        min.x = min.x.min(point.x);
        min.y = min.y.min(point.y);
        max.x = max.x.max(point.x);
        max.y = max.y.max(point.y);
    }
    Some(WorldRect::from_points(min, max))
}

fn polyline_intersects_rect(points: &[Point], rect: WorldRect) -> bool {
    points
        .iter()
        .any(|point| rect.contains_point(f64::from(point.x), f64::from(point.y)))
        || points
            .windows(2)
            .any(|segment| segment_intersects_rect(segment[0], segment[1], rect))
}

/// Liang-Barsky clipping against an axis-aligned rectangle. Boundary contact
/// counts as an intersection, matching the drawing-sheet collision contract.
fn segment_intersects_rect(start: Point, end: Point, rect: WorldRect) -> bool {
    let x0 = f64::from(start.x);
    let y0 = f64::from(start.y);
    let dx = f64::from(end.x) - x0;
    let dy = f64::from(end.y) - y0;
    let mut entry = 0.0_f64;
    let mut exit = 1.0_f64;

    for (direction, distance) in [
        (-dx, x0 - rect.min_x),
        (dx, rect.max_x - x0),
        (-dy, y0 - rect.min_y),
        (dy, rect.max_y - y0),
    ] {
        if direction.abs() <= f64::EPSILON {
            if distance < 0.0 {
                return false;
            }
            continue;
        }
        let ratio = distance / direction;
        if direction < 0.0 {
            entry = entry.max(ratio);
        } else {
            exit = exit.min(ratio);
        }
        if entry > exit {
            return false;
        }
    }
    true
}

/// A rectangle's outline as a closed polyline from its top-left corner.
fn rect_outline(rect: Rect) -> [Pos2; 5] {
    [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
        rect.left_top(),
    ]
}

/// Paint the sheet's frame: the border, the zone band, its references and
/// the marks, each from the artwork the plot prints and at the physical width
/// the plot prints it, so the screen previews the print.
fn draw_frame(
    painter: &Painter,
    viewport: &Viewport,
    sheet: &ActiveDrawingSheet,
    lod: DrawingSheetLod,
    layers: DrawingSheetLayerVisibility,
    palette: DrawingSheetPalette,
) {
    let pixels_per_point = painter.ctx().pixels_per_point();
    let zoom = viewport.zoom;
    let to_screen = |point: (i64, i64)| sheet_point_to_screen(viewport, point);
    for item in &sheet.geometry.frame.items {
        let (shown, ink) = match item.layer {
            DrawingSheetFrameLayer::Border => (lod.show_border, palette.border),
            DrawingSheetFrameLayer::Zones => (lod.show_border && layers.zones, palette.zone),
            DrawingSheetFrameLayer::ZoneLabels => {
                (lod.show_zone_labels && layers.zones, palette.zone_ink)
            }
            DrawingSheetFrameLayer::CentringMarks => {
                (lod.show_border && layers.centring_marks, palette.border)
            }
            DrawingSheetFrameLayer::SizeDesignation => (lod.show_zone_labels, palette.zone_ink),
            // Trimming marks belong to output that is cut to size.
            DrawingSheetFrameLayer::TrimMarks => (false, palette.zone),
        };
        if !shown {
            continue;
        }
        match &item.mark {
            DrawingSheetFrameMark::Line { from, to, width_um } => {
                painter.line_segment(
                    [to_screen(*from), to_screen(*to)],
                    Stroke::new(frame_line_width(*width_um, zoom, pixels_per_point), ink),
                );
            }
            DrawingSheetFrameMark::Rect { rect, width_um } => {
                painter.rect_stroke(
                    WorldRect::from_physical(*rect).screen_rect(viewport),
                    0.0,
                    Stroke::new(frame_line_width(*width_um, zoom, pixels_per_point), ink),
                    StrokeKind::Middle,
                );
            }
            DrawingSheetFrameMark::FilledRect { rect } => {
                painter.rect_filled(
                    WorldRect::from_physical(*rect).screen_rect(viewport),
                    0.0,
                    ink,
                );
            }
            DrawingSheetFrameMark::FilledPolygon { points } => {
                painter.add(Shape::convex_polygon(
                    points.iter().copied().map(to_screen).collect(),
                    ink,
                    Stroke::NONE,
                ));
            }
            DrawingSheetFrameMark::Text {
                centre,
                text,
                lettering_um,
            } => {
                rspice_ui_kit::text::paint_text(
                    painter,
                    to_screen(*centre),
                    Align2::CENTER_CENTER,
                    text,
                    frame_lettering_font(*lettering_um, zoom),
                    ink,
                );
            }
        }
    }
}

fn draw_title_block(
    painter: &Painter,
    block: Rect,
    lod: DrawingSheetLod,
    zoom: f32,
    palette: DrawingSheetPalette,
    resolve_title_fields: impl FnOnce() -> Vec<ResolvedDrawingSheetTitleField>,
    sheet: &ActiveDrawingSheet,
) {
    // The plot's line widths, magnified with the sheet as its lettering is.
    let pixels_per_point = painter.ctx().pixels_per_point();
    let effective_template = sheet.geometry.physical.effective_title_block_template;
    let outline_stroke = Stroke::new(
        title_line_width(effective_template.outline_um(), zoom, pixels_per_point),
        palette.border,
    );
    let rule_stroke = |width_um: u64| {
        Stroke::new(
            title_line_width(width_um, zoom, pixels_per_point),
            palette.zone,
        )
    };
    let corners = vec![
        block.left_top(),
        block.right_top(),
        block.right_bottom(),
        block.left_bottom(),
    ];
    painter.add(Shape::convex_polygon(
        corners.clone(),
        palette.block,
        Stroke::NONE,
    ));
    // The form hardcopy and the sheet previews draw too, in physical units on the
    // block, mapped onto the screen.
    let Some((layout, logo_seat)) = drawing_sheet_title_layout_with_owner_logo(
        &sheet.format,
        &sheet.geometry.physical,
        sheet.owner_logo.as_ref(),
    ) else {
        return;
    };
    let x_at = |x_um: u64| block.left() + block.width() * x_um as f32 / layout.width_um as f32;
    let y_at = |y_um: u64| block.top() + block.height() * y_um as f32 / layout.height_um as f32;
    let mut field_grid = block;
    field_grid.min.x = x_at(layout.grid_x_um);
    if let Some(logo) = sheet.format.title_block_logo(effective_template) {
        painter.line_segment(
            [
                pos2(field_grid.left(), block.top()),
                pos2(field_grid.left(), block.bottom()),
            ],
            rule_stroke(DRAWING_SHEET_TITLE_RULE_UM),
        );
        draw_managed_title_logo(
            painter,
            Rect::from_min_max(block.left_top(), pos2(field_grid.left(), block.bottom())),
            logo,
            palette,
        );
    }
    // The owner's logo, where the form seats it, as it prints. A dark block
    // seats it on a plate of paper, as the printed page does, rather than
    // recolouring it: a brand's mark keeps its own colours, and its dark
    // parts stay legible.
    if let (Some(seat), Some(logo)) = (logo_seat, &sheet.owner_logo)
        && let Some(texture) = owner_logo_texture(painter.ctx(), logo)
    {
        let picture = Rect::from_min_max(
            pos2(x_at(seat.x_um), y_at(seat.y_um)),
            pos2(
                x_at(seat.x_um + seat.width_um),
                y_at(seat.y_um + seat.height_um),
            ),
        );
        // The plate is the paper the picture covers, so it stands clear of
        // the cell's rules and the owner's name wherever the picture does.
        if let Some(plate) = palette.logo_plate {
            painter.rect_filled(picture, 0.0, plate);
        }
        painter.image(
            texture.id(),
            picture,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    }
    // Each cell's own rules, each drawn once at its own width. They are the
    // form, drawn wherever the frame is, so a block whose lettering is too
    // small to read is still the ruled form it prints as.
    if lod.show_border {
        for rule in &layout.rules {
            painter.line_segment(
                [
                    pos2(x_at(rule.from_x_um), y_at(rule.from_y_um)),
                    pos2(x_at(rule.to_x_um), y_at(rule.to_y_um)),
                ],
                rule_stroke(rule.width_um),
            );
        }
    }
    // The outline goes on last, so the cell rules end at it rather than
    // cutting across it.
    painter.add(Shape::closed_line(corners, outline_stroke));
    if !lod.show_border {
        return;
    }
    let fields = resolve_title_fields();
    if fields.is_empty() {
        return;
    }
    let padding = authored_title_cell_padding(layout.padding_um) * zoom;
    for line in layout.lettering_measured(&fields, &DrawingSheetTitleWidth) {
        if !lod.show_title_block_fields {
            greek_title_line(painter, &line, &x_at, &y_at, palette);
            continue;
        }
        let cell = &layout.cells[line.cell];
        let clip = Rect::from_min_max(
            pos2(x_at(cell.x_um), y_at(cell.y_um)),
            pos2(
                x_at(cell.x_um + cell.width_um),
                y_at(cell.y_um + cell.height_um),
            ),
        )
        .shrink2(vec2(padding, 0.0));
        // Each line sits on the seat hardcopy also places it on. Anchoring a
        // line on its own centre leaves the vertical placement to the font's
        // real metrics rather than to a guessed line box. The text is the
        // form's own wording, cut to the cell's physical budget, so zoom and
        // monitor DPI cannot disagree with a sheet preview or the plot.
        let (color, weight) = match line.role {
            DrawingSheetTitleLetteringRole::Caption => {
                (palette.block_label, theme::FontWeight::Regular)
            }
            // Only the document identifier is set in the heavier weight; the
            // plot letters it the same way.
            DrawingSheetTitleLetteringRole::Value if line.emphasised => {
                (palette.block_ink, theme::FontWeight::Medium)
            }
            DrawingSheetTitleLetteringRole::Value => {
                (palette.block_ink, theme::FontWeight::Regular)
            }
        };
        // A value read right to left is set against the right of its run,
        // as the plot sets it.
        let (x_um, anchor) = match line.align {
            DrawingSheetTitleAlign::Left => (line.x_um, Align2::LEFT_CENTER),
            DrawingSheetTitleAlign::Right => (line.x_um + line.width_um, Align2::RIGHT_CENTER),
        };
        rspice_ui_kit::text::paint_text(
            &painter.with_clip_rect(clip),
            pos2(x_at(x_um), y_at(line.seat_um)),
            anchor,
            line.text,
            theme::mono(
                drawing_sheet_font_size(zoom, authored_lettering(line.lettering_um)),
                weight,
            ),
            color,
        );
    }
}

/// A title line too small to letter, drawn as a bar over the length the
/// line would take and about the height of its lower-case letters, in the
/// line's own ink at reduced strength.
fn greek_title_line(
    painter: &Painter,
    line: &DrawingSheetTitleLettering,
    x_at: &impl Fn(u64) -> f32,
    y_at: &impl Fn(u64) -> f32,
    palette: DrawingSheetPalette,
) {
    let length_um = DrawingSheetTitleWidth
        .width_um(&line.text, line.lettering_um, line.emphasised)
        .min(line.width_um);
    let (left_um, right_um) = match line.align {
        DrawingSheetTitleAlign::Left => (line.x_um, line.x_um + length_um),
        DrawingSheetTitleAlign::Right => (
            line.x_um + line.width_um - length_um,
            line.x_um + line.width_um,
        ),
    };
    let half_um = line.lettering_um * 3 / 10;
    let one_pixel = 1.0 / painter.pixels_per_point();
    let top = y_at(line.seat_um.saturating_sub(half_um));
    let bottom = y_at(line.seat_um + half_um).max(top + one_pixel);
    let ink = match line.role {
        DrawingSheetTitleLetteringRole::Caption => palette.block_label,
        DrawingSheetTitleLetteringRole::Value => palette.block_ink,
    };
    painter.rect_filled(
        Rect::from_min_max(pos2(x_at(left_um), top), pos2(x_at(right_um), bottom)),
        0.0,
        ink.gamma_multiply(0.45),
    );
}

/// Sheet one of several on the ASME form says every sheet is at the same
/// revision, above its block, where the plot letters it.
fn draw_same_revision_note(
    painter: &Painter,
    viewport: &Viewport,
    lod: DrawingSheetLod,
    palette: DrawingSheetPalette,
    sheet: &ActiveDrawingSheet,
) {
    if !lod.show_title_block_fields {
        return;
    }
    let Some(note) = sheet
        .format
        .same_revision_note(&sheet.geometry.physical, &sheet.page_label)
    else {
        return;
    };
    rspice_ui_kit::text::paint_text(
        painter,
        sheet_point_to_screen(viewport, (note.x_um, note.seat_um)),
        Align2::LEFT_CENTER,
        note.text,
        theme::mono(
            drawing_sheet_font_size(viewport.zoom, authored_lettering(note.lettering_um)),
            theme::FontWeight::Regular,
        ),
        palette.block_ink,
    );
}

/// Screen width of a title-block line `width_um` wide on paper: magnified
/// with the sheet, and never thinner than one physical pixel.
fn title_line_width(width_um: u64, zoom: f32, pixels_per_point: f32) -> f32 {
    let points = width_um as f32 / 1_000.0 * DRAWING_SHEET_UNITS_PER_MM as f32 * zoom.max(0.0);
    points.max(1.0 / pixels_per_point.max(0.5))
}

/// The width a title-block line is set at on the sheet: the shaped width of
/// the faces print letters it in, which the canvas letters it in too. The
/// canvas, the plot and the sheet's own check of its title values all cut a
/// value by it, so a value is cut short at the same place on each.
#[derive(Debug, Clone, Copy, Default)]
pub struct DrawingSheetTitleWidth;

impl DrawingSheetTitleMeasure for DrawingSheetTitleWidth {
    fn width_um(&self, text: &str, lettering_um: u64, emphasised: bool) -> u64 {
        let weight = if emphasised {
            theme::FontWeight::Medium
        } else {
            theme::FontWeight::Regular
        };
        let ems = rspice_ui_kit::text::printed_width_em(&theme::mono(1.0, weight).family, text);
        (ems * drawing_sheet_mono_em_um(lettering_um) as f64).ceil() as u64
    }
}

/// Horizontal padding between a title-grid rule and its lettering, in world
/// units — scale it by the zoom before applying it to a screen rectangle.
/// Canvas and hardcopy inset by the same physical amount, and the character
/// budget subtracts exactly this much from the cell, so a padding that drifts
/// with zoom would put the budget and the painted text back out of step.
fn authored_title_cell_padding(padding_um: u64) -> f32 {
    padding_um as f32 * DRAWING_SHEET_UNITS_PER_MM as f32 / 1_000.0
}

fn draw_managed_title_logo(
    painter: &Painter,
    reserved: Rect,
    logo: &rspice_design_model::design_management::DrawingSheetManagedLogo,
    palette: DrawingSheetPalette,
) {
    let inset = (reserved.width().min(reserved.height()) * 0.08).max(1.0);
    let content = reserved.shrink(inset);
    if content.width() <= 0.0 || content.height() <= 0.0 {
        return;
    }
    let basis = f32::from(DRAWING_SHEET_MANAGED_LOGO_COORDINATE_BASIS);
    let stroke = Stroke::new(0.9, palette.block_ink);
    for primitive in logo.primitives() {
        let points = primitive
            .points()
            .iter()
            .map(|point| {
                pos2(
                    egui::lerp(
                        content.left()..=content.right(),
                        f32::from(point.x()) / basis,
                    ),
                    egui::lerp(
                        content.top()..=content.bottom(),
                        f32::from(point.y()) / basis,
                    ),
                )
            })
            .collect::<Vec<_>>();
        if primitive.filled() {
            painter.add(Shape::convex_polygon(points, palette.block_ink, stroke));
        } else if primitive.closed() {
            painter.add(Shape::closed_line(points, stroke));
        } else {
            painter.add(Shape::line(points, stroke));
        }
    }
}

fn draw_origin(
    painter: &Painter,
    paper: Rect,
    zoom: f32,
    palette: DrawingSheetPalette,
    lettering: DrawingSheetLettering,
) {
    let stroke = Stroke::new(1.0, palette.zone_ink);
    painter.line_segment(
        [paper.left_top(), paper.left_top() + vec2(9.0, 0.0)],
        stroke,
    );
    painter.line_segment(
        [paper.left_top(), paper.left_top() + vec2(0.0, 9.0)],
        stroke,
    );
    painter.text(
        paper.left_top() + vec2(5.0, 11.0),
        Align2::LEFT_TOP,
        "0,0",
        theme::mono(
            drawing_sheet_font_size(zoom, authored_lettering(lettering.data_um)),
            theme::FontWeight::Regular,
        ),
        palette.zone_ink,
    );
}

fn draw_dimensions(
    painter: &Painter,
    paper: Rect,
    zoom: f32,
    palette: DrawingSheetPalette,
    sheet: &ActiveDrawingSheet,
) {
    let (width, height) = sheet.format.oriented_dimensions_um();
    let unit = sheet.format.display_unit;
    let lettering = sheet.format.authored_size.lettering();
    painter.text(
        paper.center_top() - vec2(0.0, 7.0),
        Align2::CENTER_BOTTOM,
        format!("{} {}", unit.format_um(width), unit.suffix()),
        theme::mono(
            drawing_sheet_font_size(zoom, authored_lettering(lettering.data_um)),
            theme::FontWeight::Regular,
        ),
        palette.zone_ink,
    );
    // The height reads upward along the paper's left edge, as a drawing
    // letters a vertical dimension, so a fitted sheet never clips it.
    super::drawing::paint_upward_text(
        painter,
        paper.left_center() - vec2(7.0, 0.0),
        Align2::CENTER_BOTTOM,
        &format!("{} {}", unit.format_um(height), unit.suffix()),
        theme::mono(
            drawing_sheet_font_size(zoom, authored_lettering(lettering.data_um)),
            theme::FontWeight::Regular,
        ),
        palette.zone_ink,
    );
}

mod owner_logo;
pub use owner_logo::{decode_owner_logo, owner_logo_texture};

#[cfg(test)]
mod tests;
