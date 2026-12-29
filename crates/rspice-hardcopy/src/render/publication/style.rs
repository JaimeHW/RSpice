//! Shared publication styling for vector and raster hardcopy backends.
//!
//! This module keeps color, dash, hatch, and text policies backend-neutral so
//! SVG, PDF, preview, and printer output remain visually equivalent.

use super::*;

/// The family names a publication puts on its text, and the face each one is
/// published from.
///
/// The names are deliberately not the vendor's, so that an artifact lays out
/// from the face it carries rather than from whatever face of the same name
/// happens to be installed where it is opened. That only holds while every
/// side agrees on the spelling: a family the writers name and the rasteriser
/// cannot resolve is not an error anywhere — the text is silently dropped —
/// so both sides read the names from here.
pub(super) const PUBLICATION_SANS: &str = "RSpice Plex Sans";
/// See [`PUBLICATION_SANS`].
pub(super) const PUBLICATION_MONO: &str = "RSpice Plex Mono";
/// See [`PUBLICATION_SANS`]. The symbols face is the product's own, so its
/// published family is its own name.
pub(super) const PUBLICATION_SYMBOLS: &str = "RSpice Symbols";
/// See [`PUBLICATION_SANS`].
#[cfg(not(target_arch = "wasm32"))]
pub(super) const PUBLICATION_SANS_ARABIC: &str = "RSpice Plex Sans Arabic";
/// See [`PUBLICATION_SANS`].
#[cfg(not(target_arch = "wasm32"))]
pub(super) const PUBLICATION_SANS_HEBREW: &str = "RSpice Plex Sans Hebrew";
/// See [`PUBLICATION_SANS`].
#[cfg(not(target_arch = "wasm32"))]
pub(super) const PUBLICATION_SANS_THAI: &str = "RSpice Plex Sans Thai";

/// The family and CSS weight each embedded face is published under.
pub(super) const fn publication_face(face: Face) -> (&'static str, &'static str) {
    match face {
        Face::SansRegular => (PUBLICATION_SANS, "400"),
        Face::SansMedium => (PUBLICATION_SANS, "500"),
        Face::SansSemibold => (PUBLICATION_SANS, "600"),
        Face::MonoRegular => (PUBLICATION_MONO, "400"),
        Face::MonoMedium => (PUBLICATION_MONO, "500"),
        Face::Symbols => (PUBLICATION_SYMBOLS, "400"),
        #[cfg(not(target_arch = "wasm32"))]
        Face::SansArabicRegular => (PUBLICATION_SANS_ARABIC, "400"),
        #[cfg(not(target_arch = "wasm32"))]
        Face::SansArabicSemibold => (PUBLICATION_SANS_ARABIC, "600"),
        #[cfg(not(target_arch = "wasm32"))]
        Face::SansHebrewRegular => (PUBLICATION_SANS_HEBREW, "400"),
        #[cfg(not(target_arch = "wasm32"))]
        Face::SansHebrewSemibold => (PUBLICATION_SANS_HEBREW, "600"),
        #[cfg(not(target_arch = "wasm32"))]
        Face::SansThaiRegular => (PUBLICATION_SANS_THAI, "400"),
        #[cfg(not(target_arch = "wasm32"))]
        Face::SansThaiSemibold => (PUBLICATION_SANS_THAI, "600"),
    }
}

/// The primitives `page` draws, in painter's order: those of its own section
/// that reach the part of it the page shows. A long table is one section over
/// many pages, and each carries its own rows.
pub(in crate::render) fn page_primitives<'a>(
    scene: &'a HardcopyScene,
    page: &PreviewPage,
) -> Result<Vec<&'a ScenePrimitive>, HardcopyRenderError> {
    let drawn = match page_section(scene, page)? {
        Some(section) => scene
            .primitives
            .get(section.primitive_start..section.primitive_end)
            .ok_or(HardcopyRenderError::AggregatePaginationMismatch)?,
        None => scene.primitives.as_slice(),
    };
    let shown = page_transform(page).shown(page.geometry().content_rect());
    Ok(drawn
        .iter()
        .filter(|primitive| {
            let reach = primitive_reach(primitive);
            reach[0] <= shown[2]
                && reach[1] <= shown[3]
                && reach[2] >= shown[0]
                && reach[3] >= shown[1]
        })
        .collect())
}

