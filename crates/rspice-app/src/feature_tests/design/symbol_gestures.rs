//! The symbol canvas's gestures, through whole application frames with real
//! pointer and key events: a drag, a carried copy, Move, the selection and
//! the canvas's keys behave as they do on the schematic canvas.

use crate::workbench::app::project_transactions::open_new_project_dialog;
use crate::workbench::app::*;
use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, Vec2};
use rspice_app_project::workbench::project::commands::ProjectCommand;
use rspice_app_state::state::{
    Point, PortDirection, SymbolDocument, SymbolEditorMetadata, SymbolPin, SymbolShape,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_schematic_editor::symbol_editor::SymbolViewport;
use rspice_schematic_editor::symbol_editor::session::SymbolTool;
use rspice_ui_kit::raster::HeadlessContext as _;

const SIZE: Vec2 = egui::vec2(1440.0, 900.0);

pub(super) fn p(x: i32, y: i32) -> Point {
    Point::new(x, y)
}

/// The application, one whole frame at a time.
pub(super) struct Desk {
    pub(super) ctx: egui::Context,
    pub(super) app: RSpiceApp,
    time: f64,
    mods: Modifiers,
    named: Vec<(String, Rect)>,
    pub(super) last: Option<egui::FullOutput>,
}

impl Desk {
    /// A new project with its top cell's symbol made by Design > Create
    /// symbol, open in the symbol editor.
    pub(super) fn new_symbol() -> Self {
        let mut app = RSpiceApp::test_instance();
        open_new_project_dialog(&mut app.state);
        app.state.project.new_project.name = "untitled".to_owned();
        let params = app.state.project.new_project.params();
        app.state.create_new_project_with(&params).expect("project");
        app.state.project.new_project = Default::default();
        app.state.workbench.activate(Workspace::Design);
        app.symbol_library =
            rspice_app_design::schematic::symbols::SymbolLibrary::load_embedded().ok();
        app.state.workbench.inspector_visible = true;
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut desk = Self {
            ctx,
            app,
            time: 0.0,
            mods: Modifiers::NONE,
            named: Vec::new(),
            last: None,
        };
        desk.settle();
        desk.app
            .execute_command_key(ProjectCommand::CreateSymbol.key());
        desk.settle();
        desk
    }

    /// The symbol in front holding `body` and `pins`, at `zoom` with its
    /// origin in the middle of the canvas.
    pub(super) fn with(body: Vec<SymbolShape>, pins: Vec<SymbolPin>, zoom: f32) -> Self {
        let mut desk = Self::new_symbol();
        let state = &mut desk.app.state;
        let mut document = state.model.load_active_symbol_document().unwrap();
        document.body = body;
        document.pins = pins;
        state
            .store_active_symbol_editor_bundle(
                &document,
                &SymbolEditorMetadata::for_document(&document),
            )
            .unwrap();
        let editor = &mut desk.app.state.design.symbol.editor;
        editor.needs_fit = false;
        editor.zoom = zoom;
        editor.pan = (0.0, 0.0);
        desk.settle();
        desk
    }

    pub(super) fn frame(&mut self, events: Vec<Event>) {
        self.time += 0.25;
        let mut input = rspice_app_workbench::ui::raster::display_input(SIZE, 2.0);
        input.events = events;
        input.time = Some(self.time);
        input.focused = true;
        input.events.insert(0, Event::ModifiersChanged(self.mods));
        eframe::App::raw_input_hook(&mut self.app, &self.ctx, &mut input);
        let app = &mut self.app;
        let output = self.ctx.run_headless(input, |ui| {
            let ctx = ui.ctx().clone();
            let before = FrameSimulationInput::capture(&app.state);
            app.prepare_frame(&ctx);
            app.render_frame_chrome(ui);
            app.render_secondary_application_windows(&ctx);
            app.refresh_live_checks(&ctx);
            app.render_frame_dialogs(&ctx);
            app.end_frame(&before);
        });
        self.named.clear();
        if let Some(update) = &output.platform_output.accesskit_update {
            for (_, node) in &update.nodes {
                let name = node.label().or_else(|| node.value());
                if let (Some(name), Some(bounds)) = (name, node.bounds()) {
                    self.named.push((
                        name.to_owned(),
                        Rect::from_min_max(
                            egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                            egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                        ),
                    ));
                }
            }
        }
        self.last = Some(output);
    }

    pub(super) fn settle(&mut self) {
        for _ in 0..3 {
            self.frame(Vec::new());
        }
    }

    fn canvas_rect(&self) -> Rect {
        self.named
            .iter()
            .find(|(name, _)| name.starts_with("Symbol editor canvas"))
            .map(|(_, rect)| *rect)
            .expect("the symbol canvas is on screen")
    }

    pub(super) fn at(&self, point: Point) -> Pos2 {
        self.viewport().world_to_screen(point)
    }

    /// The symbol canvas as it was last drawn.
    pub(super) fn viewport(&self) -> SymbolViewport {
        let editor = &self.app.state.design.symbol.editor;
        SymbolViewport::new(
            self.canvas_rect(),
            editor.zoom,
            egui::vec2(editor.pan.0, editor.pan.1),
        )
    }

    fn button(&self, pos: Pos2, button: PointerButton, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: self.mods,
        }
    }

    pub(super) fn move_pt(&mut self, point: Point) {
        let pos = self.at(point);
        self.frame(vec![Event::PointerMoved(pos)]);
    }

    fn click_pos(&mut self, pos: Pos2) {
        self.frame(vec![Event::PointerMoved(pos)]);
        let press = self.button(pos, PointerButton::Primary, true);
        self.frame(vec![press]);
        let release = self.button(pos, PointerButton::Primary, false);
        self.frame(vec![release]);
    }

    pub(super) fn click_pt(&mut self, point: Point) {
        let pos = self.at(point);
        self.click_pos(pos);
    }

    /// Click `point` holding `modifiers`.
    pub(super) fn click_with(&mut self, point: Point, modifiers: Modifiers) {
        let held = self.mods;
        self.mods = modifiers;
        self.click_pt(point);
        self.mods = held;
    }

    /// Press at `from` and carry the pointer halfway to `to`, still held.
    pub(super) fn press_and_carry(&mut self, from: Point, to: Point) {
        let (from, to) = (self.at(from), self.at(to));
        self.frame(vec![Event::PointerMoved(from)]);
        let press = self.button(from, PointerButton::Primary, true);
        self.frame(vec![press]);
        for step in 1..=2 {
            let at = from + (to - from) * (step as f32 / 4.0);
            self.frame(vec![Event::PointerMoved(at)]);
        }
    }

    /// Carry the held pointer on to `to` and let go there.
    pub(super) fn carry_and_release(&mut self, to: Point) {
        let to = self.at(to);
        self.frame(vec![Event::PointerMoved(to)]);
        let release = self.button(to, PointerButton::Primary, false);
        self.frame(vec![release]);
    }

    /// Press at `from`, carry the pointer to `to` and let go there.
    pub(super) fn drag_pt(&mut self, from: Point, to: Point) {
        self.drag_with(from, to, Modifiers::NONE);
    }

    pub(super) fn drag_with(&mut self, from: Point, to: Point, modifiers: Modifiers) {
        let held = self.mods;
        self.mods = modifiers;
        self.press_and_carry(from, to);
        self.carry_and_release(to);
        self.mods = held;
    }

    pub(super) fn key_with(&mut self, key: Key, modifiers: Modifiers) {
        let event = |pressed| Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers,
        };
        let held = self.mods;
        self.mods = modifiers;
        self.frame(vec![event(true)]);
        self.frame(vec![event(false)]);
        self.mods = held;
    }

    pub(super) fn key(&mut self, key: Key) {
        self.key_with(key, Modifiers::NONE);
    }

    pub(super) fn prompt(&self) -> Option<String> {
        self.app.state.prompt_text().map(str::to_owned)
    }

    pub(super) fn type_text(&mut self, text: &str) {
        self.frame(vec![Event::Text(text.to_owned())]);
    }

    pub(super) fn document(&self) -> SymbolDocument {
        self.app.state.model.load_active_symbol_document().unwrap()
    }

    /// The step Undo would take back, and how many steps the symbol holds.
    pub(super) fn undo(&self) -> (Option<String>, usize) {
        let key = self.app.state.model.workspace.content.active_key();
        let history = &self.app.state.design.symbol.history;
        (
            history.undo_step(&key).map(str::to_owned),
            history.undo_depth(&key),
        )
    }

    pub(super) fn tool(&self) -> SymbolTool {
        self.app.state.design.symbol.editor.tool
    }

    /// The selected pins and shapes, by name and index.
    pub(super) fn selected(&self) -> (Vec<String>, Vec<usize>) {
        let selection = self.app.state.design.symbol.editor.effective_selection();
        (
            selection.pins.into_iter().collect(),
            selection.shapes.into_iter().collect(),
        )
    }

    /// Where the canvas draws pin `name` of the copy floating on the
    /// pointer, if one floats and holds it.
    pub(super) fn floating_pin(&self, name: &str) -> Option<Point> {
        let (candidate, _) =
            rspice_schematic_editor::symbol_editor::commands::floating_copy_preview(
                &self.app.state.design.symbol.editor,
                &self.document(),
            )?;
        candidate.pin(name)?.position
    }
}

