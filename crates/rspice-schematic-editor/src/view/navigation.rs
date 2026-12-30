//! Pan and zoom.
//!
//! Viewport movement: wheel and pinch zoom about the pointer, drag panning,
//! and the fit/zoom-to-selection commands.

use egui::{Event, MouseWheelUnit, PointerButton, Pos2, Rect, Response, TouchPhase, Ui, Vec2};

/// The lowest zoom offered whatever the sheet: 25 %.
pub const SCHEMATIC_ZOOM_MIN: f64 = 0.25;
pub const SCHEMATIC_ZOOM_MAX: f64 = 8.0;

/// The lowest zoom the canvas offers: 25 %, or less when that is what it takes
/// to show the whole sheet on this canvas.
pub fn zoom_floor(sheet_fit_zoom: f64) -> f64 {
    if sheet_fit_zoom.is_finite() && sheet_fit_zoom > 0.0 {
        sheet_fit_zoom.min(SCHEMATIC_ZOOM_MIN)
    } else {
        SCHEMATIC_ZOOM_MIN
    }
}

/// A change of view a command asks for. Only the canvas knows its own
/// rectangle, so the canvas carries the request out on its next frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ZoomRequest {
    /// Multiply the zoom by this factor, pivoting on the pointer while it is
    /// over the canvas, else on the middle of the canvas.
    By(f64),
    /// Set this zoom, pivoting as [`Self::By`] does.
    To(f64),
    /// Frame this world rectangle, `(min_x, min_y, max_x, max_y)`.
    Frame((f64, f64, f64, f64)),
}

/// The zoom box: armed by its command, it frames the next rectangle dragged
/// on the canvas and then lets go, as Virtuoso's `z` does.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ZoomBox {
    pub armed: bool,
    /// The world corners of the box being dragged: where the drag started and
    /// where the pointer is.
    pub drag: Option<((f64, f64), (f64, f64))>,
}

impl ZoomBox {
    pub fn arm(&mut self) {
        *self = Self {
            armed: true,
            drag: None,
        };
    }

    pub fn disarm(&mut self) {
        *self = Self::default();
    }

    /// The dragged box as `(min_x, min_y, max_x, max_y)`.
    pub fn world_rect(&self) -> Option<(f64, f64, f64, f64)> {
        let ((ax, ay), (bx, by)) = self.drag?;
        Some((ax.min(bx), ay.min(by), ax.max(bx), ay.max(by)))
    }

    /// Follow this frame's primary drag on `response`, reading the pointer
    /// in world coordinates through `to_world`. A drag frames its rectangle
    /// on release; a click, or a box too small at `zoom` to frame, lets go
    /// and leaves the view as it was. Returns the frame to carry out.
    pub fn drive(
        &mut self,
        ui: &Ui,
        response: &Response,
        zoom: f64,
        to_world: impl Fn(Pos2) -> (f64, f64),
    ) -> Option<ZoomRequest> {
        if response.drag_started_by(PointerButton::Primary)
            && let Some(origin) = ui.input(|input| input.pointer.press_origin())
        {
            let anchor = to_world(origin);
            self.drag = Some((anchor, anchor));
        }
        if (response.dragged_by(PointerButton::Primary)
            || response.drag_stopped_by(PointerButton::Primary))
            && let Some(pointer) = response.interact_pointer_pos()
            && let Some((anchor, _)) = self.drag
        {
            self.drag = Some((anchor, to_world(pointer)));
        }
        if response.drag_stopped_by(PointerButton::Primary) {
            let framed = self.world_rect().filter(|(min_x, min_y, max_x, max_y)| {
                (max_x - min_x) * zoom >= ZOOM_BOX_MIN_PIXELS
                    && (max_y - min_y) * zoom >= ZOOM_BOX_MIN_PIXELS
            });
            self.disarm();
            return framed.map(ZoomRequest::Frame);
        }
        if response.clicked_by(PointerButton::Primary) {
            self.disarm();
        }
        None
    }
}

/// A zoom box narrower or shorter than this on screen is a slip of the
/// pointer, not a rectangle to frame.
const ZOOM_BOX_MIN_PIXELS: f64 = 4.0;

/// Screen space kept clear around a framed rectangle.
const FRAME_INSET: f64 = 48.0;

/// Centre `bounds` on a canvas `rect` at the zoom that shows all of it, kept
/// within the zoom range. `pan` is the world origin's offset from the
/// canvas's top-left corner.
pub fn frame_world_rect(
    zoom: &mut f64,
    pan: &mut (f64, f64),
    rect: Rect,
    (min_x, min_y, max_x, max_y): (f64, f64, f64, f64),
) {
    let (width, height) = (f64::from(rect.width()), f64::from(rect.height()));
    let fit = ((width - 2.0 * FRAME_INSET).max(1.0) / (max_x - min_x).max(1.0))
        .min((height - 2.0 * FRAME_INSET).max(1.0) / (max_y - min_y).max(1.0));
    *zoom = fit.clamp(SCHEMATIC_ZOOM_MIN, SCHEMATIC_ZOOM_MAX);
    *pan = (
        width * 0.5 - (min_x + max_x) * 0.5 * *zoom,
        height * 0.5 - (min_y + max_y) * 0.5 * *zoom,
    );
}

/// What a mouse wheel's notches do over a canvas. A trackpad is not a wheel:
/// two fingers drag the drawing as they would a page, and pinch zooms.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WheelAction {
    /// Zoom about the pointer; Shift+wheel scrolls sideways.
    #[default]
    Zoom,
    /// Scroll the view, as a document scrolls; Ctrl+wheel (Command on a Mac)
    /// zooms about the pointer.
    Scroll,
}

/// The button that pans the view with a drag. Space or Alt with a primary
/// drag pans whichever this is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PanButton {
    #[default]
    Middle,
    /// A right drag pans; a right click that does not move is still the
    /// context menu, because a press only becomes a drag past egui's click
    /// threshold.
    Right,
}

/// How a schematic or symbol canvas answers the wheel and the pan button.
/// The application hands it in from its preferences on every frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasNavigation {
    pub wheel: WheelAction,
    /// Wheel up zooms out rather than in.
    pub invert_zoom: bool,
    /// How far one wheel step zooms, relative to the shipped rate.
    pub zoom_rate: f64,
    pub pan_button: PanButton,
    /// The view pans by itself while a gesture carries something to its edge.
    pub edge_pan: bool,
}

impl Default for CanvasNavigation {
    fn default() -> Self {
        Self {
            wheel: WheelAction::Zoom,
            invert_zoom: false,
            zoom_rate: 1.0,
            pan_button: PanButton::Middle,
            edge_pan: true,
        }
    }
}

