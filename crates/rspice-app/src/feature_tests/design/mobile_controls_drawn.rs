//! The mobile canvas controls drawn through a whole application.

use super::mobile_controls::strip_cx;
use crate::workbench::RSpiceApp;
use egui::{Context, Event, Pos2, RawInput, Rect, TouchPhase, Vec2};
use rspice_app_design::schematic::view::mobile_controls::{operation_live, show};
use rspice_app_design::workbench::app::dialogs::selection::commands::duplicate_schematic_selection_at;
use rspice_app_state::state::{ComponentType, Point, SchematicState, Tool};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_ui_kit::raster::HeadlessContext as _;

/// A Design workspace under a finger: the canvas and the strip, drawn as the
/// design surface draws them.
struct Finger {
    ctx: Context,
    app: RSpiceApp,
    canvas: Rect,
    size: Vec2,
    time: f64,
    /// What the last frame named for a screen reader, and where.
    named: Vec<(String, Rect)>,
    /// A modal dialog is open over the canvas, shown before the strip.
    modal: bool,
    /// What the last frame painted.
    painted: Vec<egui::epaint::ClippedShape>,
}

impl Finger {
    fn new(size: Vec2) -> Self {
        let ctx = Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut app = RSpiceApp::test_instance();
        app.state.open_project_session();
        app.state.workbench.activate(Workspace::Design);
        app.state.model.schematic = SchematicState::default();
        app.state.model.schematic.session.editor.needs_fit = false;
        app.state
            .model
            .schematic
            .session
            .editor
            .needs_drawing_sheet_fit = false;
        app.state.model.schematic.clear_undo_history();
        app.state.model.schematic.session.is_dirty = false;
        app.state.sync_active_schematic_to_workspace();
        let mut finger = Self {
            ctx,
            app,
            canvas: Rect::NOTHING,
            size,
            time: 0.0,
            named: Vec::new(),
            modal: false,
            painted: Vec::new(),
        };
        finger.frame(Vec::new());
        finger
    }

    /// A resistor placed at `at`, committed as its own undo step.
    fn resistor(&mut self, at: Point) -> u64 {
        let id = self
            .app
            .state
            .model
            .schematic
            .add_component(ComponentType::Resistor, at);
        self.app.state.model.schematic.clear_undo_history();
        self.app.state.sync_active_schematic_to_workspace();
        id
    }

    fn frame(&mut self, events: Vec<Event>) {
        self.frame_after(0.02, events);
    }

