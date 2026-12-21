//! The schematic under a finger in the browser: each touch as eframe's web
//! backend reports it (the pointer event's pass, then the touch event's),
//! put through the application's input hook, then a whole frame.

use crate::workbench::app::*;
use egui::{Event, Pos2, Rect, TouchPhase, Vec2};
use rspice_app_state::state::{ComponentType, Point, SchematicState};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_ui_kit::raster::HeadlessContext as _;

/// A tablet's browser tab with the schematic open.
struct Tab {
    ctx: egui::Context,
    app: RSpiceApp,
    time: f64,
    canvas: Rect,
    /// The fingers down, in landing order: the first is eframe's primary.
    fingers: Vec<(u64, Pos2)>,
    /// What the last frame named for a screen reader, and where.
    named: Vec<(String, Rect)>,
}

impl Tab {
    fn new() -> Self {
        let ctx = egui::Context::default();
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
        app.state
            .model
            .schematic
            .add_component(ComponentType::Resistor, Point::new(300, 200));
        app.state.model.schematic.clear_undo_history();
        app.state.sync_active_schematic_to_workspace();
        let mut tab = Self {
            ctx,
            app,
            time: 0.0,
            canvas: Rect::NOTHING,
            fingers: Vec::new(),
            named: Vec::new(),
        };
        for _ in 0..3 {
            tab.pass(Vec::new());
        }
        tab
    }

    /// One pass of the browser's event loop: the hook, then the frame.
    fn pass(&mut self, mut events: Vec<Event>) {
        self.time += 0.02;
        crate::workbench::app::browser_touch::rewrite(&self.ctx, &mut events);
        let Self { ctx, app, .. } = self;
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1180.0, 820.0))),
                events,
                focused: true,
                time: Some(self.time),
                ..Default::default()
            },
            |ui| {
                let ctx = ui.ctx().clone();
                let before = FrameSimulationInput::capture(&app.state);
                app.prepare_frame(&ctx);
                app.render_frame_chrome(ui);
                app.render_frame_dialogs(&ctx);
                app.end_frame(&before);
            },
        );
        self.named.clear();
        for (_, node) in output
            .platform_output
            .accesskit_update
            .iter()
            .flat_map(|update| update.nodes.iter())
        {
            if let (Some(name), Some(bounds)) = (node.label(), node.bounds()) {
                self.named.push((
                    name.to_owned(),
                    Rect::from_min_max(
                        egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                        egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                    ),
                ));
            }
        }
        if let Some(canvas) = self.find("Schematic canvas") {
            self.canvas = canvas;
        }
    }

    /// Where the last frame drew `name`.
    fn find(&self, name: &str) -> Option<Rect> {
        self.named
            .iter()
            .find(|(named, _)| named == name)
            .map(|(_, rect)| *rect)
    }

    fn expect(&self, name: &str) -> Rect {
        self.find(name)
            .unwrap_or_else(|| panic!("{name} is not on the screen"))
    }

    /// A touch in a corner, which turns the theme to its touch composition,
    /// as the first touch on a tablet does.
    fn wake(&mut self) {
        let corner = Pos2::new(1178.0, 818.0);
        self.pass(vec![
            Self::touch(9, TouchPhase::Start, corner),
            Self::touch(9, TouchPhase::End, corner),
        ]);
        self.pass(Vec::new());
        self.pass(Vec::new());
    }

    fn touch(id: u64, phase: TouchPhase, pos: Pos2) -> Event {
        Event::Touch {
            device_id: egui::TouchDeviceId(0),
            id: egui::TouchId(id),
            phase,
            pos,
            force: Some(0.0),
        }
    }

    fn button(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// `pointerdown` presses at the finger in a pass of its own; then
    /// `touchstart` presses again at the first finger, with the touch.
    fn land(&mut self, id: u64, at: Pos2) {
        self.pass(vec![Self::button(at, true)]);
        self.fingers.push((id, at));
        let first = self.fingers[0].1;
        self.pass(vec![
            Self::button(first, true),
            Self::touch(id, TouchPhase::Start, at),
        ]);
    }

    /// `touchmove`: the pointer to the first finger, and the finger's touch.
    fn slide(&mut self, id: u64, to: Pos2) {
        if let Some(finger) = self.fingers.iter_mut().find(|(finger, _)| *finger == id) {
            finger.1 = to;
        }
        self.pass(vec![
            Event::PointerMoved(self.fingers[0].1),
            Self::touch(id, TouchPhase::Move, to),
        ]);
    }

    /// `pointerup` releases at the finger in a pass of its own; then
    /// `touchend` releases at the first finger, with the touch.
    fn lift(&mut self, id: u64) {
        let at = self
            .fingers
            .iter()
            .find(|(finger, _)| *finger == id)
            .map(|(_, at)| *at)
            .expect("the finger is down");
        self.pass(vec![Self::button(at, false)]);
        let first = self.fingers[0].1;
        self.pass(vec![
            Self::button(first, false),
            Event::PointerGone,
            Self::touch(id, TouchPhase::End, at),
        ]);
        self.fingers.retain(|(finger, _)| *finger != id);
    }

    fn tap(&mut self, at: Pos2) {
        self.land(1, at);
        self.lift(1);
        self.pass(Vec::new());
        self.pass(Vec::new());
    }

    /// One finger from `from` to `to` in even steps, then lifted.
    fn drag(&mut self, from: Pos2, to: Pos2) {
        self.land(1, from);
        for step in 1..=6 {
            self.slide(1, from + (to - from) * (step as f32 / 6.0));
        }
        self.lift(1);
        for _ in 0..3 {
            self.pass(Vec::new());
        }
    }

    fn pan(&self) -> (f64, f64) {
        self.app.state.model.schematic.session.editor.pan
    }
}