impl CanvasNavigation {
    /// The zoom factor `wheel_points` of upward wheel travel asks for.
    fn wheel_zoom_factor(self, wheel_points: f32) -> f64 {
        self.scale_zoom_step((f64::from(wheel_points) * WHEEL_ZOOM_EXPONENT_PER_POINT).exp())
    }

    /// A wheel zoom step `factor` at the shipped rate, scaled to the chosen
    /// rate and turned round when the wheel is inverted.
    pub fn scale_zoom_step(self, factor: f64) -> f64 {
        let direction = if self.invert_zoom { -1.0 } else { 1.0 };
        factor.powf(self.zoom_rate * direction)
    }

    /// The button whose drag pans, for a canvas that pans on egui's drag.
    pub const fn pan_pointer_button(self) -> egui::PointerButton {
        match self.pan_button {
            PanButton::Middle => egui::PointerButton::Middle,
            PanButton::Right => egui::PointerButton::Secondary,
        }
    }

    /// Whether the pan button is dragging the view on `response` this frame.
    pub fn button_pan_active(self, ui: &Ui, response: &Response) -> bool {
        match self.pan_button {
            // From the very first event: egui's click-vs-drag threshold
            // would swallow the first few pixels as a dead zone, and the
            // canvas has no competing middle-click action.
            PanButton::Middle => {
                response.is_pointer_button_down_on() && ui.input(|i| i.pointer.middle_down())
            }
            // Only past the click threshold, so a right click still opens the
            // context menu.
            PanButton::Right => response.dragged_by(egui::PointerButton::Secondary),
        }
    }
}

/// Convert normalized raw wheel/trackpad points into a continuous zoom.
///
/// Egui deliberately replays discrete wheel notches through its smoothed
/// scrolling stream. That feels good in a document, but it makes a CAD camera
/// continue zooming after the physical input and compounds one notch across
/// several frames. The schematic consumes raw events instead: pixel-precise
/// trackpads remain proportional, discrete units are normalized once, and a
/// pathological driver spike is bounded before the exponential curve.
const WHEEL_ZOOM_EXPONENT_PER_POINT: f64 = 0.00065;
const WHEEL_ZOOM_MAX_DELTA_PER_EVENT: f32 = 240.0;
/// One wheel notch is 100 points of travel, the step a browser reports for
/// a notch at Windows' default three lines, so a notch zooms and scrolls
/// alike in the app and in the browser. The desktop reports a notch as one
/// line; a browser that counts lines (Firefox) means a line of text, three
/// to the notch.
#[cfg(not(target_arch = "wasm32"))]
const WHEEL_ZOOM_LINE_POINTS: f32 = 100.0;
#[cfg(target_arch = "wasm32")]
const WHEEL_ZOOM_LINE_POINTS: f32 = 100.0 / 3.0;
const WHEEL_ZOOM_PAGE_POINTS: f32 = 240.0;

pub fn primary_pan_modifier_down(ui: &Ui) -> bool {
    ui.input(|input| input.modifiers.alt || input.key_down(egui::Key::Space))
}

pub fn primary_pan_gesture_active(ui: &Ui, response: &Response) -> bool {
    let (alt, space, primary_down) = ui.input(|input| {
        (
            input.modifiers.alt,
            input.key_down(egui::Key::Space),
            input.pointer.primary_down(),
        )
    });
    let primary_owned = (response.is_pointer_button_down_on() && primary_down)
        || response.dragged_by(egui::PointerButton::Primary);
    (alt && primary_owned)
        || (space && (primary_owned || response.clicked_by(egui::PointerButton::Primary)))
}

/// Wheel, pinch and drag navigation. `min_zoom` is this frame's
/// [`zoom_floor`].
pub fn handle_viewport_navigation(
    ui: &Ui,
    response: &Response,
    available: Rect,
    zoom: &mut f64,
    pan: &mut (f64, f64),
    min_zoom: f64,
    navigation: CanvasNavigation,
) {
    // The pan button follows the raw pointer delta. Space+primary and
    // Alt+primary are the mockup's modeless pan escape hatches while an
    // authoring tool remains armed.
    let button_pan = navigation.button_pan_active(ui, response);
    let modified_primary_pan = response.is_pointer_button_down_on()
        && ui.input(|input| input.pointer.primary_down())
        && primary_pan_modifier_down(ui);
    if button_pan || modified_primary_pan {
        let delta = ui.input(|i| i.pointer.delta());
        apply_pan_delta(pan, delta);
    }

    // One finger pans once the selection gesture has handed it the drag
    // (R-3); a second finger hands over to the pinch below.
    if super::selection_drag::touch_pan_active(ui.ctx()) {
        if !ui.input(|input| input.pointer.primary_down()) {
            super::selection_drag::set_touch_pan(ui.ctx(), false);
        } else if response.dragged_by(egui::PointerButton::Primary)
            && ui.input(|input| input.multi_touch().is_none())
        {
            apply_pan_delta(pan, ui.input(|input| input.pointer.delta()));
        }
    }

    if let Some(touch) = ui.input(|i| i.multi_touch())
        && available.contains(touch.start_pos)
    {
        apply_pan_delta(pan, touch.translation_delta);
        if (touch.zoom_delta - 1.0).abs() > f32::EPSILON {
            // About the point between the fingers, so what lies under each
            // finger stays under it. The pointer follows the first finger
            // only, and zooming about it slides the drawing toward the
            // other.
            let focus = touch.center_pos;
            apply_zoom_about(
                zoom,
                pan,
                available,
                focus,
                touch.zoom_delta as f64,
                min_zoom,
            );
        }
    }

    // Cursor-centered zoom, matching professional CAD tools.
    if response.hovered() {
        let wheel = raw_wheel_navigation_delta(ui);
        let cursor = response.hover_pos();
        // A trackpad pinch zooms about the pointer; it is the reader's own
        // hand, so neither the rate nor the inversion of the wheel applies.
        if (wheel.pinch - 1.0).abs() > f32::EPSILON
            && let Some(cursor_pos) = cursor
        {
            apply_zoom_about(
                zoom,
                pan,
                available,
                cursor_pos,
                f64::from(wheel.pinch),
                min_zoom,
            );
        }
        // Two fingers on a trackpad drag the drawing as they would a page,
        // whatever the wheel does; with Command (Ctrl) held they zoom.
        if wheel.glide != Vec2::ZERO {
            if !wheel.zoom_modifier {
                apply_pan_delta(pan, wheel.glide);
            } else if wheel.glide.y != 0.0
                && let Some(cursor_pos) = cursor
            {
                apply_zoom_about(
                    zoom,
                    pan,
                    available,
                    cursor_pos,
                    navigation.wheel_zoom_factor(wheel.glide.y),
                    min_zoom,
                );
            }
        }
        let zooms = match navigation.wheel {
            WheelAction::Zoom => !wheel.shift,
            WheelAction::Scroll => wheel.zoom_modifier,
        };
        if zooms {
            if wheel.delta.y != 0.0
                && let Some(cursor_pos) = response.hover_pos()
            {
                apply_zoom_about(
                    zoom,
                    pan,
                    available,
                    cursor_pos,
                    navigation.wheel_zoom_factor(wheel.delta.y),
                    min_zoom,
                );
            }
            // A wheel that tilts moves the view sideways, whatever it does
            // when it is turned.
            if !wheel.zoom_modifier && wheel.delta.x != 0.0 {
                apply_horizontal_scroll_pan(pan, wheel.delta.x);
            }
        } else if wheel.shift {
            let horizontal = if wheel.delta.y != 0.0 {
                wheel.delta.y
            } else {
                wheel.delta.x
            };
            if horizontal != 0.0 {
                apply_horizontal_scroll_pan(pan, horizontal);
            }
        } else {
            // Scrolled as a document scrolls: wheel down shows what is below.
            apply_pan_delta(pan, wheel.delta);
        }
    }
}

