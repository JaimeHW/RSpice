//! Read-only check markers, and where a finding's objects are drawn, on
//! whichever sheet.

mod drawn_objects;
pub use drawn_objects::DrawnObjects;

use self::drawn_objects::Objects;
use super::{design_view::DesignView, viewport::Viewport};
use egui::{Painter, Pos2, Shape, Stroke, pos2, vec2};
use rspice_design::drc::{DrcLocation, DrcSeverity, DrcViolation};
use rspice_design_model::Point;
use rspice_design_model::design_management::{SheetCatalog, SheetId};
use rspice_ui_kit::palette::Palette;
use rspice_ui_kit::panels::elide_chars;
use rspice_ui_kit::theme::{self, FontWeight};
use rspice_ui_kit::tokens::Tokens;
use std::collections::HashMap;

/// Marker half-extent in screen px (badges do not scale with zoom — they
/// are annotations, not geometry).
const HALF: f32 = 7.0;

/// The same of the mark of a pin that is not wired yet.
const OPEN_HALF: f32 = 3.5;

/// Badges to draw and the findings they stand for.
#[derive(Debug, Clone, Copy)]
pub struct Marks<'a> {
    pub findings: &'a [DrcViolation],
    pub badges: &'a [BadgeGroup],
    /// Each is a pin nothing is wired to yet, which is no finding: it has a
    /// small open square and no severity.
    pub open_pins: bool,
}

