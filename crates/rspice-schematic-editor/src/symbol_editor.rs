//! Symbol canvas geometry, viewport and painting over explicit editor inputs.

pub mod arrange;
pub mod commands;
pub mod context_menu;
pub mod handles;
pub mod inspector;
pub mod interaction;
pub mod pin_fields;
pub mod placement;
pub mod session;
pub mod surface;

use std::borrow::Cow;

use crate::symbols::PinLeads;
use crate::view::canvas_resize::{Resize, canvas_resized, note_fit};
use crate::view::grid::GridStyle;
use crate::view::lod::{self, Emphasis, StrokeRole};
use crate::view::navigation::{
    CanvasNavigation, SCHEMATIC_ZOOM_MIN, ZoomRequest, apply_zoom_request, command_zoom_pivot,
    frame_world_rect, handle_viewport_navigation,
};
use crate::view::resolved_symbol_render::{
    InstanceAttribute, Lettering, body_paint_order, draw_resolved_symbol, draw_symbol_pin,
    draw_symbol_shape, instance_attribute_lettering, instance_parameter_value,
    parameter_label_lettering, pin_name_ink, pin_name_lettering, text_hang,
};
use crate::view::symbol_style::inside_outline;
use egui::{Align2, Color32, Pos2, Rect, Shape, Stroke, Ui, Vec2, pos2, vec2};
use placement::SymbolPlacement;
use rspice_design::{
    resolved_symbol::ResolvedCellSymbol,
    schematic::{
        component::{Component, LibraryCellInstance},
        component_display::SchematicParameterLabelVisibility,
        component_type::ComponentType,
    },
    symbol::{
        SYMBOL_PIN_LENGTH, SYMBOL_TERMINAL_GRID, SymbolAttribute, SymbolAttributeKind, SymbolCurve,
        SymbolDocument, SymbolEditorMetadata, SymbolFill, SymbolPin, SymbolShape, SymbolTextAlign,
        SymbolTextRotation, rectangle_corners, symbol_label_sample,
    },
};
use rspice_design_model::{
    Point,
    cell_view::CellViewRef,
    port::{PortDirection, PortSpec},
    symbol_pin::SymbolPinStyle,
};
use rspice_ui_kit::{
    theme::{self, FontWeight},
    tokens::Tokens,
};
use session::{SymbolEditorSession, SymbolGridSpacing, SymbolTool};

const PIN_HIT_RADIUS: f32 = 10.0;
const PREVIEW_FIT_PADDING: f32 = 10.0;

/// The map between symbol coordinates and the screen.
///
/// `placement` takes a symbol point to the plane `zoom` and `pan` frame. In
/// the symbol's own view it is the identity; edited in place, it is the
/// instance's transform and the plane is the parent sheet, so the symbol is
/// drawn where the instance stands and the pointer is read back in symbol
/// coordinates.
#[derive(Debug, Clone, Copy)]
pub struct SymbolViewport {
    pub rect: Rect,
    pub zoom: f32,
    pub pan: Vec2,
    pub placement: SymbolPlacement,
    /// What presses the canvas, which decides how far from an object a
    /// press still takes it.
    pub pointer: SymbolPointer,
}

/// What presses the symbol canvas: a mouse, which is precise, or a finger,
/// which is not.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SymbolPointer {
    #[default]
    Mouse,
    Finger,
}

impl SymbolPointer {
    /// The pointer driving the canvas this frame, by the schematic canvas's
    /// own reading of touch input.
    pub fn of(ctx: &egui::Context) -> Self {
        if crate::view::pointer_target::canvas_touch_mode(ctx) {
            Self::Finger
        } else {
            Self::Mouse
        }
    }

    /// How much further than a mouse a press reaches for what is under it,
    /// in points: as much further as a finger reaches for a wire on a
    /// schematic.
    fn extra_reach(self) -> f32 {
        use crate::view::pointer_target::{MOUSE_PICK_SLOP, TOUCH_PICK_SLOP};
        match self {
            Self::Mouse => 0.0,
            Self::Finger => TOUCH_PICK_SLOP - MOUSE_PICK_SLOP,
        }
    }
}

impl SymbolViewport {
    /// The symbol's own view, framed by `zoom` and `pan`.
    pub fn new(rect: Rect, zoom: f32, pan: Vec2) -> Self {
        Self {
            rect,
            zoom,
            pan,
            placement: SymbolPlacement::default(),
            pointer: SymbolPointer::Mouse,
        }
    }

    /// The symbol as `placement` puts it on the sheet `viewport` frames.
    pub fn on_sheet(
        viewport: &crate::view::viewport::Viewport,
        placement: SymbolPlacement,
    ) -> Self {
        let rect = viewport.bounds;
        Self {
            rect,
            zoom: viewport.zoom,
            pan: rect.min + viewport.offset.to_vec2() - rect.center(),
            placement,
            pointer: SymbolPointer::Mouse,
        }
    }

    /// This view, pressed by `pointer`.
    pub fn pressed_by(self, pointer: SymbolPointer) -> Self {
        Self { pointer, ..self }
    }

    /// How far outside its ink an object a mouse takes within `mouse`
    /// points is still taken by this view's pointer.
    fn reach(self, mouse: f32) -> f32 {
        mouse + self.pointer.extra_reach()
    }

    pub fn world_to_screen(self, point: Point) -> Pos2 {
        let (x, y) = self.placement.place_f(point);
        self.rect.center() + self.pan + vec2(x * self.zoom, y * self.zoom)
    }

    /// Where a symbol point between grid units lands on screen.
    pub fn world_to_screen_f(self, [x, y]: [f64; 2]) -> Pos2 {
        let (x, y) = self.placement.place_xy(x as f32, y as f32);
        self.rect.center() + self.pan + vec2(x * self.zoom, y * self.zoom)
    }

    pub fn screen_to_world(self, pos: Pos2) -> Point {
        let rel = pos - self.rect.center() - self.pan;
        let (x, y) = self
            .placement
            .unplace_f(rel.x / self.zoom, rel.y / self.zoom);
        Point::new(x.round() as i32, y.round() as i32)
    }
}