/// How far inside the canvas edge the pointer starts panning the view while
/// a gesture carries something, in points.
pub const EDGE_PAN_BAND: f32 = 24.0;
/// The fastest the view pans at the edge, in points per second.
pub const EDGE_PAN_MAX_SPEED: f32 = 720.0;

/// How fast the view pans with the pointer `inset` points inside the canvas
/// edge, in points per second: nothing beyond the band, rising linearly to
/// the cap at the edge, and the cap past it.
pub fn edge_pan_speed(inset: f32) -> f32 {
    if inset.is_nan() || inset >= EDGE_PAN_BAND {
        return 0.0;
    }
    let depth = ((EDGE_PAN_BAND - inset) / EDGE_PAN_BAND).clamp(0.0, 1.0);
    EDGE_PAN_MAX_SPEED * depth
}

/// What one frame of `dt` seconds adds to the pan while a gesture holds the
/// pointer near an edge of `canvas`. The view travels toward that edge, so
/// the drawing slides the other way. A pointer off the canvas pans only
/// while a button holds it (`held`): a pointer merely passing over to a
/// panel is not asking for the view to move.
pub fn edge_pan_step(canvas: Rect, pointer: Pos2, dt: f32, held: bool) -> Vec2 {
    if !held && !canvas.contains(pointer) {
        return Vec2::ZERO;
    }
    let dt = if dt.is_finite() {
        dt.clamp(0.0, 0.1)
    } else {
        0.0
    };
    let x = edge_pan_speed(pointer.x - canvas.left()) - edge_pan_speed(canvas.right() - pointer.x);
    let y = edge_pan_speed(pointer.y - canvas.top()) - edge_pan_speed(canvas.bottom() - pointer.y);
    Vec2::new(x, y) * dt
}

/// Pan the view by one frame of [`edge_pan_step`]. Returns whether it moved,
/// so the caller can ask for the next frame while the pointer rests there.
pub fn apply_edge_pan(
    pan: &mut (f64, f64),
    canvas: Rect,
    pointer: Pos2,
    dt: f32,
    held: bool,
) -> bool {
    let step = edge_pan_step(canvas, pointer, dt, held);
    if step == Vec2::ZERO {
        return false;
    }
    apply_pan_delta(pan, step);
    true
}

/// `to`, a pan from `from`, held where the last of `extent` would leave the
/// middle of a canvas of `size` points: an edge pan goes on past the sheet far
/// enough to draw there, and then stops. A view further out already stays
/// where it is.
pub fn held_at_extent(
    from: (f64, f64),
    to: (f64, f64),
    extent: (f64, f64, f64, f64),
    zoom: f64,
    size: (f64, f64),
) -> (f64, f64) {
    let axis = |from: f64, to: f64, low: f64, high: f64, size: f64| {
        let middle = size * 0.5;
        if to > from {
            to.min((middle - low * zoom).max(from))
        } else {
            to.max((middle - high * zoom).min(from))
        }
    };
    (
        axis(from.0, to.0, extent.0, extent.2, size.0),
        axis(from.1, to.1, extent.1, extent.3, size.1),
    )
}

/// One frame of wheel travel, in canonical points, and the modifiers held
/// while it happened.
struct WheelTravel {
    /// A wheel's notches.
    delta: Vec2,
    /// A trackpad's two fingers, which drag the drawing.
    glide: Vec2,
    /// A trackpad pinch, as a zoom factor: 1 for none.
    pinch: f32,
    shift: bool,
    /// Ctrl, or Command on a Mac.
    zoom_modifier: bool,
}

/// Reports further apart than this, in seconds, begin a new scroll stroke.
const SCROLL_STROKE_GAP: f64 = 0.3;
/// The least travel, in points, that a browser reports for one mouse wheel
/// notch: 100 a notch at Windows' three lines, 33 at one line.
const WHEEL_NOTCH_MIN_POINTS: f32 = 30.0;

/// Whether the scroll stroke under way is two fingers on a touch surface or
/// a mouse wheel. A browser reports a mouse's notches by the point, just as
/// it reports a trackpad, and without the start and end of a gesture, so the
/// unit alone cannot tell them apart. A stroke is judged by how it begins: a
/// wheel's first report is a whole notch along one axis, while fingers set
/// off from rest. A native trackpad also reports when a gesture starts and
/// ends, which settles it.
///
/// Windows and X11 report both by the line. A wheel turns by whole notches,
/// or by the whole steps a finer one divides them into; fingers send
/// whatever they moved, so a report that is no whole step is a glide, and
/// so is the rest of its stroke.
#[derive(Debug, Clone, Copy, Default)]
struct ScrollStroke {
    glide: bool,
    /// Between a touch surface's start and end reports.
    touching: bool,
    last: Option<f64>,
}

impl ScrollStroke {
    /// Whether a report at `time` glides rather than turns the wheel.
    fn glides(&mut self, unit: MouseWheelUnit, phase: TouchPhase, delta: Vec2, time: f64) -> bool {
        let fresh = self.last.is_none_or(|last| time - last > SCROLL_STROKE_GAP);
        self.last = Some(time);
        match phase {
            TouchPhase::Start => {
                self.touching = true;
                self.glide = true;
            }
            TouchPhase::End | TouchPhase::Cancel => {
                self.touching = false;
                self.glide = true;
            }
            TouchPhase::Move if self.touching => {}
            TouchPhase::Move => match unit {
                MouseWheelUnit::Point if fresh => self.glide = !is_wheel_notch(delta),
                MouseWheelUnit::Point => {}
                MouseWheelUnit::Line => {
                    self.glide = (self.glide && !fresh) || !is_wheel_steps(delta);
                }
                MouseWheelUnit::Page => self.glide = false,
            },
        }
        self.glide
    }
}