/// A pan that turns into a pinch: the second finger's own press, which the
/// browser reports before its touch, once moved the drawing by the distance
/// between the fingers.
#[test]
fn a_second_finger_landing_mid_pan_leaves_the_drawing_where_it_was() {
    let mut tab = Tab::new();
    let first = tab.canvas.center() + egui::vec2(0.0, 150.0);
    tab.land(1, first);
    let mut at = first;
    for _ in 0..4 {
        at += egui::vec2(10.0, 0.0);
        tab.slide(1, at);
    }
    let panned = tab.pan();
    assert!(panned.0 > 0.0, "one finger panned the drawing: {panned:?}");

    tab.land(2, at + egui::vec2(200.0, -120.0));

    let pan = tab.pan();
    assert!(
        (pan.0 - panned.0).abs() < 1e-6 && (pan.1 - panned.1).abs() < 1e-6,
        "the second finger moved the drawing from {panned:?} to {pan:?}"
    );
}

/// A finger drawn up the Component shelf scrolls it, as every touch list
/// scrolls, and places nothing; drawn sideways out of a part's row onto the
/// canvas, it places that part where it lifts.
#[test]
fn a_finger_scrolls_the_shelf_and_carries_a_part_out_sideways() {
    let mut tab = Tab::new();
    tab.wake();
    tab.tap(tab.expect("Component shelf").center());
    let parts = |tab: &Tab| {
        tab.app
            .state
            .model
            .schematic
            .document()
            .components
            .iter()
            .map(|component| component.kind)
            .collect::<Vec<_>>()
    };
    let placed = parts(&tab);
    // The sources unfolded under the passives, so the list runs past the
    // window and has somewhere to scroll to.
    tab.tap(tab.expect("Sources").center());

    let row = tab.expect("Capacitor");
    tab.drag(row.center(), row.center() - egui::vec2(0.0, 150.0));
    let scrolled = tab.expect("Capacitor");
    assert!(
        scrolled.top() < row.top() - 100.0,
        "the shelf scrolled under the finger: {row:?} -> {scrolled:?}"
    );
    assert_eq!(parts(&tab), placed, "the drag up the shelf placed nothing");

    // The row now under where the finger lifted.
    let from = row.center() - egui::vec2(0.0, 150.0);
    let (name, _) = tab
        .named
        .iter()
        .find(|(_, rect)| rect.contains(from) && rect.height() <= scrolled.height())
        .cloned()
        .expect("a part's row under the finger");
    tab.drag(from, tab.canvas.center());
    let now = parts(&tab);
    assert_eq!(
        now.len(),
        placed.len() + 1,
        "dragging {name} sideways placed one part: {now:?}"
    );
}