    fn frame_after(&mut self, seconds: f64, events: Vec<Event>) {
        self.time += seconds;
        let Self {
            ctx,
            app,
            canvas,
            size,
            time,
            named,
            modal,
            painted,
        } = self;
        // The application's input hook first, as the platform loop runs it.
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, *size)),
            events,
            focused: true,
            time: Some(*time),
            ..Default::default()
        };
        eframe::App::raw_input_hook(app, ctx, &mut input);
        let output = ctx.run_headless(input, |ui| {
            app.state.reconcile_schematic_drag(ui.ctx(), false);
            *canvas = ui.available_rect_before_wrap();
            rspice_app_design::schematic::view::render_schematic_view(
                ui,
                &mut app.state.canvas_frame(),
                app.symbol_library.as_ref(),
            );
            if *modal {
                egui::Modal::new(egui::Id::new("dialog-over-the-strip"))
                    .show(ui.ctx(), |ui| ui.label("A dialog"));
            }
            show(&ui.ctx().clone(), &mut strip_cx(app), *canvas);
            app.after_contribution();
            app.state.reconcile_schematic_drag(ui.ctx(), true);
        });
        *painted = output.shapes;
        named.clear();
        for (_, node) in output
            .platform_output
            .accesskit_update
            .into_iter()
            .flat_map(|update| update.nodes)
        {
            if let (Some(name), Some(bounds)) = (node.label(), node.bounds()) {
                named.push((
                    name.to_owned(),
                    Rect::from_min_max(
                        egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                        egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                    ),
                ));
            }
        }
    }

    /// Where the last frame drew `name`.
    fn find(&self, name: &str) -> Option<Rect> {
        self.named
            .iter()
            .find(|(candidate, _)| candidate == name)
            .map(|(_, rect)| *rect)
    }

    /// The screen point over the world point `at` (the camera sits at zoom
    /// 1 and no pan until a gesture moves it).
    fn screen(&self, at: Point) -> Pos2 {
        let editor = &self.app.state.model.schematic.session.editor;
        self.canvas.min
            + egui::vec2(
                (editor.pan.0 + f64::from(at.x) * editor.zoom) as f32,
                (editor.pan.1 + f64::from(at.y) * editor.zoom) as f32,
            )
    }

    fn touch(phase: TouchPhase, pos: Pos2) -> Event {
        Self::touch_id(1, phase, pos)
    }

    fn touch_id(id: u64, phase: TouchPhase, pos: Pos2) -> Event {
        Event::Touch {
            device_id: egui::TouchDeviceId(1),
            id: egui::TouchId(id),
            phase,
            pos,
            force: None,
        }
    }

    /// Two fingers land at `a` and `b`, move to `a2` and `b2` in four steps,
    /// and lift. The platform drives the pointer from the first finger only.
    fn pinch(&mut self, (a, b): (Pos2, Pos2), (a2, b2): (Pos2, Pos2)) {
        self.down(a);
        self.frame(vec![Self::touch_id(2, TouchPhase::Start, b)]);
        for step in 1..=4 {
            let t = step as f32 / 4.0;
            let (at, bt) = (a + (a2 - a) * t, b + (b2 - b) * t);
            self.frame(vec![
                Self::touch(TouchPhase::Move, at),
                Self::touch_id(2, TouchPhase::Move, bt),
                Event::PointerMoved(at),
            ]);
        }
        self.frame(vec![Self::touch_id(2, TouchPhase::End, b2)]);
        self.up(a2);
        self.frame(Vec::new());
    }

    /// A finger lands at `pos`: the touch, and the primary pointer the
    /// platform drives from it.
    fn down(&mut self, pos: Pos2) {
        self.frame(vec![
            Self::touch(TouchPhase::Start, pos),
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
    }

    fn up(&mut self, pos: Pos2) {
        self.frame(vec![
            Self::touch(TouchPhase::End, pos),
            Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
            Event::PointerGone,
        ]);
    }

    fn tap(&mut self, pos: Pos2) {
        self.down(pos);
        self.up(pos);
        self.frame(Vec::new());
    }

    /// Tap what the last frame named `name`: a strip button or a menu row.
    fn press(&mut self, name: &str) {
        let at = self
            .find(name)
            .unwrap_or_else(|| panic!("no {name:?} on screen: {:?}", self.named))
            .center();
        self.tap(at);
    }

    fn slide(&mut self, pos: Pos2) {
        self.frame(vec![
            Self::touch(TouchPhase::Move, pos),
            Event::PointerMoved(pos),
        ]);
    }

    /// One finger from `from` to `to` in four steps, then lifted.
    fn drag(&mut self, from: Pos2, to: Pos2) {
        self.down(from);
        for step in 1..=4 {
            self.slide(from + (to - from) * (step as f32 / 4.0));
        }
        self.up(to);
        self.frame(Vec::new());
    }

    /// Where the last frame painted the placement ghost, which strokes in
    /// the held-back selection colour: the bounds of its strokes.
    fn ghost(&self) -> Option<Rect> {
        use egui::epaint::{ColorMode, Shape};
        let ink = rspice_ui_kit::tokens::Tokens::get(&self.ctx)
            .color
            .canvas_select
            .gamma_multiply(0.85);
        fn walk(shape: &Shape, ink: egui::Color32, out: &mut Rect) {
            let stroked = match shape {
                Shape::Vec(shapes) => {
                    for shape in shapes {
                        walk(shape, ink, out);
                    }
                    false
                }
                Shape::LineSegment { stroke, .. } => stroke.color == ink,
                Shape::Path(path) => path.stroke.color == ColorMode::Solid(ink),
                Shape::Circle(circle) => circle.stroke.color == ink,
                Shape::Rect(rect) => rect.stroke.color == ink,
                _ => false,
            };
            if stroked {
                *out = out.union(shape.visual_bounding_rect());
            }
        }
        let mut bounds = Rect::NOTHING;
        for clipped in &self.painted {
            walk(&clipped.shape, ink, &mut bounds);
        }
        bounds.is_positive().then_some(bounds)
    }

    /// A finger held still past egui's long-press time, then lifted: the
    /// canvas menu opens.
    fn long_press(&mut self, pos: Pos2) {
        self.down(pos);
        self.frame_after(0.9, vec![Self::touch(TouchPhase::Move, pos)]);
        self.up(pos);
        self.frame(Vec::new());
    }

    /// A touch that lands and lifts with no tap, as a palm brushing the
    /// screen does: the canvas is in touch mode and nothing is clicked.
    fn wake(&mut self) {
        let corner = self.canvas.left_top() + egui::vec2(4.0, 4.0);
        self.frame(vec![
            Self::touch(TouchPhase::Start, corner),
            Self::touch(TouchPhase::End, corner),
        ]);
        self.frame(Vec::new());
    }

    /// Scroll the open canvas menu with a finger until the row named
    /// `name` is inside it.
    fn reveal(&mut self, name: &str) {
        for _ in 0..12 {
            let menu = self
                .find("Schematic selection")
                .expect("the canvas menu is open");
            let row = self
                .find(name)
                .unwrap_or_else(|| panic!("no {name:?} in the menu: {:?}", self.named));
            if menu.contains_rect(row) {
                return;
            }
            let from = menu.center();
            let travel = if row.bottom() > menu.bottom() {
                -120.0
            } else {
                120.0
            };
            self.drag(from, from + egui::vec2(0.0, travel));
        }
        panic!("{name:?} never scrolled into the menu");
    }

    fn pan(&self) -> (f64, f64) {
        self.app.state.model.schematic.session.editor.pan
    }

    fn selection(&self) -> &rspice_design::schematic::selection::Selection {
        &self.app.state.model.schematic.session.editor.selection
    }
}

/// G-12: a landscape iPad is 1180 pt wide, so the old 620 px breakpoint
/// gave a tablet no touch controls at all. Touch input, not width, decides;
/// a mouse hides the strip at any width.
#[test]
fn the_strip_follows_touch_input_at_every_width() {
    for size in [
        Vec2::new(1180.0, 820.0),
        Vec2::new(1024.0, 768.0),
        Vec2::new(390.0, 844.0),
    ] {
        let mut finger = Finger::new(size);
        assert!(finger.find("Touch editing controls").is_none(), "{size:?}");
        let middle = finger.canvas.center();
        finger.tap(middle);
        assert!(
            finger.find("Touch editing controls").is_some(),
            "a touch at {size:?} shows the strip"
        );
        finger.frame(vec![Event::PointerMoved(middle + egui::vec2(5.0, 5.0))]);
        assert!(
            finger.find("Touch editing controls").is_none(),
            "a mouse at {size:?} hides it"
        );
    }
}

/// Each command button runs the product command a key would.
#[test]
fn the_strip_buttons_run_the_canvas_commands() {
    let mut finger = Finger::new(Vec2::new(1024.0, 768.0));
    let id = finger.resistor(Point::new(200, 200));
    finger.tap(finger.screen(Point::new(200, 200)));
    assert!(
        finger
            .app
            .state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_component(id)
    );
    let pose = |finger: &Finger| {
        let part = &finger.app.state.model.schematic.document().components[0];
        (part.rotation, part.mirror_h, part.mirror_v)
    };
    let (before, ..) = pose(&finger);

    finger.press("Rotate clockwise");
    assert_eq!(
        pose(&finger).0,
        before.rotate_cw(),
        "Rotate turns the selection"
    );
    let turned = pose(&finger);
    finger.press("Mirror about vertical axis");
    let mirrored = pose(&finger);
    assert_ne!(mirrored, turned, "Mirror flips it");
    finger.press("Undo");
    assert_eq!(pose(&finger), turned, "Undo takes the flip back");
    finger.press("Redo");
    assert_eq!(pose(&finger), mirrored, "Redo puts it back");

    finger.app.state.model.schematic.session.editor.zoom = 6.0;
    finger.frame(Vec::new());
    finger.press("Fit drawing sheet");
    assert!(
        finger.app.state.model.schematic.session.editor.zoom < 6.0,
        "Fit frames the sheet"
    );
}

/// A modal dialog stays over the strip even when the strip shows after it,
/// as it does on the first touch after a restore: a press where a strip
/// button is goes to the dialog, and the canvas is left alone.
#[test]
fn a_modal_dialog_stays_over_the_strip() {
    let mut finger = Finger::new(Vec2::new(820.0, 1180.0));
    finger.modal = true;
    finger.frame(Vec::new());
    finger.wake();
    let fit = finger
        .find("Fit drawing sheet")
        .expect("a touch shows the strip under the dialog");
    finger.app.state.model.schematic.session.editor.zoom = 6.0;
    finger.frame(Vec::new());
    finger.tap(fit.center());
    assert_eq!(
        finger.app.state.model.schematic.session.editor.zoom, 6.0,
        "the press went to the dialog, not to Fit"
    );
}

/// Cancel is offered only while there is something to cancel, and it
/// cancels it: here, a wire tool's route under way.
#[test]
fn cancel_is_live_only_while_an_operation_is() {
    let mut finger = Finger::new(Vec2::new(1024.0, 768.0));
    finger.tap(finger.canvas.center());
    assert!(!operation_live(&finger.app.state.canvas_facts()));
    finger
        .app
        .state
        .model
        .schematic
        .arm_tool(rspice_app_state::state::Tool::Wire);
    assert!(
        operation_live(&finger.app.state.canvas_facts()),
        "an armed drawing tool is live"
    );
    finger.frame(Vec::new());
    finger.press("Cancel");
    assert_eq!(
        finger.app.state.model.schematic.session.editor.tool,
        rspice_app_state::state::Tool::Select,
        "Cancel puts the wire tool down, as Esc does"
    );
    assert!(!operation_live(&finger.app.state.canvas_facts()));
}

/// E-11, R-3: a finger dragged across a part that is not selected pans the
/// sheet and leaves the part where it is. On a dense sheet there is little
/// empty canvas to pan from, and the strip once said "Drag to pan" while
/// this drag moved the part.
#[test]
fn a_finger_drag_on_an_unselected_part_pans_and_leaves_it() {
    let mut finger = Finger::new(Vec2::new(1024.0, 768.0));
    finger.resistor(Point::new(200, 200));
    let from = finger.screen(Point::new(200, 200));
    let before = finger.pan();
    finger.drag(from, from + egui::vec2(120.0, 40.0));

    assert_eq!(
        finger.app.state.model.schematic.document().components[0].pos,
        Point::new(200, 200),
        "the part stays put"
    );
    let after = finger.pan();
    assert_eq!((after.0 - before.0, after.1 - before.1), (120.0, 40.0));
    assert!(finger.selection().is_empty(), "a pan selects nothing");
    assert!(
        !finger.app.state.model.schematic.can_undo(),
        "a pan is no edit"
    );
}

/// A finger on empty canvas pans too; with the box latch on, the same drag
/// draws a selection box instead, as a mouse drag there does.
#[test]
fn a_finger_drag_on_empty_canvas_pans_unless_the_box_latch_is_on() {
    let mut finger = Finger::new(Vec2::new(1024.0, 768.0));
    let id = finger.resistor(Point::new(200, 200));
    let empty = finger.screen(Point::new(400, 400));
    let before = finger.pan();
    finger.drag(empty, empty + egui::vec2(-40.0, 80.0));
    let after = finger.pan();
    assert_eq!((after.0 - before.0, after.1 - before.1), (-40.0, 80.0));
    assert!(finger.selection().is_empty());

    finger.press("Select with a box");
    let still = finger.pan();
    let corner = finger.screen(Point::new(120, 120));
    finger.drag(corner, finger.screen(Point::new(300, 300)));
    assert!(
        finger.selection().has_component(id),
        "the box takes the part"
    );
    assert_eq!(finger.pan(), still, "a box does not pan");
}

/// Only a drag that starts on the selection moves it.
#[test]
fn a_finger_drag_on_the_selection_moves_it() {
    let mut finger = Finger::new(Vec2::new(1024.0, 768.0));
    let id = finger.resistor(Point::new(200, 200));
    let at = finger.screen(Point::new(200, 200));
    finger.tap(at);
    assert!(finger.selection().has_component(id));
    let before = finger.pan();
    finger.drag(at, at + egui::vec2(60.0, 0.0));
    assert_eq!(
        finger.app.state.model.schematic.document().components[0].pos,
        Point::new(260, 200)
    );
    assert_eq!(finger.pan(), before, "a move does not pan");
}

/// A pinch whose first finger lands on the selection zooms and leaves the
/// selection where it was. The first finger's drag carried the selected
/// part while the view zoomed, and the lift landed it as a Move.
#[test]
fn a_pinch_that_starts_on_the_selection_zooms_and_leaves_it() {
    let mut finger = Finger::new(Vec2::new(1024.0, 768.0));
    let id = finger.resistor(Point::new(200, 200));
    let at = finger.screen(Point::new(200, 200));
    finger.tap(at);
    assert!(finger.selection().has_component(id));
    let zoom = finger.app.state.model.schematic.session.editor.zoom;

    finger.pinch(
        (at, at + egui::vec2(120.0, 0.0)),
        (at - egui::vec2(40.0, 0.0), at + egui::vec2(200.0, 0.0)),
    );

    assert_eq!(
        finger.app.state.model.schematic.document().components[0].pos,
        Point::new(200, 200),
        "the part stayed"
    );
    assert!(finger.app.state.model.schematic.session.editor.zoom > zoom * 1.2);
    assert!(
        !finger.app.state.model.schematic.can_undo(),
        "the pinch left no Move to undo"
    );
}

/// A pinch made with one finger resting still, as a thumb rests, zooms and
/// nothing else: held past the long-press time, that finger opens no menu
/// and selects nothing under it.
#[test]
fn a_pinch_with_one_finger_still_opens_no_menu() {
    let mut finger = Finger::new(Vec2::new(1024.0, 768.0));
    finger.resistor(Point::new(300, 200));
    let still = finger.screen(Point::new(300, 200));
    let moving = still + egui::vec2(150.0, 100.0);
    let zoom = finger.app.state.model.schematic.session.editor.zoom;

    finger.down(still);
    finger.frame(vec![Finger::touch_id(2, TouchPhase::Start, moving)]);
    let mut to = moving;
    for _ in 0..10 {
        to += egui::vec2(8.0, 0.0);
        finger.frame_after(
            0.1,
            vec![
                Finger::touch(TouchPhase::Move, still),
                Finger::touch_id(2, TouchPhase::Move, to),
            ],
        );
        assert!(
            finger.find("Schematic selection").is_none(),
            "no menu opened during the pinch"
        );
    }
    finger.frame(vec![Finger::touch_id(2, TouchPhase::End, to)]);
    finger.up(still);
    finger.frame(Vec::new());

    assert!(finger.find("Schematic selection").is_none());
    assert!(finger.selection().is_empty(), "nothing was selected");
    assert!(finger.app.state.model.schematic.session.editor.zoom > zoom * 1.2);
}

/// A long press opens the part's menu beside it, clear of the finger and of
/// the part, so both stay in sight while a row is chosen.
#[test]
fn a_long_press_opens_the_menu_beside_the_part() {
    let mut finger = Finger::new(Vec2::new(1180.0, 820.0));
    finger.resistor(Point::new(300, 200));
    let at = finger.screen(Point::new(300, 200));
    finger.long_press(at);

    let menu = finger
        .find("Schematic selection")
        .expect("the part's menu is open");
    let state = &finger.app.state;
    let (x0, y0, x1, y1) = rspice_app_design::schematic::view::schematic_symbol_context(state)
        .selection_bounds(
            state.model.schematic.document(),
            &state.model.schematic.session.editor.selection,
        )
        .expect("the pressed part is selected");
    let part = Rect::from_two_pos(
        finger.screen(Point::new(x0, y0)),
        finger.screen(Point::new(x1, y1)),
    );
    assert!(!menu.intersects(part), "{menu:?} covers the part {part:?}");
    let fingertip = Rect::from_center_size(at, Vec2::splat(44.0));
    assert!(
        !menu.intersects(fingertip),
        "{menu:?} lies under the finger at {at:?}"
    );
    // As wide as its rows need, up to about the width iPadOS gives a
    // context menu, and inside the window.
    let window = Rect::from_min_size(Pos2::ZERO, Vec2::new(1180.0, 820.0));
    assert!(
        menu.width() <= 280.0,
        "{menu:?} is wider than a context menu"
    );
    assert!(window.contains_rect(menu), "{menu:?} leaves the window");

    // Pressed low on the canvas, the menu is taller than the room below the
    // press, and still stands inside the window, scrolling its rows.
    let mut finger = Finger::new(Vec2::new(1180.0, 820.0));
    let editor = &finger.app.state.model.schematic.session.editor;
    let low_y = (f64::from(finger.canvas.bottom() - 60.0 - finger.canvas.top()) - editor.pan.1)
        / editor.zoom;
    let low = Point::new(300, low_y as i32);
    finger.resistor(low);
    let at = finger.screen(low);
    finger.long_press(at);
    let menu = finger
        .find("Schematic selection")
        .expect("the part's menu is open");
    assert!(
        window.bottom() - at.y < menu.height(),
        "the menu {menu:?} fits below the press at {at:?}"
    );
    assert!(window.contains_rect(menu), "{menu:?} leaves the window");
    assert!(
        !menu.intersects(Rect::from_center_size(at, Vec2::splat(44.0))),
        "{menu:?} lies under the finger at {at:?}"
    );
}

/// With a place or route tool armed, a finger pressed on the canvas, slid
/// to aim where it hid the spot and lifted acts where it lifts, as a part
/// dragged from the shelf drops there. A mouse dragged the same way places
/// nothing: a mouse acts on a click.
#[test]
fn a_finger_slid_to_aim_places_and_routes_where_it_lifts() {
    let mut finger = Finger::new(Vec2::new(1024.0, 768.0));
    finger.wake();
    let parts = |finger: &Finger| {
        finger
            .app
            .state
            .model
            .schematic
            .document()
            .components
            .iter()
            .map(|part| (part.kind, part.pos))
            .collect::<Vec<_>>()
    };
    finger
        .app
        .state
        .model
        .schematic
        .arm_tool(Tool::Place(ComponentType::Resistor));
    finger.frame(Vec::new());
    finger.drag(
        finger.screen(Point::new(200, 200)),
        finger.screen(Point::new(400, 300)),
    );
    assert_eq!(
        parts(&finger),
        vec![(ComponentType::Resistor, Point::new(400, 300))],
        "the part landed where the finger lifted"
    );

    let (from, to) = (
        finger.screen(Point::new(200, 500)),
        finger.screen(Point::new(400, 500)),
    );
    let button = |pos: Pos2, pressed: bool| Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    finger.frame(vec![Event::PointerMoved(from), button(from, true)]);
    for step in 1..=4 {
        finger.frame(vec![Event::PointerMoved(
            from + (to - from) * (step as f32 / 4.0),
        )]);
    }
    finger.frame(vec![button(to, false)]);
    finger.frame(Vec::new());
    assert_eq!(parts(&finger).len(), 1, "a mouse drag placed nothing");

    finger.app.state.model.schematic.arm_tool(Tool::Wire);
    finger.frame(Vec::new());
    finger.tap(finger.screen(Point::new(200, 600)));
    finger.drag(
        finger.screen(Point::new(300, 600)),
        finger.screen(Point::new(400, 600)),
    );
    let route = &finger.app.state.model.schematic.session.editor.wire_drawing;
    assert!(route.active, "the route is still being drawn");
    assert_eq!(
        route.points.last(),
        Some(&Point::new(400, 600)),
        "the lift added the route's vertex: {:?}",
        route.points
    );
}

/// The add latch stands in for Shift: a tap takes an object into the
/// selection or out of it.
#[test]
fn the_add_latch_makes_a_tap_add_or_remove() {
    let mut finger = Finger::new(Vec2::new(1024.0, 768.0));
    let first = finger.resistor(Point::new(200, 200));
    let second = finger.resistor(Point::new(400, 200));
    finger.tap(finger.screen(Point::new(200, 200)));
    finger.press("Add to selection");
    finger.tap(finger.screen(Point::new(400, 200)));
    assert!(finger.selection().has_component(first));
    assert!(finger.selection().has_component(second));
    finger.tap(finger.screen(Point::new(200, 200)));
    assert!(
        !finger.selection().has_component(first),
        "a second tap takes it out"
    );
    assert!(finger.selection().has_component(second));

    finger.press("Add to selection");
    finger.tap(finger.screen(Point::new(200, 200)));
    assert!(finger.selection().has_component(first));
    assert!(
        !finger.selection().has_component(second),
        "unlatched, a tap replaces"
    );
}

/// G-9 on touch: a long press where two parts overlap lists both at the head
/// of the menu. Choosing the one underneath selects it, and the next long
/// press there opens the menu on it, so its commands act on it.
#[test]
fn a_long_press_on_overlapping_parts_offers_each_of_them() {
    let mut finger = Finger::new(Vec2::new(1024.0, 768.0));
    let first = finger.resistor(Point::new(200, 200));
    let second = finger.resistor(Point::new(200, 200));
    let name = |finger: &Finger, id: u64| {
        let part = finger
            .app
            .state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|part| part.id == id)
            .expect("part");
        format!("Instance {}", part.name)
    };
    let at = finger.screen(Point::new(200, 200));
    finger.long_press(at);
    let taken = finger
        .selection()
        .single_component()
        .expect("the long press takes the part on top");
    let under = if taken == first { second } else { first };
    assert!(
        finger.find(&name(&finger, taken)).is_some(),
        "the menu lists the part on top: {:?}",
        finger.named
    );
    finger.press(&name(&finger, under));
    assert_eq!(finger.selection().single_component(), Some(under));

    finger.long_press(at);
    assert_eq!(
        finger.selection().single_component(),
        Some(under),
        "the second long press keeps the chosen part"
    );
    // The menu's row, not the strip's button of the same name.
    let menu = finger
        .find(&name(&finger, under))
        .expect("the menu lists the parts again");
    let rotate = finger
        .named
        .iter()
        .find(|(label, rect)| label == "Rotate clockwise" && rect.min.x == menu.min.x)
        .map(|(_, rect)| *rect)
        .expect("the menu's Rotate row");
    finger.tap(rotate.center());
    let turned: Vec<(u64, bool)> = finger
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .map(|part| (part.id, part.rotation != Default::default()))
        .collect();
    assert!(
        turned.contains(&(under, true)) && turned.contains(&(taken, false)),
        "the menu turned the chosen part and only it: {turned:?}"
    );
}