/// This frame's view of the symbol after the canvas's own navigation: the
/// schematic canvas's wheel, pinch and pan, its zoom range, its zoom box and
/// the zoom commands' requests, so a symbol navigates as a schematic does.
pub fn update_viewport(
    ui: &mut Ui,
    session: &mut SymbolEditorSession,
    rect: Rect,
    document: &SymbolDocument,
    response: &egui::Response,
    navigation: CanvasNavigation,
) -> SymbolViewport {
    // The session keeps its pan from the canvas's middle; the shared code
    // reads it from the top-left corner.
    let half = (
        f64::from(rect.width()) * 0.5,
        f64::from(rect.height()) * 0.5,
    );
    let mut zoom = f64::from(session.zoom);
    let mut pan = (
        half.0 + f64::from(session.pan.0),
        half.1 + f64::from(session.pan.1),
    );
    // The session's pan is from the canvas's middle, so a canvas that changes
    // size keeps the middle of its view by itself. A view still as its last
    // fit left it is fitted again, as every drawing editor's is.
    let resize_id = response.id.with("canvas-resize");
    let camera = |zoom: f64, pan: (f64, f64)| (zoom, (pan.0 - half.0, pan.1 - half.1));
    let resized = canvas_resized::<()>(ui.ctx(), resize_id, rect.size(), camera(zoom, pan));
    if std::mem::take(&mut session.needs_fit) || resized == Some(Resize::FitAgain(())) {
        (zoom, pan) = fit_document(rect, document);
        note_fit(ui.ctx(), resize_id, (), camera(zoom, pan));
    }
    match session.zoom_request.take() {
        Some(ZoomRequest::Frame(bounds)) => frame_world_rect(&mut zoom, &mut pan, rect, bounds),
        Some(request) => apply_zoom_request(
            &mut zoom,
            &mut pan,
            (half.0 * 2.0, half.1 * 2.0),
            command_zoom_pivot(ui, rect),
            request,
            SCHEMATIC_ZOOM_MIN,
        ),
        None => {}
    }
    handle_viewport_navigation(
        ui,
        response,
        rect,
        &mut zoom,
        &mut pan,
        SCHEMATIC_ZOOM_MIN,
        navigation,
    );
    if session.zoom_box.armed {
        let to_world = |pos: Pos2| {
            (
                (f64::from(pos.x) - f64::from(rect.min.x) - pan.0) / zoom,
                (f64::from(pos.y) - f64::from(rect.min.y) - pan.1) / zoom,
            )
        };
        if let Some(request) = session.zoom_box.drive(ui, response, zoom, to_world) {
            session.zoom_request = Some(request);
        }
    }
    session.zoom = zoom as f32;
    session.pan = ((pan.0 - half.0) as f32, (pan.1 - half.1) as f32);
    let time = ui.input(|input| input.time);
    session
        .view_history
        .observe((session.zoom, session.pan), time);
    SymbolViewport::new(rect, session.zoom, vec2(session.pan.0, session.pan.1))
}

/// The most Fit enlarges a symbol: its text three times the size a sheet at
/// 100% letters it. A small symbol fitted to the whole canvas had its
/// lettering a hundred points tall and gave no sense of its size on a sheet.
const SYMBOL_FIT_ZOOM_MAX: f64 = 3.0;

/// The zoom and the pan from the canvas's top-left corner that frame
/// `document` in `rect`: the whole drawing in view, centred, enlarged no
/// further than [`SYMBOL_FIT_ZOOM_MAX`].
fn fit_document(rect: Rect, document: &SymbolDocument) -> (f64, (f64, f64)) {
    let (min, max) = document_bounds(document);
    let (min, max) = (
        (f64::from(min.x), f64::from(min.y)),
        (f64::from(max.x), f64::from(max.y)),
    );
    let (mut zoom, mut pan) = (1.0, (0.0, 0.0));
    frame_world_rect(&mut zoom, &mut pan, rect, (min.0, min.1, max.0, max.1));
    if zoom > SYMBOL_FIT_ZOOM_MAX {
        zoom = SYMBOL_FIT_ZOOM_MAX;
        pan = (
            f64::from(rect.width()) * 0.5 - (min.0 + max.0) * 0.5 * zoom,
            f64::from(rect.height()) * 0.5 - (min.1 + max.1) * 0.5 * zoom,
        );
    }
    (zoom, pan)
}

/// Outline the zoom box being dragged over the symbol's own view.
pub fn paint_zoom_box(ui: &Ui, session: &SymbolEditorSession, viewport: SymbolViewport) {
    let Some((min_x, min_y, max_x, max_y)) = session.zoom_box.world_rect() else {
        return;
    };
    let to_screen = |x: f64, y: f64| {
        viewport.rect.center() + viewport.pan + vec2(x as f32, y as f32) * viewport.zoom
    };
    ui.painter().rect_stroke(
        Rect::from_min_max(to_screen(min_x, min_y), to_screen(max_x, max_y)),
        0.0,
        Stroke::new(1.0, Tokens::get(ui.ctx()).color.accent),
        egui::StrokeKind::Inside,
    );
}

/// The symbol on a bare canvas, over the grid in `grid`'s style: the
/// schematic's, so the two canvases show one grid.
pub fn draw_canvas(
    ui: &mut Ui,
    viewport: SymbolViewport,
    document: &SymbolDocument,
    editor: &SymbolEditorMetadata,
    ports: &[PortSpec],
    session: &SymbolEditorSession,
    grid: GridStyle,
) {
    let t = Tokens::get(ui.ctx());
    let painter = ui.painter_at(viewport.rect);
    painter.rect_filled(viewport.rect, 0.0, t.color.canvas_bg);
    draw_in_place(&painter, viewport, document, editor, ports, session, grid);
}

/// Every editable layer of the symbol — grid, artwork, pins, labels, the
/// origin and the band — through `viewport`, over whatever `painter` already
/// holds. The symbol's own view lays it on a bare canvas; editing in place
/// lays it over the parent sheet that places it.
pub fn draw_in_place(
    painter: &egui::Painter,
    viewport: SymbolViewport,
    document: &SymbolDocument,
    editor: &SymbolEditorMetadata,
    ports: &[PortSpec],
    session: &SymbolEditorSession,
    grid: GridStyle,
) {
    let t = Tokens::get(painter.ctx());
    if grid.visible() {
        draw_grid(
            painter,
            viewport,
            t.color.canvas_grid,
            session.grid_spacing,
            grid,
        );
    }
    let drawn = DrawnSymbol::new(painter, viewport, document, editor, ports, session);
    let selection = session.effective_selection();
    draw_body(
        painter,
        &drawn,
        &selection.shapes,
        [t.color.symbol, t.color.canvas_select, t.color.canvas_bg],
    );
    draw_pins(painter, viewport, &drawn, ports, session, &t);
    draw_attributes(painter, &drawn, editor, session, &t);
    draw_parameter_labels(painter, &drawn, &selection.shapes, &t);
    draw_origin(painter, viewport, document, &t);
    draw_pin_tool_pin(painter, viewport, &drawn, session, &t);
    draw_handles(painter, viewport, document, session, &t);
    draw_marquee(painter, viewport, session, &t);
    draw_draft(painter, viewport, session, &t);
}

/// An edge's middle offers a new point there; it is drawn smaller than the
/// points the shape has.
const EDGE_HANDLE_RADIUS: f32 = 2.0;

/// The handles of the shape selected on its own, as the schematic's wire grips are
/// drawn: a fixed ring the same at every zoom, filled under the pointer and
/// on the point Delete would take out. A handle Stretch holds draws the
/// shape it would leave in the draft tone.
fn draw_handles(
    painter: &egui::Painter,
    viewport: SymbolViewport,
    document: &SymbolDocument,
    session: &SymbolEditorSession,
    t: &Tokens,
) {
    let colour = t.color.canvas_select;
    let hair = Stroke::new(1.0 / painter.pixels_per_point(), colour);
    for index in session.handle_shape().into_iter() {
        let Some(shape) = document.body.get(index) else {
            continue;
        };
        for (handle, at) in handles::shape_handles(shape) {
            let here = handles::SymbolHandleRef {
                shape: index,
                handle,
            };
            let centre = viewport.world_to_screen_f(at);
            let marked = session.hover_handle == Some(here)
                || session.stretch == Some(here)
                || matches!(handle, handles::SymbolHandle::Vertex(vertex)
                    if session.selected_vertex == Some((index, vertex)));
            let (radius, stroke) = match handle {
                handles::SymbolHandle::EdgeMiddle(_) => (
                    EDGE_HANDLE_RADIUS,
                    Stroke::new(hair.width, colour.gamma_multiply(DRAFT_HINT)),
                ),
                _ => (crate::view::scene::VERTEX_HANDLE_RADIUS, hair),
            };
            if marked {
                painter.circle_filled(centre, radius, colour);
            } else {
                painter.circle_filled(centre, radius, t.color.canvas_bg);
                painter.circle_stroke(centre, radius, stroke);
            }
        }
    }
    let (Some(stretch), Some(pointer)) = (session.stretch, session.pointer) else {
        return;
    };
    let Some((stretched, _)) = interaction::stretched_shape(document, stretch, pointer) else {
        return;
    };
    let stroke = Stroke::new(
        DRAFT_STROKE,
        colour.gamma_multiply(DRAFT_ALPHA * DRAFT_HINT),
    );
    draw_shape_outline(painter, viewport, &stretched, stroke);
}