/// What the legend on `page` names: the objects drawn on it.
pub(in crate::render) fn page_legend<'a>(
    scene: &'a HardcopyScene,
    page: &PreviewPage,
) -> Result<&'a [LegendEntry], HardcopyRenderError> {
    match page_section(scene, page)?.map(|section| section.legend) {
        Some((start, end)) => scene
            .legend
            .get(start..end)
            .ok_or(HardcopyRenderError::AggregatePaginationMismatch),
        None => Ok(&scene.legend),
    }
}

/// What `page` is headed: the document it draws, by its own name within an aggregate.
pub(super) fn page_title<'a>(
    scene: &'a HardcopyScene,
    page: &PreviewPage,
) -> Result<&'a str, HardcopyRenderError> {
    Ok(page_section(scene, page)?.map_or(scene.metadata.title(), |section| &section.display_name))
}

fn page_section<'a>(
    scene: &'a HardcopyScene,
    page: &PreviewPage,
) -> Result<Option<&'a AggregateSection>, HardcopyRenderError> {
    if scene.aggregate_sections.is_empty() {
        return Ok(None);
    }
    scene
        .aggregate_sections
        .iter()
        .find(|section| section.ordinal == page.section_ordinal())
        .map(Some)
        .ok_or(HardcopyRenderError::AggregatePaginationMismatch)
}

/// The box a primitive's ink stays within, in scene micrometres as left, top,
/// right and bottom: its geometry with room for its line's mitres, and for
/// text the room of letters twice as wide as they are tall, on either side of
/// its origin.
fn primitive_reach(primitive: &ScenePrimitive) -> [f64; 4] {
    let around = |points: &mut dyn Iterator<Item = ScenePoint>, room: f64| {
        let mut reach = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        for point in points {
            let (x, y) = (point.x.micrometres() as f64, point.y.micrometres() as f64);
            reach[0] = reach[0].min(x - room);
            reach[1] = reach[1].min(y - room);
            reach[2] = reach[2].max(x + room);
            reach[3] = reach[3].max(y + room);
        }
        reach
    };
    let rectangle = |x: Length, y: Length, width: Length, height: Length, room: f64| {
        let (x, y) = (x.micrometres() as f64, y.micrometres() as f64);
        [
            x - room,
            y - room,
            x + width.micrometres() as f64 + room,
            y + height.micrometres() as f64 + room,
        ]
    };
    let mitre = |stroke: Option<StrokeStyle>| {
        stroke.map_or(0.0, |stroke| stroke.width.micrometres() as f64 * 4.0)
    };
    let radius = |center: ScenePoint, x: Length, y: Length, room: f64| {
        let (across, down) = (x.micrometres() as f64 + room, y.micrometres() as f64 + room);
        let (x, y) = (center.x.micrometres() as f64, center.y.micrometres() as f64);
        [x - across, y - down, x + across, y + down]
    };
    match primitive {
        ScenePrimitive::Line { from, to, stroke } => {
            around(&mut [*from, *to].into_iter(), mitre(Some(*stroke)))
        }
        ScenePrimitive::Polyline { points, stroke, .. } => {
            around(&mut points.iter().copied(), mitre(Some(*stroke)))
        }
        ScenePrimitive::Rect { rect, stroke, .. } => {
            rectangle(rect.x, rect.y, rect.width, rect.height, mitre(*stroke))
        }
        ScenePrimitive::Circle {
            center,
            radius: reach,
            stroke,
            ..
        } => radius(*center, *reach, *reach, mitre(*stroke)),
        ScenePrimitive::Ellipse {
            center,
            radius_x,
            radius_y,
            stroke,
            ..
        } => radius(*center, *radius_x, *radius_y, mitre(Some(*stroke))),
        ScenePrimitive::RasterImage { rect, .. } => {
            rectangle(rect.x, rect.y, rect.width, rect.height, 0.0)
        }
        ScenePrimitive::Text {
            origin,
            text,
            size,
            rotation,
            ..
        } => {
            let along = text.len() as f64 * size.micrometres() as f64 * 2.0;
            let across = size.micrometres() as f64 * 2.0;
            let (x, y) = (origin.x.micrometres() as f64, origin.y.micrometres() as f64);
            let (across_x, across_y) = match rotation {
                SceneTextRotation::Upright => (along, across),
                SceneTextRotation::Clockwise90 | SceneTextRotation::CounterClockwise90 => {
                    (across, along)
                }
            };
            [x - across_x, y - across_y, x + across_x, y + across_y]
        }
        ScenePrimitive::ClippedGroup {
            destination_origin,
            clip_extent,
            ..
        } => rectangle(
            destination_origin.x,
            destination_origin.y,
            clip_extent.width(),
            clip_extent.height(),
            0.0,
        ),
    }
}