pub(super) fn polygon(points: &[(i32, i32)]) -> SymbolShape {
    SymbolShape::Polyline {
        points: points.iter().map(|(x, y)| p(*x, *y)).collect(),
        closed: true,
        style: Default::default(),
    }
}

/// An op-amp's triangle with its output pin, a rectangle beside it and a
/// circle under that, as an author edits them.
pub(super) fn bench() -> Desk {
    Desk::with(
        vec![
            polygon(&[(-30, -40), (-30, 40), (50, 0)]),
            SymbolShape::rectangle(p(80, -30), p(120, 0)),
            SymbolShape::Circle {
                center: p(100, 50),
                radius: 10,
                style: Default::default(),
            },
        ],
        vec![SymbolPin::new("out", PortDirection::Out, Some(p(70, 0)))],
        2.2,
    )
}

/// R pressed while a shape is dragged turns the shape inside the drag's
/// one undo step, and the drag carries on; Draw rectangle is never armed,
/// and a box drawn afterwards moves nothing.
#[test]
fn r_while_dragging_turns_what_is_dragged() {
    let mut desk = bench();
    desk.press_and_carry(p(100, -30), p(100, 0));
    desk.key(Key::R);
    desk.carry_and_release(p(100, 0));

    assert_eq!(desk.tool(), SymbolTool::Select);
    let rectangle = desk.document().body[1].clone();
    let SymbolShape::Rectangle { min, max, .. } = rectangle else {
        panic!("the rectangle stays a rectangle: {rectangle:?}");
    };
    assert_eq!(
        (max.x - min.x, max.y - min.y),
        (30, 40),
        "the 40 by 30 rectangle stands turned"
    );
    assert_eq!(desk.undo(), (Some("Move rectangle".to_owned()), 1));

    desk.drag_pt(p(-150, -140), p(-120, -110));
    assert_eq!(
        desk.document().body[1],
        rectangle,
        "a later box moves nothing"
    );
    assert_eq!(desk.undo().1, 1);
}