/// G-1 and G-12: R turns a floating paste or duplicate, and a tablet has no
/// R. The strip's Rotate turns the floating copy, not the part it was copied
/// from, and the copy lands turned.
#[test]
fn the_strip_turns_a_floating_duplicate() {
    let mut finger = Finger::new(Vec2::new(1024.0, 768.0));
    let original = finger.resistor(Point::new(200, 200));
    let state = &mut finger.app.state;
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(original);
    assert!(duplicate_schematic_selection_at(
        state.design.floating_copy_parts(),
        &mut state.model,
        &mut state.workbench,
        Point::new(300, 300)
    ));
    finger.wake();
    finger.press("Rotate clockwise");
    assert!(
        finger.app.state.design.floating_paste.is_some(),
        "the copy still floats"
    );
    assert!(rspice_app_design::workbench::app::dialogs::selection::commands::floating::place_floating_paste(
        &mut finger.app.state.design.floating_paste,
        &mut finger.app.state.model,
        &mut finger.app.state.workbench
    ));
    let components = &finger.app.state.model.schematic.document().components;
    let quarter = rspice_design::schematic::rotation::Rotation::default().rotate_cw();
    let turned: Vec<_> = components
        .iter()
        .map(|part| (part.id == original, part.rotation))
        .collect();
    assert_eq!(
        turned,
        vec![(true, Default::default()), (false, quarter)],
        "only the copy turned"
    );
}