fn is_wheel_notch(delta: Vec2) -> bool {
    let (x, y) = (delta.x.abs(), delta.y.abs());
    (x == 0.0) != (y == 0.0) && x.max(y) >= WHEEL_NOTCH_MIN_POINTS
}

/// Whether a by-the-line report is a whole number of a wheel's steps along
/// each axis. A notch is 120 of the units a wheel counts in, and a finer
/// wheel divides it into steps of 10 or 15 of them, or multiples of these.
fn is_wheel_steps(delta: Vec2) -> bool {
    let whole = |lines: f32| {
        let units = lines * 120.0;
        [10.0, 15.0].into_iter().any(|step| {
            let steps = units / step;
            (steps - steps.round()).abs() < 1e-3
        })
    };
    whole(delta.x) && whole(delta.y)
}

fn raw_wheel_navigation_delta(ui: &Ui) -> WheelTravel {
    let id = egui::Id::new("rspice-canvas-scroll-stroke");
    let mut stroke = ui
        .ctx()
        .data(|data| data.get_temp::<ScrollStroke>(id))
        .unwrap_or_default();
    let travel = ui.input(|input| wheel_travel(input, &mut stroke));
    ui.ctx().data_mut(|data| data.insert_temp(id, stroke));
    travel
}

fn wheel_travel(input: &egui::InputState, stroke: &mut ScrollStroke) -> WheelTravel {
    let mut travel = WheelTravel {
        delta: Vec2::ZERO,
        glide: Vec2::ZERO,
        pinch: 1.0,
        shift: input.modifiers.shift,
        zoom_modifier: input.modifiers.command || input.modifiers.ctrl,
    };
    for event in &input.raw.events {
        let (unit, delta, phase, modifiers) = match event {
            Event::MouseWheel {
                unit,
                delta,
                phase,
                modifiers,
            } => (*unit, *delta, *phase, modifiers),
            Event::Zoom(factor) => {
                travel.pinch *= factor;
                continue;
            }
            _ => continue,
        };
        let glides = stroke.glides(unit, phase, delta, input.time);
        if phase != TouchPhase::Move {
            continue;
        }
        travel.shift |= modifiers.shift;
        travel.zoom_modifier |= modifiers.command || modifiers.ctrl;
        if glides {
            travel.glide += match unit {
                MouseWheelUnit::Point => delta,
                _ => delta * WHEEL_ZOOM_LINE_POINTS,
            };
        } else {
            travel.delta.x += canonical_wheel_points(unit, delta.x);
            travel.delta.y += canonical_wheel_points(unit, delta.y);
        }
    }
    travel
}

fn canonical_wheel_points(unit: MouseWheelUnit, delta: f32) -> f32 {
    let points = match unit {
        MouseWheelUnit::Point => delta,
        MouseWheelUnit::Line => delta * WHEEL_ZOOM_LINE_POINTS,
        MouseWheelUnit::Page => delta.signum() * WHEEL_ZOOM_PAGE_POINTS,
    };
    points.clamp(
        -WHEEL_ZOOM_MAX_DELTA_PER_EVENT,
        WHEEL_ZOOM_MAX_DELTA_PER_EVENT,
    )
}

fn apply_horizontal_scroll_pan(pan: &mut (f64, f64), delta: f32) {
    pan.0 += f64::from(delta);
}

fn apply_pan_delta(pan: &mut (f64, f64), delta: Vec2) {
    pan.0 += delta.x as f64;
    pan.1 += delta.y as f64;
}

/// Scale the zoom by `zoom_factor`, keeping the world point under
/// `focus_pos` where it is on screen.
pub fn apply_zoom_about(
    zoom: &mut f64,
    pan: &mut (f64, f64),
    available: Rect,
    focus_pos: Pos2,
    zoom_factor: f64,
    min_zoom: f64,
) {
    if !zoom_factor.is_finite() || zoom_factor <= 0.0 {
        return;
    }
    let target = *zoom * zoom_factor;
    let focus = (
        f64::from(focus_pos.x) - f64::from(available.min.x),
        f64::from(focus_pos.y) - f64::from(available.min.y),
    );
    zoom_to_about(zoom, pan, focus, target, min_zoom);
}

/// Where a command's zoom pivots on `canvas`: the pointer, in pixels from the
/// canvas's top-left corner, while it rests over the canvas. A key pressed
/// over a detail keeps that detail under the pointer, as the wheel does; a
/// toolbar button or a menu row chosen with the pointer elsewhere leaves
/// `None`, and the zoom pivots on the middle.
pub fn command_zoom_pivot(ui: &Ui, canvas: Rect) -> Option<(f64, f64)> {
    let pointer = ui.ctx().pointer_hover_pos()?;
    ui.rect_contains_pointer(canvas).then(|| {
        (
            f64::from(pointer.x - canvas.min.x),
            f64::from(pointer.y - canvas.min.y),
        )
    })
}

/// Carry out a [`ZoomRequest::By`] or [`ZoomRequest::To`] about `pivot` (from
/// [`command_zoom_pivot`]), or about the middle of a canvas `canvas_size`
/// pixels across when there is none. A [`ZoomRequest::Frame`] needs the fit
/// policy the caller owns and is left to it.
pub fn apply_zoom_request(
    zoom: &mut f64,
    pan: &mut (f64, f64),
    canvas_size: (f64, f64),
    pivot: Option<(f64, f64)>,
    request: ZoomRequest,
    min_zoom: f64,
) {
    let target = match request {
        ZoomRequest::By(factor) if factor.is_finite() && factor > 0.0 => *zoom * factor,
        ZoomRequest::To(target) if target.is_finite() && target > 0.0 => target,
        ZoomRequest::By(_) | ZoomRequest::To(_) | ZoomRequest::Frame(_) => return,
    };
    let focus = pivot.unwrap_or((canvas_size.0 * 0.5, canvas_size.1 * 0.5));
    zoom_to_about(zoom, pan, focus, target, min_zoom);
}