/// Escape while a shape is dragged puts it back where the drag found it,
/// and the drag leaves no undo step.
#[test]
fn escape_while_dragging_puts_the_shape_back() {
    let mut desk = bench();
    let before = desk.document();
    desk.press_and_carry(p(50, 0), p(90, 40));
    assert_ne!(desk.document(), before, "the drag is under way");
    desk.key(Key::Escape);
    desk.carry_and_release(p(90, 40));

    assert_eq!(desk.document(), before);
    assert_eq!(desk.undo(), (None, 0));
}

/// Duplicate floats the copy on the pointer, on the terminal grid, until a
/// click places it, as one "Duplicate" step. While it floats the symbol, and
/// so every placed instance of it, holds nothing of it; Escape lets it go
/// and leaves nothing.
#[test]
fn duplicate_floats_the_copy_until_a_click_places_it() {
    let mut desk = bench();
    desk.click_pt(p(70, 0));
    assert_eq!(desk.selected(), (vec!["out".to_owned()], vec![]));
    let before = desk.document();
    desk.move_pt(p(-63, -77));
    desk.key_with(Key::D, Modifiers::COMMAND);
    assert_eq!(
        desk.floating_pin("out1"),
        Some(p(-60, -80)),
        "the copy is drawn on the terminal grid"
    );
    desk.move_pt(p(-104, 31));
    assert_eq!(
        desk.floating_pin("out1"),
        Some(p(-100, 30)),
        "the copy follows the pointer"
    );
    assert_eq!(desk.document(), before, "the symbol holds no floating copy");
    assert_eq!(desk.undo(), (None, 0));
    desk.click_pt(p(-104, 31));
    desk.move_pt(p(40, 60));
    assert_eq!(
        desk.document().pin("out1").and_then(|pin| pin.position),
        Some(p(-100, 30)),
        "the click put it down"
    );
    assert_eq!(desk.floating_pin("out1"), None);
    assert_eq!(desk.undo(), (Some("Duplicate".to_owned()), 1));

    let placed = desk.document();
    desk.key_with(Key::D, Modifiers::COMMAND);
    assert!(desk.floating_pin("out2").is_some());
    desk.key(Key::Escape);
    assert_eq!(desk.floating_pin("out2"), None);
    assert_eq!(desk.document(), placed);
    assert_eq!(desk.undo(), (Some("Duplicate".to_owned()), 1));
}