/// `shape`'s outline alone, in `stroke`: the shape a handle would leave.
fn draw_shape_outline(
    painter: &egui::Painter,
    viewport: SymbolViewport,
    shape: &SymbolShape,
    stroke: Stroke,
) {
    let mut outline: Vec<Pos2> = match shape {
        SymbolShape::Polyline { points, closed, .. } => {
            let mut outline: Vec<Pos2> = points
                .iter()
                .map(|point| viewport.world_to_screen(*point))
                .collect();
            if *closed && let Some(first) = outline.first().copied() {
                outline.push(first);
            }
            outline
        }
        SymbolShape::Rectangle { min, max, .. } => {
            let corners = rectangle_corners(*min, *max);
            corners
                .iter()
                .chain(corners.first())
                .map(|point| viewport.world_to_screen(*point))
                .collect()
        }
        SymbolShape::Circle { center, radius, .. } | SymbolShape::Dot { center, radius } => {
            curve_points(viewport, &SymbolCurve::of_arc(*center, *radius, 0, 360))
        }
        SymbolShape::Arc {
            center,
            radius,
            start_degrees,
            sweep_degrees,
            ..
        } => curve_points(
            viewport,
            &SymbolCurve::of_arc(*center, *radius, *start_degrees, *sweep_degrees),
        ),
        SymbolShape::Curve { curve, .. } => curve_points(viewport, curve),
        SymbolShape::Arrow { .. } | SymbolShape::Text { .. } | SymbolShape::Label { .. } => {
            let (min, max) = session::symbol_shape_bounds(shape);
            let corners = rectangle_corners(min, max);
            corners
                .iter()
                .chain(corners.first())
                .map(|point| viewport.world_to_screen(*point))
                .collect()
        }
    };
    outline.dedup();
    painter.add(Shape::line(outline, stroke));
}

/// A shape being drawn is the selection colour held back a little, as a
/// wire being routed is, so a committed selection still reads above it.
const DRAFT_ALPHA: f32 = 0.85;
/// The part of a draft that follows the pointer, against the points placed.
const DRAFT_HINT: f32 = 0.6;
/// A draft is drawn at the weight the shape will carry selected.
const DRAFT_STROKE: f32 = 2.0;

/// The shape the armed tool is drawing: what has been placed in full tone,
/// what runs to the pointer in the hint tone, and a mark where a click would
/// land.
fn draw_draft(
    painter: &egui::Painter,
    viewport: SymbolViewport,
    session: &SymbolEditorSession,
    t: &Tokens,
) {
    if !session.tool.draws() {
        return;
    }
    let placed = t.color.canvas_select.gamma_multiply(DRAFT_ALPHA);
    let hint = placed.gamma_multiply(DRAFT_HINT);
    let full = Stroke::new(DRAFT_STROKE, placed);
    let following = Stroke::new(DRAFT_STROKE, hint);
    let screen = |point: Point| viewport.world_to_screen(point);
    let pointer = session.pointer;
    match session.tool {
        SymbolTool::Line | SymbolTool::Polygon => {
            let points = &session.pending_polyline;
            let mut route: Vec<Pos2> = points.iter().copied().map(screen).collect();
            if let Some(pointer) = pointer.filter(|_| !points.is_empty()) {
                route.push(screen(pointer));
            }
            // A polygon always closes, so its closing edge is shown too.
            if session.tool == SymbolTool::Polygon
                && route.len() > 2
                && let Some(first) = route.first().copied()
            {
                route.push(first);
            }
            painter.add(Shape::line(route, following));
            let committed: Vec<Pos2> = points.iter().copied().map(screen).collect();
            painter.add(Shape::line(committed.clone(), full));
            for point in committed {
                painter.circle_filled(point, DRAFT_STROKE * 1.25, placed);
            }
        }
        SymbolTool::Rectangle => {
            if let Some(start) = session.shape_start {
                if let Some(end) = pointer.filter(|end| end.x != start.x && end.y != start.y) {
                    painter.add(Shape::closed_line(
                        [
                            start,
                            Point::new(end.x, start.y),
                            end,
                            Point::new(start.x, end.y),
                        ]
                        .map(screen)
                        .to_vec(),
                        following,
                    ));
                }
                painter.circle_filled(screen(start), DRAFT_STROKE * 1.25, placed);
            }
        }
        SymbolTool::Circle => {
            if let Some(center) = session.shape_start {
                if let Some(radius) = pointer
                    .map(|point| interaction::radius_through(center, point))
                    .filter(|radius| *radius >= 1)
                {
                    painter.circle_stroke(screen(center), radius as f32 * viewport.zoom, following);
                }
                draw_center_mark(painter, screen(center), placed);
            }
        }
        SymbolTool::Arc => {
            if let Some(center) = session.shape_start {
                match session.arc_sweep {
                    None => {
                        if let Some(pointer) = pointer {
                            painter.line_segment([screen(center), screen(pointer)], following);
                        }
                    }
                    Some(sweep) => {
                        painter.line_segment([screen(center), screen(sweep.start)], full);
                        if let Some(pointer) = pointer {
                            painter.line_segment(
                                [screen(center), screen(pointer)],
                                Stroke::new(1.0, hint),
                            );
                        }
                        if let Some(SymbolShape::Arc {
                            radius,
                            start_degrees,
                            sweep_degrees,
                            ..
                        }) = interaction::arc_shape(center, &sweep)
                        {
                            let arc =
                                SymbolCurve::of_arc(center, radius, start_degrees, sweep_degrees);
                            painter.add(Shape::line(curve_points(viewport, &arc), following));
                        }
                        painter.circle_filled(screen(sweep.start), DRAFT_STROKE * 1.25, placed);
                    }
                }
                draw_center_mark(painter, screen(center), placed);
            }
        }
        SymbolTool::Text => {
            if let Some(draft) = &session.text_draft {
                let size = rspice_design::symbol::SymbolTextSize::default();
                let align = SymbolTextAlign::default();
                if !draft.text.is_empty() {
                    painter.text(
                        screen(draft.anchor),
                        editor_text_align(viewport.placement, align, SymbolTextRotation::R0),
                        &draft.text,
                        theme::mono(
                            (size.height() as f32 * viewport.zoom).max(1.0),
                            FontWeight::Regular,
                        ),
                        placed,
                    );
                }
                painter.circle_filled(screen(draft.anchor), DRAFT_STROKE * 1.25, placed);
            }
        }
        SymbolTool::Select | SymbolTool::PlacePin => {}
    }
    if let Some(pointer) = pointer {
        draw_snap_mark(painter, screen(pointer), placed);
    }
}

/// How a text run hangs off its anchor once `placement` has turned the
/// symbol: the run keeps its reading and moves around its anchor, by the
/// rule every placed instance is drawn with.
fn editor_text_align(
    placement: SymbolPlacement,
    align: SymbolTextAlign,
    rotation: SymbolTextRotation,
) -> Align2 {
    text_hang(
        align.placement(rotation, |point| placement.orient(point)),
        rotation,
    )
}