/// G-12: R and M turn the placement ghost, and a tablet has neither key.
/// The strip's Rotate and Mirror turn the ghost while a part is being
/// placed, and the part lands as the ghost showed it.
#[test]
fn the_strip_turns_the_part_being_placed() {
    let mut finger = Finger::new(Vec2::new(1024.0, 768.0));
    finger.wake();
    finger
        .app
        .state
        .model
        .schematic
        .arm_tool(rspice_app_state::state::Tool::Place(
            ComponentType::Resistor,
        ));
    finger.frame(Vec::new());
    finger.press("Rotate clockwise");
    finger.press("Mirror about vertical axis");
    // It flips as it stands: a quarter to the right becomes one to the left.
    let quarter = rspice_design::schematic::rotation::Rotation::default().rotate_ccw();
    assert_eq!(
        finger
            .app
            .state
            .model
            .schematic
            .session
            .editor
            .preview_rotation,
        quarter
    );
    assert!(
        finger
            .app
            .state
            .model
            .schematic
            .session
            .editor
            .preview_mirror_h
    );

    finger.tap(finger.screen(Point::new(300, 200)));
    let part = finger
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .last()
        .expect("the tap placed the part");
    assert_eq!((part.rotation, part.mirror_h), (quarter, true));
}

/// On touch the placement ghost stands where the finger last was, so the
/// strip's Rotate shows the part it turned. A lifted finger leaves no hover,
/// and the ghost was drawn only under a hovering pointer, so Rotate seemed
/// to do nothing until the next tap placed a turned part.
#[test]
fn the_strips_rotate_shows_the_turned_ghost_where_the_finger_last_was() {
    let mut finger = Finger::new(Vec2::new(1024.0, 768.0));
    // The ghost is the part's own artwork, which needs the symbol library.
    finger.app.symbol_library = Some(
        rspice_app_design::schematic::symbols::SymbolLibrary::load_embedded()
            .expect("the built-in artwork loads"),
    );
    finger.wake();
    finger
        .app
        .state
        .model
        .schematic
        .arm_tool(rspice_app_state::state::Tool::Place(
            ComponentType::Resistor,
        ));
    let at = finger.screen(Point::new(300, 200));
    finger.tap(at);
    let upright = finger.ghost().expect("the ghost stands at the last tap");
    assert!(upright.expand(4.0).contains(at), "{upright:?} by {at:?}");

    finger.press("Rotate clockwise");
    let turned = finger.ghost().expect("the turned ghost is drawn");
    assert!(turned.expand(4.0).contains(at), "{turned:?} by {at:?}");
    assert_ne!(
        upright.width() > upright.height(),
        turned.width() > turned.height(),
        "the ghost turned a quarter: {upright:?} then {turned:?}"
    );
}