/// A pasted shape lands with its middle on the body grid, however far off
/// the grid the pointer is.
#[test]
fn paste_lands_on_the_grid() {
    let mut desk = bench();
    desk.click_pt(p(110, 50));
    desk.key_with(Key::C, Modifiers::COMMAND);
    desk.move_pt(p(-53, 61));
    desk.key_with(Key::V, Modifiers::COMMAND);
    desk.click_pt(p(-53, 61));

    let body = desk.document().body;
    assert_eq!(body.len(), 4);
    assert!(
        matches!(body[3], SymbolShape::Circle { center, radius: 10, .. } if center == p(-50, 60)),
        "{:?}",
        body[3]
    );
    assert_eq!(desk.undo(), (Some("Paste".to_owned()), 1));
}

/// M carries the selection from a click on it until a second click, the
/// arrow keys step it by the grid while it is carried, and Enter puts it
/// down: one "Move" step.
#[test]
fn m_moves_the_selection_and_the_arrows_step_it() {
    let mut desk = bench();
    desk.click_pt(p(110, 50));
    desk.key(Key::M);
    desk.click_pt(p(110, 50));
    desk.move_pt(p(130, 70));
    desk.click_pt(p(130, 70));
    assert!(
        matches!(desk.document().body[2], SymbolShape::Circle { center, .. } if center == p(120, 70))
    );
    assert_eq!(desk.undo(), (Some("Move circle".to_owned()), 1));

    desk.key(Key::M);
    desk.key(Key::ArrowLeft);
    desk.key(Key::ArrowLeft);
    desk.key(Key::Enter);
    assert!(
        matches!(desk.document().body[2], SymbolShape::Circle { center, .. } if center == p(100, 70))
    );
    assert_eq!(desk.undo(), (Some("Move circle".to_owned()), 2));
    assert_eq!(desk.app.state.design.symbol.editor.carry, None);
}

/// Z arms the zoom box on a symbol as on a schematic, and S takes hold of
/// the handle under the pointer.
#[test]
fn z_and_s_act_on_a_symbol() {
    let mut desk = bench();
    let zoom = desk.app.state.design.symbol.editor.zoom;
    desk.key(Key::Z);
    desk.drag_pt(p(80, -40), p(130, 10));
    desk.frame(Vec::new());
    assert!(desk.app.state.design.symbol.editor.zoom > zoom * 2.0);

    let mut desk = bench();
    desk.click_pt(p(120, -15));
    desk.move_pt(p(120, 0));
    desk.key(Key::S);
    desk.click_pt(p(140, 20));
    assert_eq!(
        desk.document().body[1],
        SymbolShape::rectangle(p(80, -30), p(140, 20))
    );
}

/// With the Pin tool armed, a press-drag starting on the body places a pin
/// where it lets go and leaves the body where it is.
#[test]
fn a_press_drag_with_the_pin_tool_places_a_pin() {
    let mut desk = bench();
    let triangle = desk.document().body[0].clone();
    desk.key(Key::P);
    desk.drag_pt(p(-30, 0), p(-50, 0));

    assert_eq!(desk.document().body[0], triangle);
    let placed = desk
        .document()
        .pins
        .iter()
        .find(|pin| pin.name != "out")
        .and_then(|pin| pin.position);
    assert_eq!(placed, Some(p(-50, 0)));
}

/// A polygon whose corner was dragged is still selected as a whole: Delete
/// deletes it.
#[test]
fn delete_after_a_corner_drag_deletes_the_polygon() {
    let mut desk = bench();
    desk.click_pt(p(-30, 0));
    desk.drag_pt(p(50, 0), p(60, 0));
    desk.key(Key::Delete);
    assert_eq!(desk.document().body.len(), 2);
}