/// Where a click would land: the ring and cross the wire tool marks its
/// acquisition point with.
fn draw_snap_mark(painter: &egui::Painter, at: Pos2, color: Color32) {
    painter.circle_stroke(at, 5.0, Stroke::new(1.25, color));
    draw_center_mark(painter, at, color);
}

fn draw_center_mark(painter: &egui::Painter, at: Pos2, color: Color32) {
    let stroke = Stroke::new(1.0, color);
    painter.line_segment([at - vec2(2.5, 0.0), at + vec2(2.5, 0.0)], stroke);
    painter.line_segment([at - vec2(0.0, 2.5), at + vec2(0.0, 2.5)], stroke);
}

/// The symbol's body grid at `spacing`, as dots or as hairline rules.
fn draw_grid(
    painter: &egui::Painter,
    viewport: SymbolViewport,
    color: Color32,
    spacing: SymbolGridSpacing,
    style: GridStyle,
) {
    let model_step = spacing.model_step() as f32;
    let step = model_step * viewport.zoom;
    if step < 8.0 {
        return;
    }
    if !viewport.placement.is_identity() {
        draw_placed_grid(painter, viewport, color, model_step, style);
        return;
    }
    let min = viewport.rect.min;
    let max = viewport.rect.max;
    let center = viewport.rect.center() + viewport.pan;
    if style == GridStyle::Lines {
        let hair = Stroke::new(1.0 / painter.pixels_per_point(), color);
        let mut x = min.x + (center.x - min.x).rem_euclid(step);
        while x <= max.x {
            painter.vline(x, viewport.rect.y_range(), hair);
            x += step;
        }
        let mut y = min.y + (center.y - min.y).rem_euclid(step);
        while y <= max.y {
            painter.hline(viewport.rect.x_range(), y, hair);
            y += step;
        }
        return;
    }
    let mut x = center.x % step;
    while x < min.x {
        x += step;
    }
    while x <= max.x {
        let mut y = center.y % step;
        while y < min.y {
            y += step;
        }
        while y <= max.y {
            painter.circle_filled(pos2(x, y), 1.1, color);
            y += step;
        }
        x += step;
    }
}

/// The symbol's grid where an instance puts it. The lattice stays in symbol
/// coordinates, because that is where every edit made in place snaps.
fn draw_placed_grid(
    painter: &egui::Painter,
    viewport: SymbolViewport,
    color: Color32,
    model_step: f32,
    style: GridStyle,
) {
    let rect = viewport.rect;
    let mut low = (f32::INFINITY, f32::INFINITY);
    let mut high = (f32::NEG_INFINITY, f32::NEG_INFINITY);
    for corner in [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
    ] {
        let rel = corner - rect.center() - viewport.pan;
        let (x, y) = viewport
            .placement
            .unplace_f(rel.x / viewport.zoom, rel.y / viewport.zoom);
        low = (low.0.min(x), low.1.min(y));
        high = (high.0.max(x), high.1.max(y));
    }
    let span =
        |from: f32, to: f32| (from / model_step).floor() as i64..=(to / model_step).ceil() as i64;
    if style == GridStyle::Lines {
        let hair = Stroke::new(1.0 / painter.pixels_per_point(), color);
        let painter = painter.with_clip_rect(rect);
        let screen = |x: f32, y: f32| {
            let (x, y) = viewport.placement.place_xy(x, y);
            rect.center() + viewport.pan + vec2(x * viewport.zoom, y * viewport.zoom)
        };
        for column in span(low.0, high.0) {
            let x = column as f32 * model_step;
            painter.line_segment([screen(x, low.1), screen(x, high.1)], hair);
        }
        for row in span(low.1, high.1) {
            let y = row as f32 * model_step;
            painter.line_segment([screen(low.0, y), screen(high.0, y)], hair);
        }
        return;
    }
    for column in span(low.0, high.0) {
        for row in span(low.1, high.1) {
            let (x, y) = viewport
                .placement
                .place_xy(column as f32 * model_step, row as f32 * model_step);
            let dot = rect.center() + viewport.pan + vec2(x * viewport.zoom, y * viewport.zoom);
            if rect.contains(dot) {
                painter.circle_filled(dot, 1.1, color);
            }
        }
    }
}

/// The symbol as the canvas draws it this frame: resolved against its cell's
/// interface and lettered as `instance`, where `viewport` puts it. Every
/// layer below paints through the placed-part renderer from this, so the
/// canvas shows what a placed part shows.
struct DrawnSymbol<'a> {
    document: &'a SymbolDocument,
    resolved: ResolvedCellSymbol,
    instance: Cow<'a, Component>,
    /// Where the symbol's origin is on screen.
    origin: Pos2,
    scale: f32,
    pixels_per_point: f32,
}

impl<'a> DrawnSymbol<'a> {
    fn new(
        painter: &egui::Painter,
        viewport: SymbolViewport,
        document: &'a SymbolDocument,
        editor: &SymbolEditorMetadata,
        ports: &[PortSpec],
        session: &'a SymbolEditorSession,
    ) -> Self {
        Self {
            document,
            resolved: ResolvedCellSymbol::from_authored_document(document.clone(), ports),
            instance: drawn_instance(session, editor),
            origin: viewport.world_to_screen(document.origin),
            scale: viewport.zoom,
            pixels_per_point: painter.pixels_per_point(),
        }
    }

    /// The stroke a placed part takes, as the schematic draws it: in the
    /// symbol's ink, or raised in the selection colour.
    fn stroke(&self, colour: Color32, emphasis: Emphasis) -> Stroke {
        Stroke::new(
            lod::stroke_pt(
                StrokeRole::Symbol,
                self.scale,
                self.pixels_per_point,
                emphasis,
            ),
            colour,
        )
    }
}

/// The instance the canvas letters the symbol as: the one it is edited in
/// place on, else the part a placement of the cell would make, which is the
/// name and value a new part takes.
fn drawn_instance<'a>(
    session: &'a SymbolEditorSession,
    editor: &SymbolEditorMetadata,
) -> Cow<'a, Component> {
    match &session.in_place_instance {
        Some(instance) => Cow::Borrowed(instance),
        None => Cow::Owned(new_instance(
            session
                .canvas_source
                .as_ref()
                .map(|source| &source.document),
            editor,
        )),
    }
}

/// The part placing `symbol`'s cell on an empty sheet makes: the name and
/// value placement gives it, by the rules placement itself follows, named
/// with the reference prefix `editor` sets ("U" places U1).
fn new_instance(symbol: Option<&CellViewRef>, editor: &SymbolEditorMetadata) -> Component {
    use rspice_design::schematic::{
        component_edit::{ComponentPlacement, add_library_cell_component},
        document::SchematicDocument,
        identity::SchematicIdentity,
        rotation::Rotation,
    };
    let mut binding = symbol.map_or_else(
        || LibraryCellInstance::new("", "", ""),
        |symbol| LibraryCellInstance::new(&symbol.library, &symbol.cell, &symbol.view),
    );
    binding.reference_prefix = editor.placement_reference_prefix();
    let mut sheet = SchematicDocument::default();
    add_library_cell_component(
        &mut sheet,
        &mut SchematicIdentity::default(),
        ComponentPlacement {
            position: Point::origin(),
            rotation: Rotation::R0,
            mirror_h: false,
        },
        binding,
    );
    sheet
        .components
        .pop()
        .unwrap_or_else(|| Component::new(0, ComponentType::CellInstance, Point::origin()))
}

