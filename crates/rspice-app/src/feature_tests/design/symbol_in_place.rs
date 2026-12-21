//! Editing a symbol in place on its parent sheet, drawn through a whole application.

use crate::workbench::RSpiceApp;
use egui::{Color32, Context, Pos2, Rect, Vec2, vec2};
use rspice_app_design::schematic::view::schematic_symbol_context;
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_state::state::{
    Cell, CellViewRef, ComponentType, LibraryCellInstance, Point, PortSpec, Rotation,
    SchematicState, SymbolDocument, SymbolEditorMetadata, SymbolPin, SymbolShape, View, ViewType,
    Wire,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_schematic_editor::symbol_editor::session::SymbolSelection;
use rspice_schematic_editor::view::coordinates::viewport_from_camera;
use rspice_ui_kit::raster::HeadlessContext as _;

/// Half the side of the square the canvas marks a terminal with.
const MARK_HALF_SIDE: f32 = 4.0;

/// The centre of the terminal mark drawn in `ink` at `around`, and how many
/// pixels of it there are. A selected pin's lead is raised in the same ink
/// and runs from the mark's centre to the body, so only the band the
/// mark's outline takes is read: the lead inks nothing there the outline
/// does not, and a mark off its place moves its outline out of the band.
fn mark_centre(
    canvas: &rspice_app_workbench::ui::raster::Canvas,
    ink: Color32,
    around: Pos2,
) -> (Pos2, usize) {
    let near = |pixel: Color32| {
        pixel
            .to_array()
            .iter()
            .zip(ink.to_array())
            .take(3)
            .all(|(a, b)| a.abs_diff(b) <= 40)
    };
    let (mut sum, mut count) = (Vec2::ZERO, 0usize);
    let (cx, cy) = (around.x.round() as i64, around.y.round() as i64);
    for y in cy - 10..=cy + 10 {
        for x in cx - 10..=cx + 10 {
            let (Ok(px), Ok(py)) = (usize::try_from(x), usize::try_from(y)) else {
                continue;
            };
            let at = Pos2::new(x as f32 + 0.5, y as f32 + 0.5);
            let off = (at - around).abs().max_elem();
            if (MARK_HALF_SIDE - 2.0..=MARK_HALF_SIDE).contains(&off)
                && canvas.pixel(px, py).is_some_and(near)
            {
                sum += at.to_vec2();
                count += 1;
            }
        }
    }
    (Pos2::ZERO + sum / count.max(1) as f32, count)
}

/// Every pin of the symbol is drawn on the pin of the instance it is edited
/// through, at each quarter turn, mirrored and not: the pads the canvas
/// paints land within a pixel of where the parent connects that pin.
#[test]
fn in_place_pins_land_on_the_instance_pins_in_every_orientation() {
    let mut failures = Vec::new();
    for rotation in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
        for mirror_h in [false, true] {
            let mut fixture = Fixture::new(&[(Point::new(100, 80), rotation, mirror_h)]);
            let terminals = fixture.terminals(0);
            assert_eq!(terminals.len(), 3, "the parent resolves the amp symbol");
            fixture.enter(0);
            let mut selection = SymbolSelection::default();
            for name in ["A", "B", "C"] {
                selection.toggle_pin(name);
            }
            fixture
                .app
                .state
                .design
                .symbol
                .editor
                .set_selection(selection);
            fixture.frame(vec![]);
            let output = fixture.frame(vec![]);
            // The pins are selected, so the canvas draws them in the
            // selection ink, as a selected part is drawn on a schematic.
            let selected = rspice_app_workbench::ui::tokens::Tokens::get(&fixture.ctx)
                .color
                .canvas_select;
            let canvas = rspice_app_workbench::ui::raster::rasterize(&fixture.ctx, SCREEN, &output);
            for (name, world) in &terminals {
                let expected = fixture.screen(*world);
                let (centre, count) = mark_centre(&canvas, selected, expected);
                if count < 8 || (centre - expected).length() > 1.0 {
                    failures.push(format!(
                        "{rotation:?} mirrored={mirror_h} pin {name}: pad at {centre:?} \
                         ({count} px), instance pin at {expected:?}"
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// A pin dragged in place lands where the pointer let go of it, read back
/// through the instance's transform into symbol coordinates, and the end of
/// the parent wire it held follows its tip there while the other end stays.
#[test]
fn a_pin_dragged_in_place_lands_under_the_pointer_in_symbol_coordinates() {
    let position = Point::new(100, 80);
    let mut fixture = Fixture::new(&[(position, Rotation::R90, true)]);
    let start = fixture
        .terminals(0)
        .into_iter()
        .find(|(name, _)| name == "A")
        .unwrap()
        .1;
    fixture
        .app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .wires = vec![Wire::new(1, vec![start, start + Point::new(0, 60)])];
    fixture
        .app
        .state
        .model
        .schematic
        .recalculate_runtime_state();
    fixture.app.state.sync_active_schematic_to_workspace();
    let document = fixture.app.state.model.schematic.document();
    let instance = document
        .components
        .iter()
        .find(|component| component.id == fixture.instances[0])
        .unwrap();
    let target = Point::new(-40, 20);
    // The symbol's origin is (0, 0), so a symbol point turns about it.
    let world = position + instance.transform_point(target);
    let (from, to) = (fixture.screen(start), fixture.screen(world));
    fixture.enter(0);
    fixture.press_drag_release(from, to);

    assert_eq!(fixture.symbol_pin("A"), Some(target));
    let parent = fixture
        .app
        .state
        .model
        .workspace
        .content
        .schematic_buffers
        .get(&fixture.parent.key())
        .unwrap();
    assert_eq!(
        parent.document().wires[0].points,
        vec![
            world,
            Point::new(start.x, world.y),
            start + Point::new(0, 60)
        ],
        "the held end followed the pin's tip, square; the far end stayed"
    );

    // The drag is one step of the symbol: Undo puts the pin and the wire
    // end back together, and Redo carries both again.
    fixture.app.execute_command_key(ids::UNDO);
    fixture.frame(vec![]);
    let wire = |fixture: &Fixture| {
        fixture
            .app
            .state
            .model
            .workspace
            .content
            .schematic_buffers
            .get(&fixture.parent.key())
            .unwrap()
            .document()
            .wires[0]
            .points[0]
    };
    assert_eq!(fixture.symbol_pin("A"), Some(Point::new(-40, -10)));
    assert_eq!(wire(&fixture), start, "Undo took the wire end back");
    fixture.app.execute_command_key(ids::REDO);
    fixture.frame(vec![]);
    assert_eq!(fixture.symbol_pin("A"), Some(target));
    assert_eq!(wire(&fixture), world, "Redo carried it again");

    // Leaving keeps both: the sheet the session returns to holds the wire
    // where the pin now stands.
    fixture.key(egui::Key::Escape);
    assert!(fixture.on_parent());
    assert_eq!(
        fixture.app.state.model.schematic.document().wires[0].points[0],
        world
    );
}

/// A pin moved in place is one step on the sheet as well: back on the sheet,
/// one Undo puts the pin and its wire back together, and one Redo carries
/// both again, so the wire never hangs off the pin.
#[test]
fn undo_on_the_sheet_takes_a_moved_pin_back_with_its_wire() {
    let position = Point::new(100, 80);
    let mut fixture = Fixture::new(&[(position, Rotation::R0, false)]);
    let start = fixture
        .terminals(0)
        .into_iter()
        .find(|(name, _)| name == "A")
        .unwrap()
        .1;
    let drawn = vec![start, start + Point::new(-60, 0)];
    fixture
        .app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .wires = vec![Wire::new(1, drawn.clone())];
    fixture
        .app
        .state
        .model
        .schematic
        .recalculate_runtime_state();
    fixture.app.state.sync_active_schematic_to_workspace();
    let target = Point::new(-40, 20);
    let world = position + target;
    fixture.enter(0);
    let (from, to) = (fixture.screen(start), fixture.screen(world));
    fixture.press_drag_release(from, to);
    assert_eq!(fixture.symbol_pin("A"), Some(target));
    fixture.key(egui::Key::Escape);
    assert!(fixture.on_parent());
    let wire = |fixture: &Fixture| {
        fixture.app.state.model.schematic.document().wires[0]
            .points
            .clone()
    };
    assert_eq!(wire(&fixture)[0], world, "the wire followed the pin");

    fixture.app.execute_command_key(ids::UNDO);
    fixture.frame(vec![]);
    assert_eq!(fixture.symbol_pin("A"), Some(Point::new(-40, -10)));
    assert_eq!(wire(&fixture), drawn, "the wire is back on the pin");
    fixture.app.execute_command_key(ids::REDO);
    fixture.frame(vec![]);
    assert_eq!(fixture.symbol_pin("A"), Some(target));
    assert_eq!(wire(&fixture)[0], world, "Redo carried both again");
}

/// An in-place edit is an edit of the master: leaving keeps it without a
/// question, and a second instance, turned the other way, connects the moved
/// pin where the edit put it, the wire it holds there following it.
#[test]
fn an_in_place_edit_reaches_every_instance_and_leaving_keeps_it() {
    let (first, second) = (Point::new(100, 80), Point::new(200, 80));
    let mut fixture = Fixture::new(&[
        (first, Rotation::R0, false),
        (second, Rotation::R180, false),
    ]);
    // The second instance's pin A, turned half round, stands at (240, 90).
    let held = second + Point::new(40, 10);
    let far = held + Point::new(40, 0);
    fixture
        .app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .wires = vec![Wire::new(7, vec![held, far])];
    fixture
        .app
        .state
        .model
        .schematic
        .recalculate_runtime_state();
    fixture.app.state.sync_active_schematic_to_workspace();
    fixture.enter(0);
    let from = fixture.screen(first + Point::new(-40, -10));
    let to = fixture.screen(first + Point::new(-40, 20));
    fixture.press_drag_release(from, to);
    assert_eq!(fixture.symbol_pin("A"), Some(Point::new(-40, 20)));

    fixture.key(egui::Key::Escape);
    assert!(fixture.on_parent(), "Escape with an edit leaves at once");
    assert_eq!(
        fixture.symbol_pin("A"),
        Some(Point::new(-40, 20)),
        "leaving kept the edit"
    );
    let terminal = fixture
        .terminals(1)
        .into_iter()
        .find(|(name, _)| name == "A")
        .unwrap()
        .1;
    assert_eq!(terminal, second + Point::new(40, -20));
    assert_eq!(
        fixture.app.state.model.schematic.document().wires[0].points,
        vec![terminal, Point::new(terminal.x, far.y), far],
        "the other instance's wire followed its pin, square"
    );
}

/// Escape and Return leave at once, with or without an edit, and ask
/// nothing: the symbol is project data, saved with the project.
#[test]
fn leaving_in_place_asks_nothing_and_keeps_every_edit() {
    let position = Point::new(100, 80);
    let mut fixture = Fixture::new(&[(position, Rotation::R0, false)]);
    fixture.enter(0);
    fixture.key(egui::Key::Escape);
    assert!(fixture.on_parent(), "Escape with nothing changed leaves");
    assert_eq!(
        fixture
            .app
            .state
            .model
            .schematic
            .session
            .editor
            .selection
            .single_component(),
        Some(fixture.instances[0]),
        "the instance is selected again"
    );
    assert!(
        !fixture
            .app
            .state
            .model
            .workspace
            .content
            .open_views
            .iter()
            .any(|open| open.reference == fixture.symbol),
        "the symbol tab the session opened is closed"
    );

    fixture.enter(0);
    let empty = fixture.screen(position + Point::new(0, 100));
    fixture.press_drag_release(empty, empty);
    fixture.key(egui::Key::Enter);
    assert!(fixture.on_parent(), "Return with nothing changed leaves");

    fixture.enter(0);
    let from = fixture.screen(position + Point::new(-40, -10));
    let to = fixture.screen(position + Point::new(-40, 20));
    fixture.press_drag_release(from, to);
    assert_eq!(fixture.symbol_pin("A"), Some(Point::new(-40, 20)));
    fixture.key(egui::Key::Escape);
    assert!(fixture.on_parent(), "Escape with an edit leaves");
    assert_eq!(
        fixture.symbol_pin("A"),
        Some(Point::new(-40, 20)),
        "the edit stays"
    );
}

/// Zooming and panning while editing in place moves the in-place view only:
/// leaving gives the sheet back the zoom and pan it had when the session
/// began, with the instance selected, by Escape and by the exit command alike.
#[test]
fn leaving_in_place_gives_the_sheet_back_its_own_view() {
    let position = Point::new(100, 80);
    let mut fixture = Fixture::new(&[(position, Rotation::R0, false)]);
    let camera = |fixture: &Fixture| {
        let editor = &fixture.app.state.model.schematic.session.editor;
        (editor.zoom, editor.pan)
    };
    for leave in ["escape", "command"] {
        fixture.enter(0);
        fixture.app.execute_command_key(ids::ZOOM_IN);
        fixture.frame(vec![]);
        let session = rspice_app_design::workbench::app::actions::workspace::symbol_in_place::in_place_session(
            &fixture.app.state.design.symbol.in_place,
            &fixture.app.state.model,
        )
        .unwrap();
        assert_ne!(
            (session.zoom, session.pan),
            (ZOOM, PAN),
            "the in-place view zoomed"
        );
        match leave {
            "escape" => fixture.key(egui::Key::Escape),
            _ => {
                fixture
                    .app
                    .execute_command_key(DesignCommand::ExitSymbolInPlace.key());
                fixture.frame(vec![]);
            }
        }
        assert!(fixture.on_parent(), "{leave} leaves");
        assert_eq!(camera(&fixture), (ZOOM, PAN), "{leave}: the sheet's view");
        assert_eq!(
            fixture
                .app
                .state
                .model
                .schematic
                .session
                .editor
                .selection
                .single_component(),
            Some(fixture.instances[0]),
            "{leave}: the instance is selected, as it was"
        );
    }
}

/// Zoom previous follows the canvas in front. A symbol still edited in place
/// keeps its session when another workspace comes forward, but its canvas is
/// not shown there, so Zoom previous is not offered; back in Design it steps
/// the in-place view back.
#[test]
fn zoom_previous_steps_back_the_in_place_view_only_where_it_is_shown() {
    use rspice_app_workbench::workbench::framework::command_registry::CommandAvailability;

    let mut fixture = Fixture::new(&[(Point::new(100, 80), Rotation::R0, false)]);
    fixture.enter(0);
    let view = |fixture: &Fixture| {
        let session = rspice_app_design::workbench::app::actions::workspace::symbol_in_place::in_place_session(
            &fixture.app.state.design.symbol.in_place,
            &fixture.app.state.model,
        )
        .unwrap();
        (session.zoom, session.pan)
    };
    let entered = view(&fixture);
    fixture.app.execute_command_key(ids::ZOOM_IN);
    fixture.frame(vec![]);
    let nearer = view(&fixture);
    assert_ne!(nearer, entered, "Zoom in magnifies the in-place view");

    fixture.app.state.workbench.activate(Workspace::Simulate);
    assert_eq!(fixture.app.state.workbench.workspace, Workspace::Simulate);
    assert!(
        rspice_app_design::workbench::app::actions::workspace::symbol_in_place::in_place_session(
            &fixture.app.state.design.symbol.in_place,
            &fixture.app.state.model
        )
        .is_some()
    );
    assert_eq!(
        fixture.app.command_availability(ids::ZOOM_PREVIOUS),
        CommandAvailability::Disabled("open a schematic or symbol"),
        "the in-place canvas is not shown in Simulate"
    );

    fixture.app.state.workbench.activate(Workspace::Design);
    assert_eq!(
        fixture.app.command_availability(ids::ZOOM_PREVIOUS),
        CommandAvailability::Available
    );
    fixture.app.execute_command_key(ids::ZOOM_PREVIOUS);
    assert_eq!(
        view(&fixture),
        entered,
        "Zoom previous steps the in-place view back"
    );
}

const SCREEN: Vec2 = Vec2::new(640.0, 480.0);

const PAN: (f64, f64) = (60.0, 40.0);

const ZOOM: f64 = 2.0;

/// The `amp` symbol for the interface `ports` declares: a square body and
/// three pins. Each pin is the only one 10, 20 or 30 off an axis, so no
/// orientation puts one where another stood.
fn amp_symbol(ports: &[PortSpec]) -> SymbolDocument {
    let corners = [(-20, -20), (20, -20), (20, 20), (-20, 20)];
    let positions = [(-40, -10), (40, 20), (30, -40)];
    SymbolDocument {
        body: vec![SymbolShape::Polyline {
            points: corners.map(|(x, y)| Point::new(x, y)).to_vec(),
            closed: true,
            style: Default::default(),
        }],
        pins: ports
            .iter()
            .zip(positions)
            .map(|(port, (x, y))| {
                SymbolPin::new(&port.name, port.direction, Some(Point::new(x, y)))
            })
            .collect(),
        ..Default::default()
    }
}

/// The `amp` schematic, declaring ports A, B and C.
fn amp_schematic() -> SchematicState {
    let mut schematic = SchematicState::default();
    for (index, name) in ["A", "B", "C"].into_iter().enumerate() {
        let id = schematic.add_component(ComponentType::Port, Point::new(0, 40 * index as i32));
        schematic
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|component| component.id == id)
            .unwrap()
            .value = name.to_owned();
    }
    schematic
}

struct Fixture {
    ctx: Context,
    app: RSpiceApp,
    canvas: Rect,
    time: f64,
    parent: CellViewRef,
    symbol: CellViewRef,
    instances: Vec<u64>,
}

impl Fixture {
    /// A parent schematic placing the `amp` symbol once per entry, each at
    /// its position, turned and mirrored as the entry says.
    fn new(placements: &[(Point, Rotation, bool)]) -> Self {
        let ctx = Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        let mut app = RSpiceApp::test_instance();
        app.state.open_project_session();
        let (parent, symbol, instances) = amp_project(&mut app, placements);
        let mut fixture = Self {
            ctx,
            app,
            canvas: Rect::NOTHING,
            time: 0.0,
            parent,
            symbol,
            instances,
        };
        fixture.frame(vec![]);
        fixture
    }
}

/// On the open project of `app`, in Design, a parent schematic placing the
/// `amp` symbol once per entry, each at its position, turned and mirrored as
/// the entry says, with the parent's camera at `PAN` and `ZOOM`: the parent,
/// the symbol, and the instances' ids.
pub(super) fn amp_project(
    app: &mut RSpiceApp,
    placements: &[(Point, Rotation, bool)],
) -> (CellViewRef, CellViewRef, Vec<u64>) {
    app.state.workbench.activate(Workspace::Design);
    app.state.model.schematic = SchematicState::default();
    let parent = app.state.model.workspace.content.active_view.clone();
    let symbol = CellViewRef::new(&parent.library, "amp", "symbol");
    let mut cell = Cell::new(&symbol.cell);
    cell.add_view(View::new("schematic", ViewType::Schematic));
    cell.add_view(View::new(&symbol.view, ViewType::Symbol));
    app.state
        .model
        .library_manager
        .get_library_mut(&symbol.library)
        .unwrap()
        .add_cell(cell);
    let schematic = amp_schematic();
    let ports = schematic.document().interface_ports();
    app.state.model.workspace.insert_schematic_editor(
        CellViewRef::new(&symbol.library, &symbol.cell, "schematic").key(),
        schematic,
    );
    app.state.open_workspace_view(symbol.clone());
    let document = amp_symbol(&ports);
    app.state
        .store_active_symbol_editor_bundle(
            &document,
            &SymbolEditorMetadata::for_document(&document),
        )
        .unwrap();
    app.state.open_workspace_view(parent.clone());
    app.state.model.workspace.content.close_view(&symbol);
    assert_eq!(app.state.model.workspace.content.active_view, parent);

    let mut instances = Vec::new();
    for &(position, rotation, mirror_h) in placements {
        let id = app.state.model.schematic.add_library_cell_component(
            position,
            LibraryCellInstance::new(&symbol.library, &symbol.cell, &symbol.view),
        );
        let component = app
            .state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|component| component.id == id)
            .unwrap();
        component.rotation = rotation;
        component.mirror_h = mirror_h;
        instances.push(id);
    }
    app.state.model.schematic.recalculate_runtime_state();
    app.state.model.schematic.clear_undo_history();
    app.state.model.schematic.session.is_dirty = false;
    let editor = &mut app.state.model.schematic.session.editor;
    editor.needs_fit = false;
    editor.needs_drawing_sheet_fit = false;
    editor.pan = PAN;
    editor.zoom = ZOOM;
    app.state.sync_active_schematic_to_workspace();
    (parent, symbol, instances)
}

impl Fixture {
    fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
        self.time += 0.02;
        let Self {
            ctx,
            app,
            canvas,
            time,
            ..
        } = self;
        ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, SCREEN)),
                events,
                focused: true,
                time: Some(*time),
                ..Default::default()
            },
            |ui| {
                app.state.reconcile_schematic_drag(ui.ctx(), false);
                app.handle_shortcuts(ui.ctx());
                *canvas = ui.available_rect_before_wrap();
                if app.state.model.workspace.content.active_view_type() == Some(ViewType::Symbol) {
                    rspice_app_design::schematic::symbol_editor::show(
                        ui,
                        &mut app.state.canvas_frame(),
                        None,
                    );
                } else {
                    rspice_app_design::schematic::view::render_schematic_view(
                        ui,
                        &mut app.state.canvas_frame(),
                        None,
                    );
                }
                app.state.reconcile_schematic_drag(ui.ctx(), true);
            },
        )
    }

    /// Select `instance` on the parent and edit its symbol in place.
    fn enter(&mut self, instance: usize) {
        let id = self.instances[instance];
        let editor = &mut self.app.state.model.schematic.session.editor;
        editor.selection.select_only_component(id);
        self.app
            .execute_command_key(DesignCommand::EditSymbolInPlace.key());
        assert_eq!(
            self.app.state.model.workspace.content.active_view,
            self.symbol
        );
        assert!(
            rspice_app_design::workbench::app::actions::workspace::symbol_in_place::in_place_session(
                &self.app.state.design.symbol.in_place,
                &self.app.state.model
            )
            .is_some()
        );
        self.frame(vec![]);
    }

    /// Where the parent draws `instance`'s pins, by name.
    fn terminals(&self, instance: usize) -> Vec<(String, Point)> {
        let id = self.instances[instance];
        let state = &self.app.state;
        let component = state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == id)
            .unwrap();
        schematic_symbol_context(state).named_terminal_points(component)
    }

    /// Where a parent-sheet point lands on screen, through the parent's
    /// camera as the session entered with it.
    fn screen(&self, world: Point) -> Pos2 {
        viewport_from_camera(PAN, ZOOM, self.canvas, 1.0).schematic_to_screen(world)
    }

    fn press_drag_release(&mut self, from: Pos2, to: Pos2) {
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        self.frame(vec![egui::Event::PointerMoved(from), button(from, true)]);
        self.frame(vec![egui::Event::PointerMoved(from + vec2(8.0, 0.0))]);
        self.frame(vec![egui::Event::PointerMoved(to)]);
        self.frame(vec![button(to, false)]);
        self.frame(vec![]);
    }

    /// Press `key` and let go of it, a frame each.
    fn key(&mut self, key: egui::Key) {
        for pressed in [true, false] {
            self.frame(vec![egui::Event::Key {
                key,
                physical_key: Some(key),
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
        self.frame(vec![]);
    }

    fn symbol_pin(&self, name: &str) -> Option<Point> {
        let document = self
            .app
            .state
            .model
            .load_symbol_document(&self.symbol)
            .unwrap();
        document.pin(name).and_then(|pin| pin.position)
    }

    fn on_parent(&self) -> bool {
        self.app.state.model.workspace.content.active_view == self.parent
            && rspice_app_design::workbench::app::actions::workspace::symbol_in_place::in_place_session(
                &self.app.state.design.symbol.in_place,
                &self.app.state.model,
            )
            .is_none()
    }
}