/// Draw `marks`, and, with `card`, the hover card for the closest hovered
/// one. Says whether the pointer is on one. The app supplies only check
/// results current for this design view, and holds the badges while the
/// results and the drawing stand.
///
/// Every finding at one place shares one badge, in the colour of the worst
/// of them, and its hover card lists them all, worst first, as Altium lists
/// the violations stacked on an object: badges drawn one per finding stacked
/// into one triangle whose colour was whichever rule ran last, and the card
/// reached only that one.
pub fn draw_violation_markers(
    painter: &Painter,
    viewport: &Viewport,
    view: &DesignView<'_>,
    marks: &[Marks<'_>],
    canvas_hover: Option<(f64, f64)>,
    card: bool,
) -> bool {
    let palette = Tokens::get(painter.ctx()).color;
    let cursor = cursor_screen_pos(view, viewport, canvas_hover);
    let mut hovered: Option<(f32, Pos2, &Marks<'_>, &BadgeGroup)> = None;

    for (marks, group) in marks
        .iter()
        .flat_map(|marks| marks.badges.iter().map(move |group| (marks, group)))
    {
        let pos = viewport.schematic_to_screen(group.at);
        if !viewport.bounds.expand(HALF * 2.0).contains(pos) {
            continue;
        }

        if marks.open_pins {
            let square = egui::Rect::from_center_size(pos, vec2(OPEN_HALF, OPEN_HALF) * 2.0);
            let stroke = Stroke::new(1.25, palette.warn);
            painter.rect(
                square,
                0.0,
                palette.canvas_bg,
                stroke,
                egui::StrokeKind::Middle,
            );
        } else {
            let color = severity_color(group.worst, &palette);
            draw_badge(painter, pos, color, palette.canvas_bg);
        }

        if let Some(cursor) = cursor {
            let distance = cursor.distance(pos);
            if distance <= HALF + 4.0 && hovered.is_none_or(|(closest, ..)| distance < closest) {
                hovered = Some((distance, pos, marks, group));
            }
        }
    }

    if card && let Some((_, pos, marks, group)) = hovered {
        let findings = group
            .findings
            .iter()
            .filter_map(|place| marks.findings.get(*place))
            .collect::<Vec<_>>();
        draw_hover_card(painter, viewport, pos, &findings, marks.open_pins, &palette);
    }
    hovered.is_some()
}

/// One badge and the findings it stands for: every finding anchored at `at`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadgeGroup {
    pub at: Point,
    /// The severity the badge is coloured by.
    pub worst: DrcSeverity,
    /// The places of its findings in the list it was made from: worst first,
    /// and in the order the check reported them within a severity.
    pub findings: Vec<usize>,
}

/// The badges `violations` draw in `view`: one per place a finding is
/// anchored, in the order the check first reported a finding there. The
/// drawing is walked once, whatever the number of findings.
#[must_use]
pub fn badge_groups(view: &DesignView<'_>, violations: &[DrcViolation]) -> Vec<BadgeGroup> {
    if violations.is_empty() {
        return Vec::new();
    }
    let drawn = DrawnObjects::new(view.document, view.sheet_catalog);
    let mut groups: Vec<BadgeGroup> = Vec::new();
    let mut at_point = HashMap::<Point, usize>::new();
    for (place, violation) in violations.iter().enumerate() {
        let placed = place_among(view, &drawn, &violation.location);
        let Some(placed) = placed.filter(|placed| placed.is_in_view(view)) else {
            continue;
        };
        let group = *at_point.entry(placed.point).or_insert_with(|| {
            groups.push(BadgeGroup {
                at: placed.point,
                worst: DrcSeverity::Info,
                findings: Vec::new(),
            });
            groups.len() - 1
        });
        groups[group].findings.push(place);
    }
    for group in &mut groups {
        // Stable, so findings of one severity keep the check's order.
        group
            .findings
            .sort_by_key(|place| std::cmp::Reverse(violations[*place].severity));
        if let Some(worst) = group.findings.first() {
            group.worst = violations[*worst].severity;
        }
    }
    groups
}

/// Ring radius of a related-object mark in screen px, clear of the badge the
/// object may carry for a finding of its own.
const RING: f32 = HALF + 4.0;

/// Mark the other objects the current finding involves, at `points` on the
/// sheet in view: a hollow ring in the finding's severity colour, secondary
/// to the filled badge the finding itself is marked with.
pub fn draw_related_marks(
    painter: &Painter,
    viewport: &Viewport,
    points: &[Point],
    severity: DrcSeverity,
) {
    let palette = Tokens::get(painter.ctx()).color;
    let stroke = Stroke::new(1.5, severity_color(severity, &palette));
    for world in points {
        let pos = viewport.schematic_to_screen(*world);
        if viewport.bounds.expand(RING * 2.0).contains(pos) {
            painter.circle_stroke(pos, RING, stroke);
        }
    }
}

fn severity_color(
    severity: DrcSeverity,
    palette: &rspice_ui_kit::palette::Palette,
) -> egui::Color32 {
    match severity {
        DrcSeverity::Critical | DrcSeverity::Error => palette.err,
        DrcSeverity::Warning => palette.warn,
        // No finding is Off: the checker publishes none of an Off rule's.
        DrcSeverity::Off | DrcSeverity::Info => palette.text_dim,
    }
}

/// Where a location is drawn: the point, and the sheet it is drawn on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub point: Point,
    /// The sheet the object is drawn on. `None` where the drawing has no
    /// sheets or no sheet claims the object, which draws it on the sheet in
    /// view.
    pub sheet: Option<SheetId>,
}

impl Placement {
    /// Whether the sheet in view draws it.
    pub fn is_in_view(&self, view: &DesignView<'_>) -> bool {
        self.sheet.is_none_or(|sheet| {
            view.sheet_catalog
                .and_then(SheetCatalog::active_sheet_id)
                .is_none_or(|active| active == sheet)
        })
    }
}

/// Resolve a violation to a schematic-space anchor on the sheet in view, when
/// it has one there.
pub fn anchor(view: &DesignView<'_>, location: &DrcLocation) -> Option<Point> {
    placement(view, location)
        .filter(|placed| placed.is_in_view(view))
        .map(|placed| placed.point)
}

/// Resolve a location to where it is drawn, on whichever sheet that is.
///
/// What follows a finding to an object on another sheet brings that sheet
/// forward first; what marks the canvas keeps to the sheet in view, through
/// [`anchor`]. One resolver serves both, so the two cannot disagree about
/// where an object is.
///
/// `Node`, `Global` and findings inside an instantiated cellview have no single
/// spot in this drawing — they live in the console summary and the ERC pill
/// only.
pub fn placement(view: &DesignView<'_>, location: &DrcLocation) -> Option<Placement> {
    place_among(view, &view.document, location)
}