/// The symbol's artwork as a placed part draws it, a selected shape raised
/// in the selection colour as a selected part is on a schematic.
fn draw_body(
    painter: &egui::Painter,
    drawn: &DrawnSymbol<'_>,
    selected_shapes: &std::collections::BTreeSet<usize>,
    [ink, selected_ink, ground]: [Color32; 3],
) {
    let plain = drawn.stroke(ink, Emphasis::Plain);
    let selected = drawn.stroke(selected_ink, Emphasis::Raised);
    for index in body_paint_order(drawn.document) {
        draw_symbol_shape(
            painter,
            drawn.origin,
            drawn.scale,
            &drawn.instance,
            &drawn.resolved,
            &drawn.document.body[index],
            if selected_shapes.contains(&index) {
                selected
            } else {
                plain
            },
            ground,
            &PinLeads::NONE,
        );
    }
}

/// How strongly the editor draws what a placed part leaves out against what
/// it shows: faint. A label hidden on instances is drawn so, to be found and
/// shown again; a hidden pin name or an attribute the part letters nothing
/// for only while it is selected, so it never clutters the drawing.
const HIDDEN_ALPHA: f32 = 0.45;

/// Each label lettered as the instance letters it, in the value's ink. The
/// editor alone also letters a label hidden on instances, and one with no
/// value to show, faint.
fn draw_parameter_labels(
    painter: &egui::Painter,
    drawn: &DrawnSymbol<'_>,
    selected_shapes: &std::collections::BTreeSet<usize>,
    t: &Tokens,
) {
    let values = rspice_design::parameters::parse_params_string(&drawn.instance.params);
    for (index, shape) in drawn.document.body.iter().enumerate() {
        let SymbolShape::Label {
            parameter,
            default,
            shown,
            ..
        } = shape
        else {
            continue;
        };
        let value = instance_parameter_value(&values, parameter, default);
        let Some(lettering) = parameter_label_lettering(
            drawn.pixels_per_point,
            drawn.origin,
            drawn.scale,
            &drawn.instance,
            drawn.document,
            shape,
            symbol_label_sample(parameter, value),
        ) else {
            continue;
        };
        let colour = if selected_shapes.contains(&index) {
            t.color.canvas_select
        } else if *shown && !value.is_empty() {
            t.color.text_dim
        } else {
            t.color.text_dim.gamma_multiply(HIDDEN_ALPHA)
        };
        lettering.paint(painter, colour);
    }
}

/// The origin's cross: where the instance's position stands.
fn draw_origin(
    painter: &egui::Painter,
    viewport: SymbolViewport,
    document: &SymbolDocument,
    t: &Tokens,
) {
    let origin = viewport.world_to_screen(document.origin);
    let stroke = Stroke::new(1.0, t.color.accent);
    painter.line_segment([origin + vec2(-8.0, 0.0), origin + vec2(8.0, 0.0)], stroke);
    painter.line_segment([origin + vec2(0.0, -8.0), origin + vec2(0.0, 8.0)], stroke);
}

/// The side of a terminal's marker, in points.
const TERMINAL_MARK_SIDE: f32 = 8.0;

/// Every pin as a placed part draws it, lead and name in the body's ink,
/// with what the editor alone adds: a pin the interface does not have, in
/// the error colour; a selected pin whole, lead and name, raised in the
/// selection colour, a name the part hides faint; and a marker on every
/// terminal, where wires attach. The navigator and the inspector name every
/// pin, so a hidden name is lettered only while its pin is selected.
fn draw_pins(
    painter: &egui::Painter,
    viewport: SymbolViewport,
    drawn: &DrawnSymbol<'_>,
    ports: &[PortSpec],
    session: &SymbolEditorSession,
    t: &Tokens,
) {
    let selection = session.effective_selection();
    let selected = |name: &str| {
        selection
            .pins
            .iter()
            .any(|pin| pin.eq_ignore_ascii_case(name))
    };
    let body = drawn.stroke(t.color.symbol, Emphasis::Plain);
    let raised = drawn.stroke(t.color.canvas_select, Emphasis::Raised);
    let paint = |symbol: &ResolvedCellSymbol, stroke: Stroke, ink: Option<Color32>, pin| {
        draw_symbol_pin(
            painter,
            drawn.origin,
            drawn.scale,
            &drawn.instance,
            symbol,
            pin,
            stroke,
            &PinLeads::NONE,
        );
        if let Some(ink) = ink
            && let Some(name) = pin_name_lettering(
                drawn.pixels_per_point,
                drawn.origin,
                drawn.scale,
                &drawn.instance,
                symbol,
                pin,
            )
        {
            name.paint(painter, ink);
        }
    };
    for pin in drawn.resolved.connectable_pins() {
        let (stroke, ink) = match (selected(&pin.name), pin.name_hidden) {
            (true, false) => (raised, Some(t.color.canvas_select)),
            (true, true) => (
                raised,
                Some(t.color.canvas_select.gamma_multiply(HIDDEN_ALPHA)),
            ),
            (false, false) => (body, Some(pin_name_ink(body.color))),
            (false, true) => (body, None),
        };
        paint(&drawn.resolved, stroke, ink, pin);
    }
    // A pin the interface does not have is no pin of a placed part; the
    // editor draws it in the error colour so it can be renamed or removed.
    let port_names: std::collections::HashSet<String> = ports
        .iter()
        .map(|port| port.name.to_ascii_lowercase())
        .collect();
    let orphan = |name: &str| !ports.is_empty() && !port_names.contains(&name.to_ascii_lowercase());
    if drawn.document.pins.iter().any(|pin| orphan(&pin.name)) {
        let unbound = ResolvedCellSymbol::from_authored_document(drawn.document.clone(), &[]);
        for pin in unbound.connectable_pins().filter(|pin| orphan(&pin.name)) {
            let colour = if selected(&pin.name) {
                t.color.canvas_select
            } else {
                t.color.err
            };
            let ink = match (selected(&pin.name), pin.name_hidden) {
                (_, false) => Some(colour),
                (true, true) => Some(colour.gamma_multiply(HIDDEN_ALPHA)),
                (false, true) => None,
            };
            paint(&unbound, Stroke::new(body.width, colour), ink, pin);
        }
    }
    for pin in &drawn.document.pins {
        let Some(position) = pin.position else {
            continue;
        };
        let mark = if selected(&pin.name) {
            Stroke::new(1.8, t.color.canvas_select)
        } else if !pin.terminal_on_grid(drawn.document.origin) || orphan(&pin.name) {
            Stroke::new(1.6, t.color.err)
        } else {
            Stroke::new(1.2, t.color.wire)
        };
        painter.rect_stroke(
            Rect::from_center_size(
                viewport.world_to_screen(position),
                Vec2::splat(TERMINAL_MARK_SIDE),
            ),
            0.0,
            mark,
            egui::StrokeKind::Inside,
        );
    }
}