/// A finger has no Z: the empty canvas's long-press menu arms the zoom box,
/// and the next one-finger drag frames the view.
#[test]
fn a_long_press_on_empty_canvas_arms_the_zoom_box() {
    let mut finger = Finger::new(Vec2::new(1024.0, 768.0));
    finger.long_press(finger.screen(Point::new(400, 300)));
    finger.reveal("Zoom box");
    finger.press("Zoom box");
    assert!(
        finger
            .app
            .state
            .model
            .schematic
            .session
            .editor
            .zoom_box
            .armed
    );
    let zoom = finger.app.state.model.schematic.session.editor.zoom;
    let (from, to) = (
        finger.screen(Point::new(100, 100)),
        finger.screen(Point::new(300, 250)),
    );
    finger.drag(from, to);
    assert!(
        !finger
            .app
            .state
            .model
            .schematic
            .session
            .editor
            .zoom_box
            .armed
    );
    assert!(
        finger.app.state.model.schematic.session.editor.zoom > zoom * 2.0,
        "the box framed the view"
    );
}

/// A phone shows no menu bar, so the Design menu's Arrange submenu is a
/// page of the long-press menu: here, two parts lined up on the left.
#[test]
fn the_long_press_menu_reaches_the_arrange_commands() {
    let mut finger = Finger::new(Vec2::new(1024.0, 768.0));
    let first = finger.resistor(Point::new(200, 200));
    let second = finger.resistor(Point::new(400, 300));
    finger.tap(finger.screen(Point::new(200, 200)));
    finger.press("Add to selection");
    finger.tap(finger.screen(Point::new(400, 300)));
    finger.press("Add to selection");
    assert!(finger.selection().has_component(first) && finger.selection().has_component(second));

    finger.long_press(finger.screen(Point::new(400, 300)));
    finger.press("Arrange");
    assert!(
        finger.find("Back").is_some(),
        "the Arrange page has a way back"
    );
    finger.reveal("Align left");
    finger.press("Align left");
    let left: Vec<i32> = finger
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .map(|part| part.pos.x)
        .collect();
    assert_eq!(left[0], left[1], "both parts line up on the left: {left:?}");
    assert!(
        finger.app.state.model.schematic.can_undo(),
        "one undoable edit"
    );
}