/// [`placement`] of an object found among `objects`.
fn place_among<'a>(
    view: &DesignView<'a>,
    objects: &impl Objects<'a>,
    location: &DrcLocation,
) -> Option<Placement> {
    let on_sheet_of = |id: u64, point: Point| Placement {
        point,
        sheet: view
            .sheet_catalog
            .and_then(|sheets| sheets.sheet_for_object(id)),
    };
    match location {
        DrcLocation::Point { x, y } => {
            projected_point(view.sheet_catalog, Point::new(*x as i32, *y as i32))
        }
        DrcLocation::Component { id, .. } => objects
            .part(*id)
            .map(|component| on_sheet_of(component.id, component.pos)),
        DrcLocation::Wire { id } => objects.wire(*id).and_then(|wire| {
            let first = wire.points.first()?;
            let second = wire.points.get(1).unwrap_or(first);
            let middle = Point::new(
                ((i64::from(first.x) + i64::from(second.x)) / 2) as i32,
                ((i64::from(first.y) + i64::from(second.y)) / 2) as i32,
            );
            Some(on_sheet_of(wire.id, middle))
        }),
        DrcLocation::Bus { id } => objects
            .bus(*id)
            .and_then(|bus| Some(on_sheet_of(bus.id, *bus.points.first()?))),
        DrcLocation::BusTap { id } => objects
            .tap(*id)
            .map(|tap| on_sheet_of(tap.id, tap.connection_point)),
        // A label is named, not numbered, and a name may be drawn on several
        // sheets: the one on the sheet in view is the one meant there. A
        // supply symbol of the name is a net of its own, so it comes last.
        DrcLocation::NetLabel { name } => {
            let named = objects.labels(name).into_iter();
            let named = named.filter(|label| label.name == *name);
            let label = named.min_by_key(|label| {
                let is_supply = label.kind.supply_glyph().is_some();
                (is_supply, !view.object_is_visible(label.id))
            })?;
            Some(on_sheet_of(label.id, label.pos))
        }
        // The checks locate a terminal in the projected document, which lays
        // each sheet a stride further along; the canvas draws the sheet where
        // it is authored, so the projection's offset comes back off.
        DrcLocation::Terminal {
            component_id,
            point,
            ..
        } => objects.part(*component_id).map(|_| {
            on_sheet_of(
                *component_id,
                live_terminal_point(view.sheet_catalog, *component_id, *point),
            )
        }),
        // A finding inside an instantiated cellview has no coordinate in this
        // one. Placing it on the instance symbol would point the author at a
        // drawing that does not contain the defect.
        DrcLocation::InsideInstance { .. }
        | DrcLocation::Node { .. }
        | DrcLocation::Global
        | DrcLocation::CellView { .. }
        | DrcLocation::SymbolPin { .. } => None,
    }
}

/// Where a terminal the checks located on the projected document is drawn.
///
/// A drawing with no sheets is its own projection, and so is the first sheet
/// of one; every later sheet is offset, by its component's sheet.
pub fn live_terminal_point(
    sheets: Option<&rspice_design_model::design_management::SheetCatalog>,
    component_id: u64,
    projected: Point,
) -> Point {
    let Some(sheets) = sheets else {
        return projected;
    };
    let offset = rspice_design::schematic::owned::projected_sheet_offset(sheets, component_id);
    Point::new(
        projected.x.saturating_sub(offset.x),
        projected.y.saturating_sub(offset.y),
    )
}

/// Where a point the checks located on the projected document is drawn, and
/// on which sheet.
///
/// A bare point names no object to ask for its sheet, so the sheet is the one
/// the projection laid the coordinate on. A drawing with no sheets is its own
/// projection.
fn projected_point(sheets: Option<&SheetCatalog>, projected: Point) -> Option<Placement> {
    let Some(sheets) = sheets.filter(|sheets| !sheets.sheets().is_empty()) else {
        return Some(Placement {
            point: projected,
            sheet: None,
        });
    };
    let (sheet, point) = rspice_design::schematic::owned::projected_point_sheet(sheets, projected)?;
    Some(Placement {
        point,
        sheet: Some(sheet),
    })
}