/// The pin the Pin tool would place, at the pointer, in the draft tone: its
/// lead on the side it would take and its name where a placed part letters
/// it, so where a click puts it and what it is called are on the canvas
/// before it is in the document.
fn draw_pin_tool_pin(
    painter: &egui::Painter,
    viewport: SymbolViewport,
    drawn: &DrawnSymbol<'_>,
    session: &SymbolEditorSession,
    t: &Tokens,
) {
    if session.tool != SymbolTool::PlacePin || session.pin_name_draft.is_some() {
        return;
    }
    let Some(tip) = session.pointer else {
        return;
    };
    let document = drawn.document;
    let offer = interaction::next_pin_offer(document, session);
    let side = interaction::pin_tool_side(document, session, tip);
    let (length, style) = document
        .pin(offer.name())
        .map_or((SYMBOL_PIN_LENGTH, SymbolPinStyle::Plain), |pin| {
            (pin.length, pin.style)
        });
    let mut draft = document.clone();
    draft.pins = vec![
        SymbolPin::new(offer.name(), PortDirection::InOut, Some(tip))
            .with_side(side)
            .with_length(length)
            .with_style(style),
    ];
    let draft = ResolvedCellSymbol::from_authored_document(draft, &[]);
    let colour = t.color.canvas_select.gamma_multiply(DRAFT_ALPHA);
    let stroke = Stroke::new(DRAFT_STROKE, colour);
    for pin in draft.connectable_pins() {
        draw_symbol_pin(
            painter,
            drawn.origin,
            drawn.scale,
            &drawn.instance,
            &draft,
            pin,
            stroke,
            &PinLeads::NONE,
        );
        if let Some(name) = pin_name_lettering(
            drawn.pixels_per_point,
            drawn.origin,
            drawn.scale,
            &drawn.instance,
            &draft,
            pin,
        ) {
            name.paint(painter, colour);
        }
    }
    let pad = Rect::from_center_size(
        viewport.world_to_screen(tip),
        Vec2::splat(TERMINAL_MARK_SIDE),
    );
    painter.rect_stroke(pad, 0.0, stroke, egui::StrokeKind::Inside);
}

fn draw_marquee(
    painter: &egui::Painter,
    viewport: SymbolViewport,
    session: &SymbolEditorSession,
    t: &Tokens,
) {
    let (Some(start), Some(current)) = (session.marquee_start, session.marquee_current) else {
        return;
    };
    let rect = Rect::from_two_pos(
        viewport.world_to_screen(start),
        viewport.world_to_screen(current),
    );
    painter.rect_filled(rect, 0.0, t.color.accent.gamma_multiply(0.08));
    draw_dashed_rect(
        painter,
        rect,
        Stroke::new(1.0, t.color.accent.gamma_multiply(0.85)),
        5.0,
        4.0,
    );
}

fn draw_dashed_rect(painter: &egui::Painter, rect: Rect, stroke: Stroke, dash: f32, gap: f32) {
    let corners = [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
    ];
    for index in 0..corners.len() {
        draw_dashed_line(
            painter,
            corners[index],
            corners[(index + 1) % corners.len()],
            stroke,
            dash,
            gap,
        );
    }
}

fn draw_dashed_line(
    painter: &egui::Painter,
    start: Pos2,
    end: Pos2,
    stroke: Stroke,
    dash: f32,
    gap: f32,
) {
    let delta = end - start;
    let length = delta.length();
    if length <= f32::EPSILON {
        return;
    }
    let direction = delta / length;
    let mut cursor = 0.0;
    while cursor < length {
        let next = (cursor + dash).min(length);
        painter.line_segment(
            [start + direction * cursor, start + direction * next],
            stroke,
        );
        cursor += dash + gap;
    }
}

/// The reference, value and model as the instance letters them, in the ink
/// a placed part gives them, a selected one in the selection colour. One
/// the symbol shows but the instance has nothing for, such as the model of
/// a part bound to none, the part leaves out, and so does the canvas until
/// it is selected (the navigator lists it): then it is lettered by its
/// name, faint.
fn draw_attributes(
    painter: &egui::Painter,
    drawn: &DrawnSymbol<'_>,
    editor: &SymbolEditorMetadata,
    session: &SymbolEditorSession,
    t: &Tokens,
) {
    let selection = session.effective_selection();
    for attribute in &editor.attributes {
        let Some((lettering, standing_in)) = attribute_lettering(
            drawn.document,
            attribute,
            &drawn.instance,
            drawn.origin,
            drawn.scale,
            drawn.pixels_per_point,
        ) else {
            continue;
        };
        let selected = selection.attributes.contains(&attribute.kind);
        if standing_in && !selected {
            continue;
        }
        let colour = if standing_in {
            t.color.canvas_select.gamma_multiply(HIDDEN_ALPHA)
        } else if selected {
            t.color.canvas_select
        } else if attribute.kind == SymbolAttributeKind::Reference {
            t.color.text
        } else {
            t.color.text_dim
        };
        lettering.paint(painter, colour);
    }
}

/// How the canvas letters `attribute` for `instance`: as a placed part
/// letters it, or, where the symbol shows it but the instance has nothing
/// to letter, its name in the attribute's type at its anchor, which is
/// `true` beside it. `None` for one the symbol hides, and where the zoom
/// letters nothing.
fn attribute_lettering(
    document: &SymbolDocument,
    attribute: &SymbolAttribute,
    instance: &Component,
    origin: Pos2,
    scale: f32,
    pixels_per_point: f32,
) -> Option<(Lettering, bool)> {
    use rspice_design::schematic::label_layout::{
        INSTANCE_NAME_WORLD, INSTANCE_VALUE_WORLD, symbol_label_placement,
    };
    if !attribute.shown {
        return None;
    }
    let (kind, size, weight) = match attribute.kind {
        SymbolAttributeKind::Reference => (
            InstanceAttribute::Name,
            INSTANCE_NAME_WORLD,
            FontWeight::Medium,
        ),
        SymbolAttributeKind::Value => (
            InstanceAttribute::Value,
            INSTANCE_VALUE_WORLD,
            FontWeight::Regular,
        ),
        SymbolAttributeKind::Model => (
            InstanceAttribute::Model,
            INSTANCE_VALUE_WORLD,
            FontWeight::Regular,
        ),
    };
    if let Some(lettering) = instance_attribute_lettering(
        pixels_per_point,
        origin,
        scale,
        instance,
        document,
        SchematicParameterLabelVisibility::NamesAndValues,
        kind,
    ) {
        return Some((lettering, false));
    }
    let size = lod::annotation_size(size, scale, pixels_per_point)?;
    let placed = symbol_label_placement(instance, document, attribute.position);
    let offset = attribute.position - document.origin;
    let at = instance.transform_point(offset);
    Some((
        Lettering {
            at: origin + vec2(at.x as f32 * scale, at.y as f32 * scale),
            align: crate::view::drawing::text_align(placed.horizontal, placed.vertical),
            upward: false,
            text: attribute.kind.key().to_owned(),
            font: theme::sans(size, weight),
        },
        true,
    ))
}

/// Draw a symbol document fitted into `rect`, exactly as it will appear on
/// a sheet: the thumbnails the inspector and the library show.
pub fn draw_document_preview(
    painter: &egui::Painter,
    rect: Rect,
    document: &SymbolDocument,
    ports: &[PortSpec],
    cell: &str,
    color: egui::Color32,
) {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let viewport = preview_viewport_for_tile(rect, document);
    let mut component = Component::new(0, ComponentType::CellInstance, Point::origin());
    component.name = "X1".to_owned();
    component.value = cell.to_owned();
    let resolved = ResolvedCellSymbol::from_authored_document(document.clone(), ports);
    draw_resolved_symbol(
        &painter.with_clip_rect(rect),
        viewport.world_to_screen(Point::origin()),
        viewport.zoom,
        &component,
        &resolved,
        Stroke::new(1.1, color),
    );
}

fn preview_viewport_for_tile(rect: Rect, document: &SymbolDocument) -> SymbolViewport {
    let (min, max) = preview_effective_bounds(document);
    let width = (max.x - min.x).abs().max(1) as f32;
    let height = (max.y - min.y).abs().max(1) as f32;
    let fit_rect = rect.shrink(PREVIEW_FIT_PADDING);
    let zoom = (fit_rect.width() / width)
        .min(fit_rect.height() / height)
        .clamp(0.05, 1.8);
    let center = Point::new((min.x + max.x) / 2, (min.y + max.y) / 2);
    SymbolViewport::new(
        rect,
        zoom,
        vec2(-(center.x as f32) * zoom, -(center.y as f32) * zoom),
    )
}