/// With two shapes selected, a drag from a point of one moves both: the
/// handles belong to a shape selected on its own.
#[test]
fn a_drag_from_a_point_of_two_selected_shapes_moves_both() {
    let mut desk = bench();
    desk.click_pt(p(-30, 0));
    desk.click_with(p(120, -15), Modifiers::SHIFT);
    let before = desk.document().body;
    desk.drag_pt(p(50, 0), p(60, 10));
    let after = desk.document().body;
    let mut moved = before.clone();
    moved[0].translate(p(10, 10));
    moved[1].translate(p(10, 10));
    assert_eq!(after, moved);
    assert_eq!(desk.selected().1, vec![0, 1]);
}

/// A click on text drawn in the margin round a label's lettering picks the
/// text, which is drawn there, not the label, whose letters are not.
#[test]
fn a_click_picks_what_is_drawn_under_it_before_a_label_beside_it() {
    let plus = SymbolShape::Text {
        anchor: p(-20, -20),
        text: "+".to_owned(),
        size: Default::default(),
        align: Default::default(),
        rotation: Default::default(),
    };
    let mut desk = Desk::with(
        vec![polygon(&[(-30, -40), (-30, 40), (50, 0)]), plus],
        vec![],
        2.2,
    );
    let document = desk.document();
    let model = &desk.app.state.model;
    let labels = model
        .load_symbol_editor_metadata(&model.workspace.content.active_view, &document)
        .unwrap();
    let editor = &desk.app.state.design.symbol.editor;
    let viewport = desk.viewport();
    let pos = desk.at(p(-20, -20));
    assert!(
        rspice_schematic_editor::symbol_editor::hit_label(
            &document, &labels, editor, viewport, pos
        )
        .is_some(),
        "the click lies in a label's margin"
    );
    desk.click_pt(p(-20, -20));
    assert_eq!(desk.selected(), (vec![], vec![1]));
}

/// A box dragged left to right is a window: it takes what lies wholly
/// inside it, so one in the empty corner beside the triangle's slanted edge
/// takes nothing. Dragged right to left it crosses: it takes the triangle
/// whose edge it touches.
#[test]
fn a_selection_box_takes_what_is_drawn_inside_or_across_it() {
    let mut desk = bench();
    desk.drag_pt(p(20, -40), p(40, -30));
    assert_eq!(desk.selected(), (vec![], vec![]), "an empty corner");
    desk.drag_pt(p(40, -10), p(20, -30));
    assert_eq!(desk.selected(), (vec![], vec![0]), "across the edge");
    desk.drag_pt(p(80, 30), p(130, 70));
    assert_eq!(desk.selected(), (vec![], vec![2]), "round the circle");
    desk.drag_pt(p(70, -20), p(130, 70));
    assert_eq!(
        desk.selected(),
        (vec![], vec![2]),
        "a window over part of the rectangle leaves it"
    );
}

/// Command-click adds to the selection, as on the schematic and as a
/// Command-drag box already did.
#[test]
fn a_command_click_adds_to_the_selection() {
    let mut desk = bench();
    desk.click_pt(p(120, -15));
    desk.click_with(p(110, 50), Modifiers::COMMAND);
    assert_eq!(desk.selected(), (vec![], vec![1, 2]));
    desk.click_with(p(120, -15), Modifiers::COMMAND);
    assert_eq!(desk.selected(), (vec![], vec![2]), "and takes out again");
}

/// A pin is taken anywhere along its lead, not only at its tip.
#[test]
fn a_click_on_a_pin_lead_takes_the_pin() {
    let mut desk = bench();
    desk.click_pt(p(60, 0));
    assert_eq!(desk.selected(), (vec!["out".to_owned()], vec![]));
}

/// Text typed into the text tool's entry is placed by a click elsewhere, as
/// one "Add text" step, as Enter places it; the tool stays armed.
#[test]
fn a_click_elsewhere_places_the_typed_text() {
    let mut desk = bench();
    desk.app.execute_command_key(
        rspice_app_design::workbench::design::commands::DesignCommand::SymbolTextTool.key(),
    );
    desk.click_pt(p(-100, -80));
    desk.type_text("GAIN");
    desk.click_pt(p(-100, 60));

    let body = desk.document().body;
    assert!(
        matches!(body.last(), Some(SymbolShape::Text { anchor, text, .. })
            if *anchor == p(-100, -80) && text == "GAIN"),
        "{:?}",
        body.last()
    );
    assert_eq!(desk.undo(), (Some("Add text".to_owned()), 1));
    assert_eq!(desk.tool(), SymbolTool::Text);
}