/// The cursor in screen space, derived from the grid-unit hover the canvas
/// reports each frame.
fn cursor_screen_pos(
    view: &DesignView<'_>,
    viewport: &Viewport,
    canvas_hover: Option<(f64, f64)>,
) -> Option<Pos2> {
    let (gx, gy) = canvas_hover?;
    let grid = view.document.grid_size.max(1) as f32;
    Some(pos2(
        viewport.bounds.min.x + viewport.offset.x + (gx as f32) * grid * viewport.zoom,
        viewport.bounds.min.y + viewport.offset.y + (gy as f32) * grid * viewport.zoom,
    ))
}

/// A warning triangle with an exclamation tick, glyph in the canvas color
/// for contrast against the severity fill.
fn draw_badge(painter: &Painter, center: Pos2, fill: egui::Color32, ink: egui::Color32) {
    let points = vec![
        center + vec2(0.0, -HALF),
        center + vec2(HALF, HALF * 0.78),
        center + vec2(-HALF, HALF * 0.78),
    ];
    painter.add(Shape::convex_polygon(points, fill, Stroke::new(1.0, ink)));
    painter.line_segment(
        [center + vec2(0.0, -3.0), center + vec2(0.0, 1.0)],
        Stroke::new(1.5, ink),
    );
    painter.circle_filled(center + vec2(0.0, 3.4), 0.9, ink);
}

/// The hover card: for each finding at the badge, its severity and type, the
/// message, and the suggested fix, in an elevated box clamped to the canvas.
/// A pin that is not wired yet, one of `open_pins`, is only named.
fn draw_hover_card(
    painter: &Painter,
    viewport: &Viewport,
    marker: Pos2,
    findings: &[&DrcViolation],
    open_pins: bool,
    palette: &Palette,
) {
    let (pad_x, pad_y, line_gap, finding_gap) = (9.0, 7.0, 4.0, 8.0);
    let mut lines = Vec::with_capacity(findings.len() * 3);
    for violation in findings {
        if open_pins {
            lines.push((
                painter.layout_no_wrap(
                    elide_chars(&violation.message, 78),
                    theme::sans(11.0, FontWeight::Regular),
                    palette.text,
                ),
                line_gap,
            ));
            continue;
        }
        let title = format!(
            "{} · {}",
            violation.severity.display_name(),
            violation.violation_type.description()
        );
        let fix = format!("Fix: {}", violation.violation_type.suggested_fix());
        lines.push((
            painter.layout_no_wrap(
                title,
                theme::mono(11.0, FontWeight::Medium),
                severity_color(violation.severity, palette),
            ),
            line_gap,
        ));
        lines.push((
            painter.layout_no_wrap(
                elide_chars(&violation.message, 78),
                theme::sans(11.0, FontWeight::Regular),
                palette.text,
            ),
            line_gap,
        ));
        lines.push((
            painter.layout_no_wrap(
                elide_chars(&fix, 78),
                theme::sans(11.0, FontWeight::Regular),
                palette.text_faint,
            ),
            finding_gap,
        ));
    }
    let width = lines
        .iter()
        .map(|(galley, _)| galley.size().x)
        .fold(0.0, f32::max)
        + pad_x * 2.0;
    let gaps: f32 =
        lines.iter().map(|(_, gap)| *gap).sum::<f32>() - lines.last().map_or(0.0, |(_, gap)| *gap);
    let height = lines.iter().map(|(galley, _)| galley.size().y).sum::<f32>() + gaps + pad_y * 2.0;

    let mut origin = marker + vec2(12.0, -height - 6.0);
    let bounds = viewport.bounds;
    if origin.x + width > bounds.right() - 4.0 {
        origin.x = marker.x - width - 12.0;
    }
    origin.y = origin.y.clamp(
        bounds.top() + 4.0,
        (bounds.bottom() - height - 4.0).max(bounds.top() + 4.0),
    );

    let rect = egui::Rect::from_min_size(origin, vec2(width, height));
    painter.rect(
        rect,
        3.0,
        palette.bg_elevated,
        Stroke::new(1.0, palette.border_strong),
        egui::StrokeKind::Inside,
    );

    let mut y = origin.y + pad_y;
    for (galley, gap) in lines {
        let galley_height = galley.size().y;
        painter.galley(pos2(origin.x + pad_x, y), galley, palette.text);
        y += galley_height + gap;
    }
}

#[cfg(test)]
mod tests;