fn preview_effective_bounds(document: &SymbolDocument) -> (Point, Point) {
    let (min, max) = document_bounds(document);
    (min - document.origin, max - document.origin)
}

/// The pin a press at `pos` takes: anywhere along its lead, as an outline is
/// taken, or near its tip; the nearest of several.
pub fn hit_pin(document: &SymbolDocument, viewport: SymbolViewport, pos: Pos2) -> Option<String> {
    let tip_reach = viewport.reach(PIN_HIT_RADIUS);
    let lead_reach = viewport.reach(SHAPE_HIT_PX);
    document
        .pins
        .iter()
        .filter_map(|pin| {
            let tip = viewport.world_to_screen(pin.position?);
            let inner = viewport.world_to_screen(pin.lead_inner()?);
            let at_tip = tip.distance(pos);
            let on_lead = distance_to_screen_segment(pos, tip, inner);
            (at_tip <= tip_reach || on_lead <= lead_reach).then_some((pin, at_tip.min(on_lead)))
        })
        .min_by(|left, right| left.1.total_cmp(&right.1))
        .map(|(pin, _)| pin.name.clone())
}

/// The attribute whose lettering is under `pos`: anywhere on its text as
/// drawn, so the end of a long value is as easy to grab as its start. One
/// the canvas letters only while it is selected is picked only then.
pub fn hit_label(
    document: &SymbolDocument,
    editor: &SymbolEditorMetadata,
    session: &SymbolEditorSession,
    viewport: SymbolViewport,
    pos: Pos2,
) -> Option<SymbolAttributeKind> {
    label_within(document, editor, session, viewport, pos, LABEL_HIT_SLOP)
}

/// The attribute whose lettering itself, without the margin [`hit_label`]
/// grants, is under `pos`.
pub fn hit_label_lettering(
    document: &SymbolDocument,
    editor: &SymbolEditorMetadata,
    session: &SymbolEditorSession,
    viewport: SymbolViewport,
    pos: Pos2,
) -> Option<SymbolAttributeKind> {
    label_within(document, editor, session, viewport, pos, 0.0)
}

fn label_within(
    document: &SymbolDocument,
    editor: &SymbolEditorMetadata,
    session: &SymbolEditorSession,
    viewport: SymbolViewport,
    pos: Pos2,
    slop: f32,
) -> Option<SymbolAttributeKind> {
    let instance = drawn_instance(session, editor);
    let origin = viewport.world_to_screen(document.origin);
    let selection = session.effective_selection();
    editor
        .attributes
        .iter()
        .rev()
        .find(|attribute| {
            attribute_lettering(
                document,
                attribute,
                &instance,
                origin,
                viewport.zoom,
                PICK_PIXELS_PER_POINT,
            )
            .is_some_and(|(lettering, standing_in)| {
                (!standing_in || selection.attributes.contains(&attribute.kind))
                    && lettering.rect().expand(viewport.reach(slop)).contains(pos)
            })
        })
        .map(|attribute| attribute.kind)
}

/// The display picking reads lettering on: the finest a canvas is drawn
/// at, so whatever any display letters can be picked.
const PICK_PIXELS_PER_POINT: f32 = 2.0;

/// How far outside its lettering an attribute is still picked, in points.
const LABEL_HIT_SLOP: f32 = 4.0;

/// The document's own label anchors are the pre-attribute spelling of the
/// refdes and value positions, and every renderer outside the editor still
/// reads them. Moving an attribute has to move both or the two disagree.
pub fn hit_origin(document: &SymbolDocument, viewport: SymbolViewport, pos: Pos2) -> bool {
    // The mark stands in the middle of most bodies: over the artwork it is
    // taken by its centre only.
    let radius = if hit_shape(document, viewport, pos).is_some() {
        ORIGIN_CENTRE_RADIUS
    } else {
        ORIGIN_HIT_RADIUS
    };
    viewport.world_to_screen(document.origin).distance(pos) <= viewport.reach(radius)
}

/// How far from the origin's cross a mouse still takes it, in points.
const ORIGIN_HIT_RADIUS: f32 = 10.0;
/// The same where artwork is drawn under the pointer.
const ORIGIN_CENTRE_RADIUS: f32 = 3.0;

/// The handle of a selected shape nearest `pos`, within the reach the
/// schematic's own grips are taken from.
pub fn hit_handle(
    document: &SymbolDocument,
    selection: &session::SymbolSelection,
    viewport: SymbolViewport,
    pos: Pos2,
) -> Option<handles::SymbolHandleRef> {
    let reach = viewport.reach(crate::view::snap_resolution::TARGET_ACQUISITION_RADIUS_POINTS);
    selection
        .shapes
        .iter()
        .filter_map(|&index| Some((index, document.body.get(index)?)))
        .flat_map(|(index, shape)| {
            handles::shape_handles(shape)
                .into_iter()
                .map(move |(handle, at)| (index, handle, at))
        })
        .map(|(shape, handle, at)| {
            let distance = viewport.world_to_screen_f(at).distance(pos);
            (handles::SymbolHandleRef { shape, handle }, distance)
        })
        .filter(|(_, distance)| *distance <= reach)
        .min_by(|left, right| left.1.total_cmp(&right.1))
        .map(|(handle, _)| handle)
}

/// The shape a click at `pos` picks: the topmost the canvas draws there, so
/// a background, drawn under everything else, is picked last.
pub fn hit_shape(document: &SymbolDocument, viewport: SymbolViewport, pos: Pos2) -> Option<usize> {
    let shaded = |shape: &SymbolShape| shape.fill() == SymbolFill::Background;
    let topmost = |under: bool| {
        document
            .body
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, shape)| shaded(shape) == under)
            .find(|(_, shape)| shape_hit(shape, viewport, pos))
            .map(|(index, _)| index)
    };
    topmost(false).or_else(|| topmost(true))
}

/// How far from a shape's outline a mouse still takes it, in points.
const SHAPE_HIT_PX: f32 = 7.0;
/// How far from an arrow's tip a mouse still takes it, in points.
const ARROW_HIT_RADIUS: f32 = 18.0;