impl PageTransform {
    pub(super) fn point(self, point: ScenePoint) -> (f64, f64) {
        (
            self.axis_for(
                self.content_rect.x.micrometres(),
                point.x.micrometres(),
                self.window.x.micrometres(),
                self.source_origin.x.micrometres(),
                self.destination_origin.x.micrometres(),
            ),
            self.axis_for(
                self.content_rect.y.micrometres(),
                point.y.micrometres(),
                self.window.y.micrometres(),
                self.source_origin.y.micrometres(),
                self.destination_origin.y.micrometres(),
            ),
        )
    }

    pub(super) fn axis_for(
        self,
        page_origin: u64,
        source: u64,
        window_origin: u64,
        source_origin: u64,
        destination_origin: u64,
    ) -> f64 {
        page_origin as f64
            + (source as f64 - source_origin as f64 + destination_origin as f64)
                * self.scale.numerator() as f64
                / self.scale.denominator() as f64
            - window_origin as f64
    }

    pub(super) fn remap(self, source_origin: ScenePoint, destination_origin: ScenePoint) -> Self {
        Self {
            source_origin,
            destination_origin,
            ..self
        }
    }

    /// The part of the scene that `clip`, a rectangle on the page, shows, as
    /// left, top, right and bottom. A line is drawn no thinner than a printer
    /// can, so a centimetre of paper around it counts as shown.
    fn shown(self, clip: PageRect) -> [f64; 4] {
        const ROOM_UM: f64 = 10_000.0;
        let axis =
            |clip: u64, page: u64, window: u64, source: u64, destination: u64, length: u64| {
                let at = |on_page: f64| {
                    (on_page - page as f64 + window as f64) / self.scale_factor() + source as f64
                        - destination as f64
                };
                (
                    at(clip as f64 - ROOM_UM),
                    at(clip as f64 + length as f64 + ROOM_UM),
                )
            };
        let (left, right) = axis(
            clip.x.micrometres(),
            self.content_rect.x.micrometres(),
            self.window.x.micrometres(),
            self.source_origin.x.micrometres(),
            self.destination_origin.x.micrometres(),
            clip.width.micrometres(),
        );
        let (top, bottom) = axis(
            clip.y.micrometres(),
            self.content_rect.y.micrometres(),
            self.window.y.micrometres(),
            self.source_origin.y.micrometres(),
            self.destination_origin.y.micrometres(),
            clip.height.micrometres(),
        );
        [left, top, right, bottom]
    }

    pub(super) fn length(self, value: Length) -> f64 {
        value.micrometres() as f64 * self.scale.numerator() as f64 / self.scale.denominator() as f64
    }