/// Set the zoom to `target`, clamped to the range, keeping the world point
/// at `focus` (canvas pixels from its top-left corner) where it is.
fn zoom_to_about(
    zoom: &mut f64,
    pan: &mut (f64, f64),
    focus: (f64, f64),
    target: f64,
    min_zoom: f64,
) {
    let floor = if min_zoom.is_finite() && min_zoom > 0.0 {
        min_zoom.min(SCHEMATIC_ZOOM_MAX)
    } else {
        SCHEMATIC_ZOOM_MIN
    };
    let old_zoom = *zoom;
    let new_zoom = target.clamp(floor, SCHEMATIC_ZOOM_MAX);

    let focus_schematic_x = (focus.0 - pan.0) / old_zoom;
    let focus_schematic_y = (focus.1 - pan.1) / old_zoom;

    *zoom = new_zoom;
    pan.0 = focus.0 - focus_schematic_x * new_zoom;
    pan.1 = focus.1 - focus_schematic_y * new_zoom;
}

/// How many earlier views a canvas keeps for Zoom previous.
pub const VIEW_HISTORY_DEPTH: usize = 16;

/// Seconds without a change of view that end one gesture: the frames of a
/// wheel burst or a drag are one step back, not dozens.
pub const VIEW_GESTURE_GAP_SECONDS: f64 = 0.5;

/// The views a canvas showed before the one it shows, newest last, so Zoom
/// previous can step back through them. `V` is the canvas's own camera: a
/// drawing's zoom and pan, or the windows a waveform sheet's panes show.
///
/// The canvas reports the view each frame ends on. The first change after a
/// pause keeps the view it left; the changes that follow it closely are the
/// same gesture and keep nothing.
///
/// A canvas that pages through a document, as a schematic pages through its
/// sheets, names the page `P` each frame shows: each page keeps its own
/// views, so stepping back never puts one page's camera on another.
#[derive(Debug, Clone)]
pub struct ViewHistory<V, P = ()> {
    earlier: Vec<V>,
    shown: Option<V>,
    last_change: f64,
    page: Option<P>,
    /// The views of the pages shown before, each kept as it was left.
    parked: Vec<ParkedViews<V, P>>,
}

#[derive(Debug, Clone)]
struct ParkedViews<V, P> {
    page: P,
    earlier: Vec<V>,
    shown: Option<V>,
}

impl<V, P> Default for ViewHistory<V, P> {
    fn default() -> Self {
        Self {
            earlier: Vec::new(),
            shown: None,
            last_change: f64::NEG_INFINITY,
            page: None,
            parked: Vec::new(),
        }
    }
}

impl<V: Clone + PartialEq, P: PartialEq> ViewHistory<V, P> {
    /// The view `page` was last shown with; `None` for a page not shown yet.
    pub fn left_at(&self, page: &P) -> Option<&V> {
        if self.page.as_ref() == Some(page) {
            return self.shown.as_ref();
        }
        let mut parked = self.parked.iter();
        parked.find(|parked| parked.page == *page)?.shown.as_ref()
    }

    /// Call the page kept as `from` by another name, `to`. The page shown
    /// takes its views along; one put away leaves a page already kept as `to`
    /// what it has, for that one was shown later.
    pub fn rename_page(&mut self, from: &P, to: P) {
        if self.page.as_ref() == Some(from) {
            self.parked.retain(|parked| parked.page != to);
            self.page = Some(to);
            return;
        }
        let kept = self.left_at(&to).is_some();
        let Some(index) = self.parked.iter().position(|parked| parked.page == *from) else {
            return;
        };
        if kept {
            self.parked.swap_remove(index);
        } else {
            self.parked[index].page = to;
        }
    }

    /// Note that a frame showing page `page` ended on `view`. A page other
    /// than the one noted last puts the views kept so far away with their
    /// page and takes up `page`'s own, as it was left.
    pub fn observe_on(&mut self, page: P, view: V, time: f64) {
        if self.page.as_ref() != Some(&page) {
            let (earlier, shown) = self
                .parked
                .iter()
                .position(|parked| parked.page == page)
                .map(|index| self.parked.swap_remove(index))
                .map_or_else(Default::default, |parked| (parked.earlier, parked.shown));
            let left_earlier = std::mem::replace(&mut self.earlier, earlier);
            let left_shown = std::mem::replace(&mut self.shown, shown);
            if let Some(left) = self.page.replace(page) {
                self.parked.push(ParkedViews {
                    page: left,
                    earlier: left_earlier,
                    shown: left_shown,
                });
            }
            // Turning the page is not part of the gesture before it.
            self.last_change = f64::NEG_INFINITY;
        }
        self.observe(view, time);
    }
}

impl<V: Clone + PartialEq, P> ViewHistory<V, P> {
    /// Note that a frame at `time` seconds ended on `view`.
    pub fn observe(&mut self, view: V, time: f64) {
        if self.shown.as_ref() == Some(&view) {
            return;
        }
        if let Some(shown) = self.shown.take() {
            let new_gesture =
                !(time - self.last_change < VIEW_GESTURE_GAP_SECONDS && time >= self.last_change);
            if new_gesture && self.earlier.last() != Some(&shown) {
                if self.earlier.len() == VIEW_HISTORY_DEPTH {
                    self.earlier.remove(0);
                }
                self.earlier.push(shown);
            }
            self.last_change = time;
        }
        self.shown = Some(view);
    }