fn shape_hit(shape: &SymbolShape, viewport: SymbolViewport, pos: Pos2) -> bool {
    let hit_px = viewport.reach(SHAPE_HIT_PX);
    // A filled shape is ink all the way across, so it is picked anywhere
    // inside, as a text run is, and not only on its edge.
    if shape.is_filled() && inside_filled_shape(shape, viewport, pos) {
        return true;
    }
    match shape {
        SymbolShape::Polyline { points, closed, .. } => {
            points.windows(2).any(|pair| {
                distance_to_screen_segment(
                    pos,
                    viewport.world_to_screen(pair[0]),
                    viewport.world_to_screen(pair[1]),
                ) <= hit_px
            }) || (*closed
                && points.len() > 2
                && points
                    .first()
                    .zip(points.last())
                    .is_some_and(|(first, last)| {
                        distance_to_screen_segment(
                            pos,
                            viewport.world_to_screen(*last),
                            viewport.world_to_screen(*first),
                        ) <= hit_px
                    }))
        }
        SymbolShape::Rectangle { min, max, .. } => {
            let corners =
                rectangle_corners(*min, *max).map(|point| viewport.world_to_screen(point));
            (0..corners.len()).any(|index| {
                distance_to_screen_segment(
                    pos,
                    corners[index],
                    corners[(index + 1) % corners.len()],
                ) <= hit_px
            })
        }
        SymbolShape::Circle { center, radius, .. } => {
            let center = viewport.world_to_screen(*center);
            let radius = *radius as f32 * viewport.zoom;
            (center.distance(pos) - radius).abs() <= hit_px
        }
        SymbolShape::Arc {
            center,
            radius,
            start_degrees,
            sweep_degrees,
            ..
        } => curve_hit(
            &SymbolCurve::of_arc(*center, *radius, *start_degrees, *sweep_degrees),
            viewport,
            pos,
            hit_px,
        ),
        SymbolShape::Curve { curve, .. } => curve_hit(curve, viewport, pos, hit_px),
        SymbolShape::Arrow { tip, .. } => {
            viewport.world_to_screen(*tip).distance(pos) <= viewport.reach(ARROW_HIT_RADIUS)
        }
        SymbolShape::Dot { center, radius } => {
            viewport.world_to_screen(*center).distance(pos)
                <= (*radius as f32 * viewport.zoom + hit_px)
        }
        // Text is picked anywhere on the run, not on an outline it has none
        // of, so a short label is as easy to grab as a long one.
        SymbolShape::Text {
            anchor,
            text,
            size,
            align,
            rotation,
        } => {
            let (min, max) =
                rspice_design::symbol::symbol_text_bounds(*anchor, text, *size, *align, *rotation);
            Rect::from_two_pos(viewport.world_to_screen(min), viewport.world_to_screen(max))
                .expand(hit_px)
                .contains(pos)
        }
        // A label is picked anywhere on the text the canvas letters for it.
        SymbolShape::Label {
            anchor,
            parameter,
            default,
            size,
            align,
            rotation,
            ..
        } => {
            let (min, max) = rspice_design::symbol::symbol_text_bounds(
                *anchor,
                &symbol_label_sample(parameter, default),
                *size,
                *align,
                *rotation,
            );
            Rect::from_two_pos(viewport.world_to_screen(min), viewport.world_to_screen(max))
                .expand(hit_px)
                .contains(pos)
        }
    }
}

fn inside_filled_shape(shape: &SymbolShape, viewport: SymbolViewport, pos: Pos2) -> bool {
    let screen = |point: Point| viewport.world_to_screen(point);
    match shape {
        SymbolShape::Polyline { points, .. } => {
            inside_outline(&points.iter().copied().map(screen).collect::<Vec<_>>(), pos)
        }
        SymbolShape::Rectangle { min, max, .. } => {
            inside_outline(&rectangle_corners(*min, *max).map(screen), pos)
        }
        SymbolShape::Circle { center, radius, .. } => {
            screen(*center).distance(pos) <= *radius as f32 * viewport.zoom
        }
        _ => false,
    }
}

fn distance_to_screen_segment(point: Pos2, start: Pos2, end: Pos2) -> f32 {
    let segment = end - start;
    let len_sq = segment.length_sq();
    if len_sq <= f32::EPSILON {
        return point.distance(start);
    }
    let t = ((point - start).dot(segment) / len_sq).clamp(0.0, 1.0);
    let closest = start + segment * t;
    point.distance(closest)
}

pub fn snap_point(point: Point, spacing: SymbolGridSpacing) -> Point {
    let grid = spacing.model_step() as f32;
    let snap = |v: i32| ((v as f32 / grid).round() * grid) as i32;
    Point::new(snap(point.x), snap(point.y))
}

/// Terminal placement is pinned to [`SYMBOL_TERMINAL_GRID`] independently of
/// the display lattice and of the body snap toggle.
pub fn snap_to_terminal_grid(point: Point) -> Point {
    let snap = |value: i32| {
        let grid = SYMBOL_TERMINAL_GRID;
        let remainder = value.rem_euclid(grid);
        if remainder * 2 >= grid {
            value - remainder + grid
        } else {
            value - remainder
        }
    };
    Point::new(snap(point.x), snap(point.y))
}

/// Points along `curve` on screen, as many as the view's size needs.
fn curve_points(viewport: SymbolViewport, curve: &SymbolCurve) -> Vec<Pos2> {
    let origin = viewport.world_to_screen(Point::origin());
    let across = viewport.world_to_screen(Point::new(1, 0)) - origin;
    let down = viewport.world_to_screen(Point::new(0, 1)) - origin;
    curve
        .tessellated(f64::from(viewport.zoom))
        .into_iter()
        .map(|[x, y]| origin + across * x as f32 + down * y as f32)
        .collect()
}

fn curve_hit(curve: &SymbolCurve, viewport: SymbolViewport, pos: Pos2, reach: f32) -> bool {
    curve_points(viewport, curve)
        .windows(2)
        .any(|pair| distance_to_screen_segment(pos, pair[0], pair[1]) <= reach)
}

fn document_bounds(document: &SymbolDocument) -> (Point, Point) {
    let mut xs = vec![
        document.origin.x,
        document.name_anchor.x,
        document.value_anchor.x,
    ];
    let mut ys = vec![
        document.origin.y,
        document.name_anchor.y,
        document.value_anchor.y,
    ];
    for pin in &document.pins {
        if let Some(position) = pin.position {
            xs.push(position.x);
            ys.push(position.y);
        }
    }
    for shape in &document.body {
        match shape {
            SymbolShape::Polyline { points, .. } => {
                for point in points {
                    xs.push(point.x);
                    ys.push(point.y);
                }
            }
            SymbolShape::Rectangle { min, max, .. } => {
                xs.extend([min.x, max.x]);
                ys.extend([min.y, max.y]);
            }
            SymbolShape::Circle { center, radius, .. } | SymbolShape::Dot { center, radius } => {
                xs.extend([center.x - radius, center.x + radius]);
                ys.extend([center.y - radius, center.y + radius]);
            }
            SymbolShape::Arc { center, radius, .. } => {
                xs.extend([center.x - radius, center.x + radius]);
                ys.extend([center.y - radius, center.y + radius]);
            }
            SymbolShape::Curve { curve, .. } => {
                let (least, greatest) = curve.whole_unit_bounds();
                xs.extend([least.x, greatest.x]);
                ys.extend([least.y, greatest.y]);
            }
            SymbolShape::Arrow { tip, .. } => {
                xs.extend([tip.x - 10, tip.x + 10]);
                ys.extend([tip.y - 10, tip.y + 10]);
            }
            SymbolShape::Text {
                anchor,
                text,
                size,
                align,
                rotation,
            } => {
                let (min, max) = rspice_design::symbol::symbol_text_bounds(
                    *anchor, text, *size, *align, *rotation,
                );
                xs.extend([min.x, max.x]);
                ys.extend([min.y, max.y]);
            }
            SymbolShape::Label {
                anchor,
                parameter,
                default,
                size,
                align,
                rotation,
                ..
            } => {
                let (min, max) = rspice_design::symbol::symbol_text_bounds(
                    *anchor,
                    &symbol_label_sample(parameter, default),
                    *size,
                    *align,
                    *rotation,
                );
                xs.extend([min.x, max.x]);
                ys.extend([min.y, max.y]);
            }
        }
    }
    let min_x = xs.iter().min().copied().unwrap_or(-40) - 20;
    let max_x = xs.iter().max().copied().unwrap_or(40) + 20;
    let min_y = ys.iter().min().copied().unwrap_or(-40) - 20;
    let max_y = ys.iter().max().copied().unwrap_or(40) + 20;
    (Point::new(min_x, min_y), Point::new(max_x, max_y))
}

#[cfg(test)]
mod tests;