/// A rectangle's second corner level with its first draws no area: the
/// canvas says why and waits for a corner that does.
#[test]
fn a_flat_rectangle_says_why_it_waits() {
    let mut desk = bench();
    let before = desk.document().body;
    desk.app.execute_command_key(
        rspice_app_design::workbench::design::commands::DesignCommand::SymbolRectangleTool.key(),
    );
    desk.click_pt(p(-100, -80));
    desk.click_pt(p(-60, -80));
    assert_eq!(desk.document().body, before);
    assert_eq!(
        desk.prompt().as_deref(),
        Some("A rectangle needs a width and a height.")
    );
    desk.click_pt(p(-60, -40));
    assert_eq!(
        desk.document().body.last(),
        Some(&SymbolShape::rectangle(p(-100, -80), p(-60, -40)))
    );
}

/// Placing a pin and naming it in the entry the placement opens is one
/// step: one Undo takes the named pin away.
#[test]
fn placing_and_naming_a_pin_is_one_step() {
    let mut desk = bench();
    desk.key(Key::P);
    desk.click_pt(p(-60, 60));
    assert!(desk.app.state.design.symbol.editor.pin_name_draft.is_some());
    desk.type_text("A0");
    desk.key(Key::Enter);

    assert!(desk.document().pin("A0").is_some());
    assert_eq!(desk.undo(), (Some("Place pin A0".to_owned()), 1));
    desk.key_with(Key::Z, Modifiers::COMMAND);
    let pins: Vec<_> = desk
        .document()
        .pins
        .into_iter()
        .map(|pin| pin.name)
        .collect();
    assert_eq!(pins, vec!["out".to_owned()]);
}

/// A name typed for a placed pin is taken by a click elsewhere, which then
/// places the next pin, so a row of named pins is typed and clicked out. A
/// name no pin can have is not taken by Enter or by a click, and Escape
/// keeps the name the pin was offered.
#[test]
fn a_click_elsewhere_names_the_placed_pin() {
    let mut desk = bench();
    let names = |desk: &Desk| {
        let pins = desk.document().pins;
        pins.into_iter().map(|pin| pin.name).collect::<Vec<_>>()
    };
    desk.key(Key::P);
    desk.click_pt(p(-60, 60));
    desk.type_text("VOUT");
    desk.click_pt(p(-60, -60));
    let placed = names(&desk);
    assert_eq!(placed.len(), 3, "{placed:?}");
    assert_eq!(placed[..2], ["out", "VOUT"]);
    let offered = placed[2].clone();
    assert_eq!(desk.undo().1, 2, "each pin is one step");

    desk.type_text("V IN");
    desk.key(Key::Enter);
    assert!(
        desk.app.state.design.symbol.editor.pin_name_draft.is_some(),
        "the entry waits for a name a pin can have"
    );
    assert_eq!(names(&desk)[2], offered);
    desk.click_pt(p(60, 60));
    assert_eq!(names(&desk)[2], offered);

    desk.type_text("AUX");
    desk.key(Key::Escape);
    assert!(!names(&desk).contains(&"AUX".to_owned()));
}

/// Dragging an arc's end turns that end round the centre: the other end
/// stays where it is and the radius its start set is kept.
#[test]
fn an_arc_end_drag_keeps_the_other_end_and_the_radius() {
    let arc = |sweep_degrees| SymbolShape::Arc {
        center: p(-90, 50),
        radius: 20,
        start_degrees: 0,
        sweep_degrees,
        style: Default::default(),
    };
    let mut desk = Desk::with(vec![arc(90)], vec![], 2.2);
    desk.click_pt(p(-76, 64));
    assert_eq!(desk.selected(), (vec![], vec![0]));
    desk.drag_pt(p(-90, 70), p(-110, 50));
    assert_eq!(desk.document().body, vec![arc(180)]);
    assert_eq!(desk.undo(), (Some("Move arc end".to_owned()), 1));
}