    /// Every view kept, the one shown among them, for a change of what the
    /// canvas calls the things its views name.
    pub fn views_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.earlier.iter_mut().chain(&mut self.shown).chain(
            self.parked
                .iter_mut()
                .flat_map(|parked| parked.earlier.iter_mut().chain(&mut parked.shown)),
        )
    }

    /// Whether there is an earlier view to go back to.
    pub fn can_step_back(&self) -> bool {
        !self.earlier.is_empty()
    }

    /// The view before the one shown, taken off the history: the canvas
    /// shows it next, and the next change starts a gesture of its own.
    pub fn step_back(&mut self) -> Option<V> {
        let view = self.earlier.pop()?;
        self.shown = Some(view.clone());
        self.last_change = f64::NEG_INFINITY;
        Some(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2};
    use rspice_ui_kit::raster::HeadlessContext as _;

    #[test]
    fn view_history_keeps_the_view_each_gesture_left() {
        let mut history = ViewHistory::<i32>::default();
        history.observe(1, 0.0);
        assert!(!history.can_step_back());
        // A wheel burst: one gesture, one step back.
        history.observe(2, 1.0);
        history.observe(3, 1.1);
        history.observe(4, 1.2);
        // A pause, then a fit.
        history.observe(9, 3.0);
        assert_eq!(history.step_back(), Some(4));
        // Stepping back is not a change of its own.
        history.observe(4, 3.1);
        assert_eq!(history.step_back(), Some(1));
        assert_eq!(history.step_back(), None);
        // A change after stepping back keeps the view it left.
        history.observe(1, 3.2);
        history.observe(5, 3.3);
        assert_eq!(history.step_back(), Some(1));
    }

    #[test]
    fn view_history_keeps_each_page_s_own_views() {
        let mut history = ViewHistory::default();
        history.observe_on('a', 1, 0.0);
        history.observe_on('a', 2, 1.0);
        // Another page shows its own first view: nothing to step back to.
        history.observe_on('b', 7, 2.0);
        assert!(!history.can_step_back());
        history.observe_on('b', 8, 3.0);
        let left = ['a', 'b', 'c'].map(|page| history.left_at(&page).copied());
        assert_eq!(left, [Some(2), Some(8), None], "as each page was left");
        assert_eq!(history.step_back(), Some(7));
        // Back on the first page, its framing is a change from where it
        // was left, and the views before that follow.
        history.observe_on('a', 3, 4.0);
        assert_eq!(history.step_back(), Some(2));
        assert_eq!(history.step_back(), Some(1));
        assert_eq!(history.step_back(), None);
    }

    #[test]
    fn view_history_holds_a_bounded_number_of_views() {
        let mut history = ViewHistory::<i32>::default();
        for view in 0..40 {
            history.observe(view, f64::from(view));
        }
        let mut back = Vec::new();
        while let Some(view) = history.step_back() {
            back.push(view);
        }
        assert_eq!(back.len(), VIEW_HISTORY_DEPTH);
        assert_eq!(back.first(), Some(&38));
    }

    #[test]
    fn pan_delta_moves_viewport_by_screen_delta() {
        let mut pan = (2.0, -3.0);
        apply_pan_delta(&mut pan, vec2(12.5, -4.0));

        assert_eq!(pan, (14.5, -7.0));
    }

    #[test]
    fn zoom_about_screen_position_keeps_world_point_under_focus() {
        let available = Rect::from_min_size(pos2(100.0, 50.0), vec2(400.0, 300.0));
        let focus = pos2(260.0, 180.0);
        let mut zoom = 2.0;
        let mut pan = (20.0, 30.0);

        let before = (
            (focus.x as f64 - available.min.x as f64 - pan.0) / zoom,
            (focus.y as f64 - available.min.y as f64 - pan.1) / zoom,
        );
        apply_zoom_about(
            &mut zoom,
            &mut pan,
            available,
            focus,
            1.5,
            SCHEMATIC_ZOOM_MIN,
        );
        let after = (
            (focus.x as f64 - available.min.x as f64 - pan.0) / zoom,
            (focus.y as f64 - available.min.y as f64 - pan.1) / zoom,
        );

        assert_eq!(zoom, 3.0);
        assert!((before.0 - after.0).abs() < 1e-12);
        assert!((before.1 - after.1).abs() < 1e-12);
    }

    /// The edge pan starts at the band, rises toward the edge, and is capped
    /// there and beyond it (audit G-5).
    #[test]
    fn the_edge_pan_speed_rises_toward_the_edge_and_is_capped() {
        assert_eq!(edge_pan_speed(EDGE_PAN_BAND), 0.0);
        assert_eq!(edge_pan_speed(200.0), 0.0);
        assert_eq!(edge_pan_speed(f32::NAN), 0.0);
        let speeds: Vec<f32> = [23.0, 18.0, 12.0, 6.0, 0.0]
            .into_iter()
            .map(edge_pan_speed)
            .collect();
        assert!(
            speeds.windows(2).all(|pair| pair[0] < pair[1]),
            "{speeds:?}"
        );
        assert_eq!(edge_pan_speed(0.0), EDGE_PAN_MAX_SPEED);
        assert_eq!(edge_pan_speed(-50.0), EDGE_PAN_MAX_SPEED);
        assert_eq!(edge_pan_speed(-f32::INFINITY), EDGE_PAN_MAX_SPEED);
    }

    #[test]
    fn the_edge_pan_moves_the_view_toward_the_edge_the_pointer_is_at() {
        let canvas = Rect::from_min_size(pos2(100.0, 50.0), vec2(400.0, 300.0));
        let dt = 0.1;
        assert_eq!(
            edge_pan_step(canvas, canvas.center(), dt, false),
            Vec2::ZERO
        );
        // Near the right edge the drawing slides left.
        let right = edge_pan_step(canvas, pos2(495.0, 200.0), dt, false);
        assert!(right.x < 0.0 && right.y == 0.0, "{right:?}");
        // Near the top-left corner it slides right and down.
        let corner = edge_pan_step(canvas, pos2(104.0, 52.0), dt, false);
        assert!(corner.x > 0.0 && corner.y > 0.0, "{corner:?}");
        // Off the canvas only a held pointer pans, at the cap.
        let outside = pos2(40.0, 200.0);
        assert_eq!(edge_pan_step(canvas, outside, dt, false), Vec2::ZERO);
        assert_eq!(
            edge_pan_step(canvas, outside, dt, true),
            vec2(EDGE_PAN_MAX_SPEED * dt, 0.0)
        );
        // A stalled frame cannot fling the view.
        assert_eq!(
            edge_pan_step(canvas, outside, 5.0, true),
            edge_pan_step(canvas, outside, 0.1, true)
        );
    }

    #[test]
    fn shifted_wheel_changes_horizontal_pan_only() {
        let mut pan = (4.0, -8.0);
        apply_horizontal_scroll_pan(&mut pan, 12.5);
        assert_eq!(pan, (16.5, -8.0));
    }

    #[test]
    fn wheel_zoom_is_continuous_bounded_and_reversible() {
        let shipped = CanvasNavigation::default();
        assert_eq!(shipped.wheel_zoom_factor(0.0), 1.0);

        let notch_in = shipped.wheel_zoom_factor(120.0);
        let notch_out = shipped.wheel_zoom_factor(-120.0);
        assert!(
            (1.08..1.082).contains(&notch_in),
            "one wheel notch should be a controlled step, got {notch_in}"
        );
        assert!((notch_in * notch_out - 1.0).abs() < 1e-12);

        let small_delta = shipped.wheel_zoom_factor(1.0);
        assert!(
            (1.0..1.001).contains(&small_delta),
            "precision scrolling should remain proportional, got {small_delta}"
        );
    }

    /// Inverting the wheel turns one notch in into one notch out, and the
    /// rate scales the step without changing its direction.
    #[test]
    fn the_wheel_zoom_follows_the_chosen_direction_and_rate() {
        let shipped = CanvasNavigation::default();
        let inverted = CanvasNavigation {
            invert_zoom: true,
            ..shipped
        };
        assert!(
            (inverted.wheel_zoom_factor(120.0) - shipped.wheel_zoom_factor(-120.0)).abs() < 1e-12
        );
        let fast = CanvasNavigation {
            zoom_rate: 2.0,
            ..shipped
        };
        let one = shipped.wheel_zoom_factor(120.0);
        assert!((fast.wheel_zoom_factor(120.0) - one * one).abs() < 1e-12);
    }

    /// Driven through a real frame: with the wheel set to scroll, a plain
    /// wheel moves the view and leaves the zoom alone, and Ctrl+wheel zooms.
    #[test]
    fn a_scrolling_wheel_pans_and_zooms_only_with_ctrl() {
        let scroll = CanvasNavigation {
            wheel: WheelAction::Scroll,
            ..CanvasNavigation::default()
        };
        for (modifiers, expect_zoom) in [
            (egui::Modifiers::NONE, false),
            (egui::Modifiers::CTRL, true),
        ] {
            let (zoom, pan) = wheel_once(scroll, modifiers);
            assert_eq!(zoom != 1.0, expect_zoom, "{modifiers:?}");
            if !expect_zoom {
                assert_eq!(
                    pan,
                    (0.0, f64::from(-WHEEL_ZOOM_LINE_POINTS)),
                    "wheel down shows what is below"
                );
            }
        }
        let (zoom, _) = wheel_once(CanvasNavigation::default(), egui::Modifiers::NONE);
        assert!(zoom < 1.0, "the shipped wheel zooms");
    }

    /// With the wheel zooming, as it ships, two fingers on a trackpad still
    /// drag the drawing and leave the zoom alone, and a pinch zooms.
    #[test]
    fn a_trackpad_pans_with_two_fingers_and_zooms_with_a_pinch() {
        let glide = Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: egui::vec2(12.0, -30.0),
            phase: TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        };
        let (zoom, pan) = navigate_once(CanvasNavigation::default(), egui::Modifiers::NONE, glide);
        assert_eq!((zoom, pan), (1.0, (12.0, -30.0)));
        let (zoom, _) = navigate_once(
            CanvasNavigation::default(),
            egui::Modifiers::NONE,
            Event::Zoom(1.25),
        );
        assert!((zoom - 1.25).abs() < 1e-6, "{zoom}");
    }

    /// A browser reports a mouse wheel's notches by the point, as it does a
    /// trackpad. A notch still zooms, as it ships, and a stroke that set off
    /// as a notch stays a wheel; one that set off small stays a glide, even
    /// when the fingers speed up to a notch's size.
    #[test]
    fn a_browser_wheel_notch_zooms_and_a_trackpad_stroke_still_pans() {
        let point = |x: f32, y: f32| Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: egui::vec2(x, y),
            phase: TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        };
        let shipped = CanvasNavigation::default();
        let (zoom, pan) = navigate_frames(shipped, vec![(0.0, point(0.0, -100.0))]);
        assert!(zoom < 1.0, "a notch zooms out, got {zoom}");
        assert!(pan != (0.0, -100.0), "a notch does not pan");
        let (zoom, _) = navigate_frames(
            shipped,
            vec![(0.0, point(0.0, -100.0)), (0.05, point(0.0, -100.0))],
        );
        assert!(zoom < 0.95, "two notches zoom twice, got {zoom}");

        let (zoom, pan) = navigate_frames(
            shipped,
            vec![(0.0, point(0.0, -4.0)), (0.02, point(0.0, -100.0))],
        );
        assert_eq!(
            (zoom, pan),
            (1.0, (0.0, -104.0)),
            "a stroke that set off small glides"
        );

        // After a pause, a notch is a wheel again.
        let (zoom, _) = navigate_frames(
            shipped,
            vec![(0.0, point(0.0, -4.0)), (1.0, point(0.0, -100.0))],
        );
        assert!(zoom < 1.0, "{zoom}");
    }

    /// Windows and X11 report a wheel and a trackpad alike by the line. A
    /// notch zooms, and so do a finer wheel's part notches; what is no whole
    /// step of a wheel is two fingers, which move the drawing for the rest of
    /// the stroke, and a wheel's sideways step moves it too.
    #[test]
    fn a_wheel_by_the_line_zooms_and_two_fingers_by_the_line_pan() {
        let line = |x: f32, y: f32| Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: egui::vec2(x, y),
            phase: TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        };
        let shipped = CanvasNavigation::default();
        for notch in [-1.0, -3.0, -0.25, -0.125, -10.0 / 120.0] {
            let (zoom, _) = navigate_frames(shipped, vec![(0.0, line(0.0, notch))]);
            assert!(zoom < 1.0, "{notch} of a notch turns the wheel, got {zoom}");
        }

        let points = WHEEL_ZOOM_LINE_POINTS;
        let (across, down) = (4.0 / 120.0, -7.0 / 120.0);
        let (zoom, pan) = navigate_frames(
            shipped,
            vec![
                (0.0, line(across, down)),
                (0.02, line(0.0, -1.0)),
                (0.04, line(0.0, down)),
            ],
        );
        assert_eq!(zoom, 1.0, "two fingers never zoom");
        let expected = (
            f64::from(across * points),
            f64::from((2.0 * down - 1.0) * points),
        );
        assert!((pan.0 - expected.0).abs() < 1e-3 && (pan.1 - expected.1).abs() < 1e-3);

        // After a pause, a notch is a wheel again.
        let (zoom, _) = navigate_frames(
            shipped,
            vec![(0.0, line(0.0, down)), (1.0, line(0.0, -1.0))],
        );
        assert!(zoom < 1.0, "{zoom}");

        let (zoom, pan) = navigate_frames(shipped, vec![(0.0, line(1.0, 0.0))]);
        assert_eq!((zoom, pan), (1.0, (f64::from(points), 0.0)));
    }

    /// A native trackpad reports when a gesture starts; everything until its
    /// end glides, a notch-sized flick included.
    #[test]
    fn a_native_trackpad_gesture_glides_from_its_start_to_its_end() {
        let report = |phase: TouchPhase, y: f32| Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: egui::vec2(0.0, y),
            phase,
            modifiers: egui::Modifiers::NONE,
        };
        let (zoom, pan) = navigate_frames(
            CanvasNavigation::default(),
            vec![
                (0.0, report(TouchPhase::Start, 0.0)),
                (0.5, report(TouchPhase::Move, -120.0)),
                (0.52, report(TouchPhase::End, 0.0)),
            ],
        );
        assert_eq!((zoom, pan), (1.0, (0.0, -120.0)));
    }
    /// A desktop wheel notch, one line, zooms as far as a browser's notch of
    /// 100 points, and far enough to see: about 6 %, where it was 2.6 %.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_desktop_notch_zooms_as_far_as_a_browser_notch() {
        let (desktop, _) = wheel_once(CanvasNavigation::default(), egui::Modifiers::NONE);
        let (browser, _) = navigate_once(
            CanvasNavigation::default(),
            egui::Modifiers::NONE,
            Event::MouseWheel {
                unit: MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -100.0),
                phase: TouchPhase::Move,
                modifiers: egui::Modifiers::NONE,
            },
        );
        assert!((desktop - browser).abs() < 1e-12, "{desktop} vs {browser}");
        assert!(desktop < 0.95, "one notch is a visible step: {desktop}");
    }

    /// One notch of wheel-down over the middle of a canvas, returning the
    /// zoom and pan it leaves behind.
    fn wheel_once(navigation: CanvasNavigation, modifiers: egui::Modifiers) -> (f64, (f64, f64)) {
        let notch = Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: egui::vec2(0.0, -1.0),
            phase: TouchPhase::Move,
            modifiers,
        };
        navigate_once(navigation, modifiers, notch)
    }

    /// `event` over the middle of a canvas, returning the zoom and pan it
    /// leaves behind.
    fn navigate_once(
        navigation: CanvasNavigation,
        modifiers: egui::Modifiers,
        event: Event,
    ) -> (f64, (f64, f64)) {
        navigate(navigation, modifiers, vec![(0.0, event)])
    }

    /// Each `(time, event)` in its own frame over the middle of a canvas.
    fn navigate_frames(
        navigation: CanvasNavigation,
        frames: Vec<(f64, Event)>,
    ) -> (f64, (f64, f64)) {
        navigate(navigation, egui::Modifiers::NONE, frames)
    }

    fn navigate(
        navigation: CanvasNavigation,
        modifiers: egui::Modifiers,
        frames: Vec<(f64, Event)>,
    ) -> (f64, (f64, f64)) {
        let ctx = egui::Context::default();
        let canvas = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 300.0));
        let mut zoom = 1.0;
        let mut pan = (0.0, 0.0);
        let hover = (-1.0, Event::PointerMoved(canvas.center()));
        for (time, event) in std::iter::once(hover).chain(frames) {
            let _ = ctx.run_headless(
                egui::RawInput {
                    screen_rect: Some(canvas),
                    events: vec![egui::Event::ModifiersChanged(modifiers), event],
                    time: Some(10.0 + time),
                    ..Default::default()
                },
                |ui| {
                    let response = ui.interact(
                        canvas,
                        egui::Id::new("canvas"),
                        egui::Sense::click_and_drag(),
                    );
                    handle_viewport_navigation(
                        ui,
                        &response,
                        canvas,
                        &mut zoom,
                        &mut pan,
                        SCHEMATIC_ZOOM_MIN,
                        navigation,
                    );
                },
            );
        }
        (zoom, pan)
    }

    #[test]
    fn raw_wheel_units_are_normalized_once_and_driver_spikes_are_bounded() {
        assert_eq!(canonical_wheel_points(MouseWheelUnit::Point, 1.0), 1.0);
        assert_eq!(
            canonical_wheel_points(MouseWheelUnit::Point, 10_000.0),
            WHEEL_ZOOM_MAX_DELTA_PER_EVENT
        );
        assert_eq!(
            canonical_wheel_points(MouseWheelUnit::Line, 1.0),
            WHEEL_ZOOM_LINE_POINTS
        );
        assert_eq!(
            canonical_wheel_points(MouseWheelUnit::Page, -3.0),
            -WHEEL_ZOOM_PAGE_POINTS
        );
    }

    #[test]
    fn schematic_zoom_uses_the_mockup_twenty_five_to_eight_hundred_percent_contract() {
        let available = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0));
        let focus = available.center();
        let mut pan = (0.0, 0.0);
        let mut zoom = 1.0;

        apply_zoom_about(&mut zoom, &mut pan, available, focus, 100.0, 0.25);
        assert_eq!(zoom, SCHEMATIC_ZOOM_MAX);

        apply_zoom_about(&mut zoom, &mut pan, available, focus, 0.001, 0.25);
        assert_eq!(zoom, SCHEMATIC_ZOOM_MIN);
    }

    /// A sheet too large for the canvas at 25 % lowers the floor to the zoom
    /// that fits it; a sheet that fits leaves the floor at 25 %.
    #[test]
    fn the_zoom_floor_is_the_lower_of_a_quarter_and_the_sheet_fit() {
        assert_eq!(zoom_floor(0.1), 0.1);
        assert_eq!(zoom_floor(0.6), SCHEMATIC_ZOOM_MIN);
        assert_eq!(zoom_floor(f64::NAN), SCHEMATIC_ZOOM_MIN);

        let available = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0));
        let mut pan = (0.0, 0.0);
        let mut zoom = 0.25;
        apply_zoom_about(
            &mut zoom,
            &mut pan,
            available,
            available.center(),
            0.001,
            0.1,
        );
        assert_eq!(zoom, 0.1);
    }

    /// A command's zoom pivots on the middle of the canvas.
    #[test]
    fn a_zoom_request_keeps_the_middle_of_the_canvas_in_place() {
        let world_at_centre =
            |zoom: f64, pan: (f64, f64)| ((200.0 - pan.0) / zoom, (150.0 - pan.1) / zoom);
        let mut zoom = 0.5;
        let mut pan = (-800.0, 40.0);
        let before = world_at_centre(zoom, pan);
        for request in [
            ZoomRequest::By(1.2),
            ZoomRequest::To(1.0),
            ZoomRequest::By(0.5),
        ] {
            apply_zoom_request(&mut zoom, &mut pan, (400.0, 300.0), None, request, 0.25);
            let after = world_at_centre(zoom, pan);
            assert!((after.0 - before.0).abs() < 1e-9 && (after.1 - before.1).abs() < 1e-9);
        }
        assert_eq!(zoom, 0.5);
    }

    /// With the pointer over the canvas, a command's zoom keeps the detail
    /// under the pointer where it is.
    #[test]
    fn a_zoom_request_with_a_pivot_keeps_the_point_under_it_in_place() {
        let pivot = (310.0, 45.0);
        let world_at_pivot =
            |zoom: f64, pan: (f64, f64)| ((pivot.0 - pan.0) / zoom, (pivot.1 - pan.1) / zoom);
        let mut zoom = 0.5;
        let mut pan = (-800.0, 40.0);
        let before = world_at_pivot(zoom, pan);
        for request in [
            ZoomRequest::By(1.2),
            ZoomRequest::To(2.0),
            ZoomRequest::By(0.5),
        ] {
            apply_zoom_request(
                &mut zoom,
                &mut pan,
                (400.0, 300.0),
                Some(pivot),
                request,
                0.25,
            );
            let after = world_at_pivot(zoom, pan);
            assert!((after.0 - before.0).abs() < 1e-9 && (after.1 - before.1).abs() < 1e-9);
        }
        assert_eq!(zoom, 1.0);
    }
}