    pub(super) fn scale_factor(self) -> f64 {
        self.scale.numerator() as f64 / self.scale.denominator() as f64
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ResolvedStroke {
    pub(super) color: Rgb8,
    pub(super) width_um: f64,
    pub(super) pattern: StrokePattern,
    pub(super) exact_dash_um: Option<(f64, f64)>,
    pub(super) exact_dot_spacing_um: Option<f64>,
}

pub(super) fn page_transform(page: &PreviewPage) -> PageTransform {
    let mut content_rect = page.geometry().content_rect();
    let (across, down) = page.inset();
    content_rect.x = Length::from_micrometres(content_rect.x.micrometres() + across.micrometres());
    content_rect.y = Length::from_micrometres(content_rect.y.micrometres() + down.micrometres());
    PageTransform {
        content_rect,
        window: page.scaled_content_window(),
        scale: page.scale(),
        source_origin: ScenePoint::new(Length::ZERO, Length::ZERO),
        destination_origin: ScenePoint::new(Length::ZERO, Length::ZERO),
    }
}

pub(super) fn resolve_stroke(
    plan: &HardcopyPlan,
    transform: PageTransform,
    style: StrokeStyle,
) -> ResolvedStroke {
    let mapping = plan.setup().render().color_mapping();
    let width_um = transform.length(style.width).max(80.0);
    // A series drawn solid, as the sheet draws it, keeps its colour to tell
    // it apart; a page without colour tells it apart by its line instead.
    let series = matches!(
        mapping,
        ColorMapping::GrayscaleWithDashMarkerRedundancy | ColorMapping::Monochrome
    )
    .then_some(style.series_index)
    .flatten()
    .filter(|_| style.pattern == StrokePattern::Solid && style.exact_dash.is_none());
    let (pattern, series_dash) = series.map_or((style.pattern, None), series_line);
    ResolvedStroke {
        color: resolve_color(plan, style.color),
        width_um,
        pattern,
        exact_dash_um: series_dash
            .map(|(dash, gap)| (dash * width_um, gap * width_um))
            .or_else(|| {
                style
                    .exact_dash
                    .map(|(dash, gap)| (transform.length(dash), transform.length(gap)))
            }),
        exact_dot_spacing_um: style
            .exact_dot_spacing
            .map(|spacing| transform.length(spacing)),
    }
}

/// The line the `index`th series of a page without colour is drawn in, and
/// the on and off lengths of its dash in line widths where the pattern alone
/// does not say: eight lines a reader tells apart at a glance, so eight
/// traces never share one.
pub(in crate::render) fn series_line(index: u16) -> (StrokePattern, Option<(f64, f64)>) {
    match index % 8 {
        0 => (StrokePattern::Solid, None),
        1 => (StrokePattern::Dashed, None),
        2 => (StrokePattern::Dotted, None),
        3 => (StrokePattern::DashDot, None),
        4 => (StrokePattern::Dashed, Some((14.0, 4.0))),
        5 => (StrokePattern::Dashed, Some((2.5, 2.5))),
        6 => (StrokePattern::Dotted, Some((1.0, 6.0))),
        _ => (StrokePattern::Dashed, Some((10.0, 8.0))),
    }
}

pub(super) fn base_semantic_color(color: SemanticColor) -> Rgb8 {
    match color {
        SemanticColor::Foreground => Rgb8::new(25, 32, 38),
        SemanticColor::Secondary => Rgb8::new(91, 102, 112),
        SemanticColor::Grid => Rgb8::new(181, 188, 194),
        SemanticColor::Accent => Rgb8::new(196, 139, 0),
        SemanticColor::Warning => Rgb8::new(190, 67, 54),
        SemanticColor::Success => Rgb8::new(0, 125, 82),
        SemanticColor::Trace(index) => {
            let inks = crate::sources::TRACE_PRINT_INKS;
            let [red, green, blue] = inks[usize::from(index) % inks.len()];
            Rgb8::new(red, green, blue)
        }
        SemanticColor::Exact(value) | SemanticColor::Faded(value) => value,
    }
}

/// The ground of a page printed on the workspace's background: the canvas's own in the dark
/// theme, whichever theme is on.
const WORKSPACE_GROUND: Rgb8 = Rgb8::new(7, 12, 16);

/// What the canvas draws in the dark theme where a white page takes the ink beside it.
const WORKSPACE_INKS: [(Rgb8, Rgb8); 13] = {
    use crate::render::compiler::{plot_grid, schematic_marks, schematic_text};
    let text = Rgb8::new(215, 219, 222);
    let dim = Rgb8::new(147, 153, 158);
    [
        (schematic_marks::WIRE_INK, Rgb8::new(74, 110, 110)),
        (schematic_marks::SYMBOL_INK, Rgb8::new(203, 210, 215)),
        (schematic_text::NAME_INK, text),
        (schematic_text::VALUE_INK, dim),
        (schematic_text::NET_INK, Rgb8::new(220, 177, 85)),
        (schematic_text::SOLVED_INK, Rgb8::new(124, 184, 232)),
        (plot_grid::CAPTION_INK, Rgb8::new(136, 143, 148)),
        // The second grid is its trace hue at a third of its strength here too.
        (plot_grid::SECOND_GRID_INK, Rgb8::new(59, 78, 26)),
        // The black of the drawing's form and of what is placed on a plot, and the grey a layer
        // takes that has no ink of its own.
        (Rgb8::new(0, 0, 0), text),
        (Rgb8::new(102, 102, 102), dim),
        (Rgb8::new(196, 139, 0), Rgb8::new(242, 184, 36)),
        (Rgb8::new(190, 67, 54), Rgb8::new(239, 128, 111)),
        (Rgb8::new(0, 125, 82), Rgb8::new(101, 214, 138)),
    ]
};

/// The sheet's seven trace colours on a dark ground, in the order of
/// [`crate::sources::TRACE_PRINT_INKS`].
const WORKSPACE_TRACE_INKS: [[u8; 3]; 7] = [
    [118, 173, 255],
    [255, 47, 0],
    [150, 96, 255],
    [20, 235, 252],
    [181, 98, 178],
    [171, 218, 46],
    [255, 128, 173],
];

/// `ink` on the workspace's background. A colour that is none of the page's own is one the
/// reader gave the object, and stays.
fn workspace_ink(ink: Rgb8) -> Rgb8 {
    let own = WORKSPACE_INKS.iter().find(|(printed, _)| *printed == ink);
    own.map(|(_, canvas)| *canvas)
        .or_else(|| {
            let printed = [ink.red, ink.green, ink.blue];
            let slot = crate::sources::TRACE_PRINT_INKS
                .iter()
                .position(|trace| *trace == printed)?;
            let [red, green, blue] = WORKSPACE_TRACE_INKS[slot];
            Some(Rgb8::new(red, green, blue))
        })
        .unwrap_or(ink)
}

pub(super) fn resolve_color(plan: &HardcopyPlan, color: SemanticColor) -> Rgb8 {
    if let SemanticColor::Faded(ink) = color {
        return laid_over_page(plan, resolve_color(plan, SemanticColor::Exact(ink)), 0.5);
    }
    let workspace = plan.setup().render().background() == BackgroundMode::WorkspaceBackground;
    let source = if workspace {
        match color {
            SemanticColor::Foreground => Rgb8::new(224, 230, 234),
            SemanticColor::Secondary => Rgb8::new(166, 176, 184),
            SemanticColor::Grid => Rgb8::new(66, 78, 86),
            _ => workspace_ink(base_semantic_color(color)),
        }
    } else {
        base_semantic_color(color)
    };
    match plan.setup().render().color_mapping() {
        ColorMapping::ScreenColors => source,
        // Ink is held back from a white page's brightness, which a dark page has none of.
        ColorMapping::PrintSafeEngineeringPalette if workspace => source,
        ColorMapping::PrintSafeEngineeringPalette => print_safe(source),
        ColorMapping::GrayscaleWithDashMarkerRedundancy => {
            let luminance = ((u32::from(source.red) * 54
                + u32::from(source.green) * 183
                + u32::from(source.blue) * 19)
                / 256) as u8;
            Rgb8::new(luminance, luminance, luminance)
        }
        ColorMapping::Monochrome if workspace => Rgb8::new(255, 255, 255),
        ColorMapping::Monochrome => Rgb8::new(0, 0, 0),
    }
}

/// A tint of `color` as the page prints it: the ink the palette gives the
/// colour, laid over the page's background at the share of ink a shaded
/// symbol body takes on the canvas. A transparent page tints over white.
pub(super) fn resolve_tint(plan: &HardcopyPlan, color: SemanticColor) -> Rgb8 {
    let share = f64::from(rspice_design::schematic::drawing_metrics::SYMBOL_BACKGROUND_TINT);
    laid_over_page(plan, resolve_color(plan, color), share)
}

/// `share` of `ink` over the page's background; a transparent page's is
/// taken as white.
fn laid_over_page(plan: &HardcopyPlan, ink: Rgb8, share: f64) -> Rgb8 {
    let paper = background_color(plan).unwrap_or(Rgb8::new(255, 255, 255));
    let over = |paper: u8, ink: u8| {
        (f64::from(paper) + (f64::from(ink) - f64::from(paper)) * share).round() as u8
    };
    Rgb8::new(
        over(paper.red, ink.red),
        over(paper.green, ink.green),
        over(paper.blue, ink.blue),
    )
}

pub(super) fn print_safe(color: Rgb8) -> Rgb8 {
    // Constrain saturated screen colors to a reproducible, contrast-safe sRGB
    // print palette. Exact black stays black; near-white ink is darkened.
    if color == Rgb8::new(0, 0, 0) {
        return color;
    }
    let clamp = |value: u8| value.clamp(18, 220);
    let mut resolved = Rgb8::new(clamp(color.red), clamp(color.green), clamp(color.blue));
    let luminance = (u32::from(resolved.red) * 54
        + u32::from(resolved.green) * 183
        + u32::from(resolved.blue) * 19)
        / 256;
    if luminance > 196 {
        resolved.red = resolved.red.saturating_sub(42);
        resolved.green = resolved.green.saturating_sub(42);
        resolved.blue = resolved.blue.saturating_sub(42);
    }
    resolved
}

pub(super) fn background_color(plan: &HardcopyPlan) -> Option<Rgb8> {
    match plan.setup().render().background() {
        BackgroundMode::White => Some(Rgb8::new(255, 255, 255)),
        BackgroundMode::WorkspaceBackground => Some(WORKSPACE_GROUND),
        BackgroundMode::Transparent => None,
    }
}

pub(super) fn svg_color(color: Rgb8) -> String {
    format!("#{:02x}{:02x}{:02x}", color.red, color.green, color.blue)
}
