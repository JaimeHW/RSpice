//! A placed instance follows its cell when the cell's pins change: it draws
//! the cell's symbol as it now stands at once, every wire stays on the pin
//! it was drawn to and lies square, a new pin is unconnected, a pin that went
//! leaves its wire open, and the deck is written with no repair command.

use crate::workbench::RSpiceApp;
use crate::workbench::app::project_transactions::open_new_project_dialog;
use crate::workbench::app::veriloga_flow_tests::{self as flow, User};
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_state::state::{
    Cell, CellViewRef, ComponentType, NetLabel, Point, PortDirection, SchematicState, SymbolPin,
    View, ViewType, Wire, WireConnection,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_design_model::symbol_pin::SymbolPinSide;

const STEP: &str = rspice_design::schematic::history::INSTANCES_UPDATED;

/// Declare `ports` on the schematic in front, as Place pins does.
fn declare(user: &mut User, ports: &[(&str, PortDirection)]) {
    let pins = ports
        .iter()
        .map(|(name, direction)| SymbolPin::new(*name, *direction, None))
        .collect::<Vec<_>>();
    let model = &mut user.app.state.model;
    let area = model.schematic_drawing_area(&model.workspace.content.active_view.clone());
    let outcome = model
        .schematic
        .declare_ports_for_symbol_pins(&pins, "Place pins", area)
        .expect("the ports are declared");
    assert!(outcome.refused.is_empty(), "{:?}", outcome.refused);
    user.settle();
}

/// The one cell instance on the sheet in front.
fn instance_id(user: &User) -> u64 {
    user.app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.kind == ComponentType::CellInstance)
        .expect("a cell instance is placed")
        .id
}

/// The instance's pins as the canvas draws them: name, side and point.
fn drawn_pins(user: &User, id: u64) -> Vec<(String, SymbolPinSide, Point)> {
    let component = user.component(id);
    let symbols = user.app.state.model.schematic_symbol_context();
    let symbol = symbols
        .resolved_symbol(&component)
        .expect("the instance draws its cell's symbol");
    symbol
        .connectable_pins()
        .zip(component.terminal_positions_resolved(Some(symbol)))
        .map(|(pin, (_, point))| (pin.name.clone(), pin.side, point))
        .collect()
}

fn pin(pins: &[(String, SymbolPinSide, Point)], name: &str) -> (SymbolPinSide, Point) {
    pins.iter()
        .find(|(pin, _, _)| pin.eq_ignore_ascii_case(name))
        .map(|(_, side, point)| (*side, *point))
        .unwrap_or_else(|| panic!("the instance draws {name}: {pins:?}"))
}

fn wires(user: &User) -> Vec<Vec<Point>> {
    user.app
        .state
        .model
        .schematic
        .document()
        .wires
        .iter()
        .map(|wire| wire.points.clone())
        .collect()
}

/// How many wires end at `point`.
fn ends_at(user: &User, point: Point) -> usize {
    wires(user)
        .iter()
        .filter(|points| points.first() == Some(&point) || points.last() == Some(&point))
        .count()
}

fn assert_square(user: &User) {
    for points in wires(user) {
        assert!(
            points
                .windows(2)
                .all(|run| run[0].x == run[1].x || run[0].y == run[1].y),
            "every wire lies square: {points:?}"
        );
    }
}

/// Every wire on one of `pins` leaves it outward: never back along the
/// pin's lead, over the body.
fn assert_leave_outward(user: &User, pins: &[(String, SymbolPinSide, Point)]) {
    for (name, side, at) in pins {
        for points in wires(user) {
            let next = if points.first() == Some(at) {
                points.get(1)
            } else if points.last() == Some(at) {
                points.iter().rev().nth(1)
            } else {
                None
            };
            let Some(next) = next else {
                continue;
            };
            let back = match side {
                SymbolPinSide::Left => next.x > at.x,
                SymbolPinSide::Right => next.x < at.x,
                SymbolPinSide::Top => next.y > at.y,
                SymbolPinSide::Bottom => next.y < at.y,
            };
            assert!(!back, "{name}'s wire runs back over its pin: {points:?}");
        }
    }
}

fn stale(user: &User) -> Vec<u64> {
    user.app.state.model.schematic.stale_instance_ids(
        &user.app.state.model.library_manager,
        &user.app.state.model.workspace.content.schematic_buffers,
    )
}

/// The deck's instance line for `name`, or why the deck was refused.
fn deck_line(user: &User, name: &str) -> Result<String, String> {
    let deck = rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_export(
        &user.app.state.model,
    )
    .map_err(|error| error.to_string())?
    .netlist;
    deck.lines()
        .find(|line| {
            line.split_whitespace()
                .next()
                .is_some_and(|card| card.eq_ignore_ascii_case(name))
        })
        .map(str::to_owned)
        .ok_or(deck)
}

fn new_project() -> User {
    let mut app = RSpiceApp::test_instance();
    open_new_project_dialog(&mut app.state);
    app.state.project.new_project.name = "untitled".to_owned();
    let params = app.state.project.new_project.params();
    app.state
        .create_new_project_with(&params)
        .expect("the default identity creates a project");
    app.state.project.new_project = Default::default();
    app.state.workbench.activate(Workspace::Design);
    User::new(app)
}

/// Create hierarchy over R1 of the RC low-pass, then a port added inside the
/// new cell: the block keeps R1_p on the left with VIN's wire on it, gains
/// the new pin unconnected, and the deck is written.
#[test]
fn a_port_added_inside_a_created_block_is_a_new_pin_of_its_instance() {
    use rspice_app_design::workbench::app::dialogs::hierarchy::create::open_create_hierarchy_dialog;
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    rspice_app_state::workbench::examples::load_example(
        "RC Lowpass Filter",
        &mut app.state.model.schematic,
    );
    let r1 = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "R1")
        .expect("the example places R1")
        .id;
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(r1);
    app.state.model.schematic.init_undo_history();
    app.state.sync_active_schematic_to_workspace();
    let mut user = User::new(app);
    user.app.state.workbench.activate(Workspace::Design);
    user.settle();
    let state = &mut user.app.state;
    open_create_hierarchy_dialog(&mut state.design.create_hierarchy, &mut state.model);
    state.design.create_hierarchy.cell_name = "rblock".to_owned();
    user.settle();
    user.click("Create");
    user.settle();
    let top = user.app.state.model.workspace.content.active_view.clone();
    let top_library = top.library.clone();
    let child = CellViewRef::new(&top.library, "rblock", "schematic");
    let x1 = instance_id(&user);
    let before = drawn_pins(&user, x1);
    let (r1_side, r1_at) = pin(&before, "R1_p");
    assert_eq!(r1_side, SymbolPinSide::Left);
    assert_eq!(ends_at(&user, r1_at), 1, "VIN's wire is drawn to R1_p");
    let stepped_before = user
        .app
        .state
        .model
        .schematic
        .undo_description()
        .map(str::to_owned);

    user.app.state.open_workspace_view(child);
    user.settle();
    declare(&mut user, &[("en", PortDirection::In)]);
    user.app.state.open_workspace_view(top);
    user.settle();

    let after = drawn_pins(&user, x1);
    let (r1_side, r1_at) = pin(&after, "R1_p");
    assert_eq!(r1_side, SymbolPinSide::Left, "R1_p keeps its side");
    assert_eq!(ends_at(&user, r1_at), 1, "VIN's wire stays on R1_p");
    let (out_side, out_at) = pin(&after, "out");
    assert_eq!(out_side, SymbolPinSide::Right);
    assert_eq!(ends_at(&user, out_at), 1, "the out wire stays on out");
    let (_, en_at) = pin(&after, "en");
    assert_eq!(ends_at(&user, en_at), 0, "the new pin is unconnected");
    assert_square(&user);
    assert_leave_outward(&user, &after);
    assert!(stale(&user).is_empty(), "nothing is left to repair");
    let line = deck_line(&user, "X1").expect("the deck is written");
    assert_eq!(line.split_whitespace().count(), 5, "{line}");
    assert_eq!(
        user.app.state.model.schematic.undo_description(),
        Some(STEP),
        "the sheet records the change as one step"
    );

    // One Undo on the sheet takes the port back with what it did here: the
    // block is as it was, inside and out, and the deck is written.
    user.app.execute_command_key(
        rspice_app_workbench::workbench::framework::command_registry::ids::UNDO,
    );
    user.settle();
    assert_eq!(
        user.app
            .state
            .model
            .schematic
            .undo_description()
            .map(str::to_owned),
        stepped_before
    );
    let ports = user
        .app
        .state
        .model
        .workspace
        .content
        .schematic_buffers
        .get(&CellViewRef::new(&top_library, "rblock", "schematic").key())
        .expect("the cell's schematic is open")
        .document()
        .interface_ports();
    assert!(ports.iter().all(|port| port.name != "en"), "{ports:?}");
    let undone = drawn_pins(&user, x1);
    assert_eq!(undone.len(), 2);
    let (r1_side, r1_at) = pin(&undone, "R1_p");
    assert_eq!(r1_side, SymbolPinSide::Left);
    assert_eq!(ends_at(&user, r1_at), 1, "VIN's wire is back on R1_p");
    assert!(stale(&user).is_empty());
    deck_line(&user, "X1").expect("the deck is written");
}

/// Place the cell `amp` at `at` on the sheet in front and draw a wire
/// outward from each of its pins.
fn place_wired_amp(user: &mut User, at: Point) -> u64 {
    let candidate = rspice_app_state::state::library_cell_placement_candidates(
        &user.app.state.model.library_manager,
        &user.app.state.model.workspace,
    )
    .into_iter()
    .find(|candidate| candidate.cell == "amp")
    .expect("amp is placeable");
    let id = user
        .app
        .state
        .model
        .schematic
        .add_library_cell_component(at, candidate.binding);
    for (_, _, pin) in drawn_pins(user, id) {
        let run = if pin.x < at.x { -40 } else { 40 };
        user.app
            .state
            .model
            .schematic
            .add_wire(vec![pin, pin + Point::new(run, 0)])
            .expect("the wire is drawn");
    }
    id
}

/// A new project whose top places the cell `amp`, with inputs `a` and `b` and
/// output `y`, as `X1` and draws a wire outward from each pin: the top, the
/// cell's schematic and the instance.
fn placed_amp() -> (User, CellViewRef, CellViewRef, u64) {
    let mut user = new_project();
    let top = user.app.state.model.workspace.content.active_view.clone();
    let library = top.library.clone();
    let mut cell = Cell::new("amp");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    user.app
        .state
        .model
        .library_manager
        .get_library_mut(&library)
        .expect("the project library")
        .add_cell(cell);
    let amp = CellViewRef::new(&library, "amp", "schematic");
    user.app
        .state
        .model
        .workspace
        .insert_schematic_editor(amp.key(), SchematicState::default());
    user.app.state.open_workspace_view(amp.clone());
    user.settle();
    declare(
        &mut user,
        &[
            ("a", PortDirection::In),
            ("b", PortDirection::In),
            ("y", PortDirection::Out),
        ],
    );
    user.app.state.open_workspace_view(top.clone());
    user.settle();
    let x1 = place_wired_amp(&mut user, Point::new(200, 100));
    user.app.state.sync_active_schematic_to_workspace();
    user.settle();
    (user, top, amp, x1)
}

/// A plain cell with a generated symbol, placed and wired, gains a port: its
/// wires follow the pins the redrawn symbol moves and lie square.
#[test]
fn a_port_added_to_a_placed_cell_keeps_its_wires_on_their_pins() {
    let (mut user, top, amp, x1) = placed_amp();
    user.app.state.open_workspace_view(amp);
    user.settle();
    declare(&mut user, &[("en", PortDirection::In)]);
    user.app.state.open_workspace_view(top);
    user.settle();

    let after = drawn_pins(&user, x1);
    for name in ["a", "b", "y"] {
        let (_, at) = pin(&after, name);
        assert_eq!(ends_at(&user, at), 1, "{name}'s wire stays on it");
    }
    assert_eq!(pin(&after, "a").0, SymbolPinSide::Left);
    assert_eq!(pin(&after, "y").0, SymbolPinSide::Right);
    assert_eq!(ends_at(&user, pin(&after, "en").1), 0);
    assert_square(&user);
    assert_leave_outward(&user, &after);
    assert!(stale(&user).is_empty());
    let line = deck_line(&user, "X1").expect("the deck is written");
    assert_eq!(line.split_whitespace().count(), 6, "{line}");
    assert_eq!(
        user.app.state.model.schematic.undo_description(),
        Some(STEP)
    );
}

/// A cell with two wired copies gains two inputs, so its pins move by as much
/// as they stand apart and each wire has to be led clear of the next. Every
/// net stays what it was, and one Undo, in the cell or on the sheet, puts
/// the sheet back as it was drawn.
#[test]
fn two_copies_of_a_cell_that_gains_pins_keep_their_nets() {
    let (mut user, top, amp, x1) = placed_amp();
    let x2 = place_wired_amp(&mut user, Point::new(200, 260));
    let ids = [x1, x2];
    let ends = ids.map(|id| {
        drawn_pins(&user, id).into_iter().map(move |(name, _, at)| {
            let run = if at.x < 200 { -40 } else { 40 };
            (format!("{name}{id}"), at + Point::new(run, 0))
        })
    });
    for (name, end) in ends.into_iter().flatten().collect::<Vec<_>>() {
        let schematic = &mut user.app.state.model.schematic;
        schematic.add_net_label(end, name);
    }
    user.app.state.sync_active_schematic_to_workspace();
    user.settle();
    let nets = |user: &User| {
        ids.map(|id| {
            let line = deck_line(user, &user.component(id).name).expect("the deck is written");
            let words = line.split_whitespace().map(str::to_ascii_lowercase);
            words.skip(1).take(3).collect::<Vec<_>>()
        })
    };
    let drawn = |user: &User| {
        let document = user.app.state.model.schematic.document();
        (
            document.components.clone(),
            document.wires.clone(),
            document.net_labels.clone(),
            document.junctions.clone(),
        )
    };
    let step = |user: &mut User, front: &CellViewRef, key| {
        user.app.state.open_workspace_view(front.clone());
        user.settle();
        user.app.execute_command_key(key);
        user.settle();
        user.app.state.open_workspace_view(top.clone());
        user.settle();
    };
    let (before, connected) = (drawn(&user), nets(&user));
    assert_eq!(
        connected[0],
        ["a", "b", "y"].map(|pin| format!("{pin}{x1}"))
    );

    user.app.state.open_workspace_view(amp.clone());
    user.settle();
    declare(
        &mut user,
        &[("en", PortDirection::In), ("cm", PortDirection::In)],
    );
    user.app.state.open_workspace_view(top.clone());
    user.settle();
    assert_eq!(nets(&user), connected);
    assert_square(&user);
    let after = drawn(&user);
    assert_ne!(after, before);

    use rspice_app_workbench::workbench::framework::command_registry::ids::{REDO, UNDO};
    step(&mut user, &amp, UNDO);
    assert_eq!(drawn(&user), before, "undone in the cell");
    step(&mut user, &amp, REDO);
    assert_eq!(nets(&user), connected);
    assert_eq!(drawn(&user), after, "redone in the cell");
    step(&mut user, &top, UNDO);
    assert_eq!(drawn(&user), before, "undone on the sheet");
}

/// Deleting the hand-drawn symbol the instances draw, open in front, is one
/// step: the cell gets its generated symbol at once and each wire follows
/// its pin there. Undo puts the drawn symbol and the wires back, also after
/// frames that showed the cell's schematic.
#[test]
fn deleting_a_drawn_symbol_carries_the_wires_and_undoes_as_one_step() {
    let (mut user, top, amp, x1) = placed_amp();
    let symbol = CellViewRef::new(&amp.library, &amp.cell, "symbol");
    draw_by_hand(&mut user, &symbol);
    user.settle();
    let drawn = drawn_pins(&user, x1);
    let drawn_wires = wires(&user);
    for (name, _, at) in &drawn {
        assert_eq!(ends_at(&user, *at), 1, "{name}'s wire is on it");
    }
    let sheet_step = user
        .app
        .state
        .model
        .schematic
        .undo_description()
        .map(str::to_owned);
    user.app.state.open_workspace_view(symbol.clone());
    user.settle();

    user.app.state.project.pending_delete_view = Some((
        symbol.library.clone(),
        symbol.cell.clone(),
        symbol.view.clone(),
    ));
    user.settle();
    for front in [&amp, &top] {
        user.app.state.open_workspace_view(front.clone());
        user.settle();
    }

    let generated = drawn_pins(&user, x1);
    assert_ne!(generated, drawn, "the instance draws the generated symbol");
    for (name, _, at) in &generated {
        assert_eq!(ends_at(&user, *at), 1, "{name}'s wire follows it");
    }
    assert_eq!(
        user.app.state.model.schematic.undo_description(),
        sheet_step.as_deref(),
        "the sheet has no step of its own for it"
    );

    user.app
        .state
        .undo_project_design()
        .expect("the deletion undoes")
        .expect("the deletion is the last step");
    user.settle();
    assert_eq!(drawn_pins(&user, x1), drawn);
    assert_eq!(wires(&user), drawn_wires);

    user.app
        .state
        .redo_project_design()
        .expect("the deletion redoes")
        .expect("the deletion is the next step");
    user.settle();
    assert_eq!(drawn_pins(&user, x1), generated);
}

/// The wires of the drawing at `key` as the project holds it.
fn wires_of(user: &User, key: &str) -> Vec<Vec<Point>> {
    user.app.state.model.workspace.content.schematic_buffers[key]
        .document()
        .wires
        .iter()
        .map(|wire| wire.points.clone())
        .collect()
}

/// A new symbol for a cell two drawings place, neither of them in front, is
/// one step: one Undo puts the symbol and the wires of both drawings back,
/// and one Redo brings all of it again. With one of the drawings edited
/// since, Undo names it and that edit, and takes nothing.
#[test]
fn a_symbol_change_undoes_on_every_drawing_it_reached() {
    use rspice_app_workbench::workbench::framework::command_registry::{CommandAvailability, ids};

    let (mut user, top, amp, _) = placed_amp();
    let mut cell = Cell::new("bench");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    user.app
        .state
        .model
        .library_manager
        .get_library_mut(&top.library)
        .expect("the project library")
        .add_cell(cell);
    let bench = CellViewRef::new(&top.library, "bench", "schematic");
    user.app
        .state
        .model
        .workspace
        .insert_schematic_editor(bench.key(), SchematicState::default());
    user.app.state.open_workspace_view(bench.clone());
    user.settle();
    place_wired_amp(&mut user, Point::new(200, 100));
    user.settle();
    user.app.state.open_workspace_view(amp.clone());
    user.settle();
    let drawn = |user: &User| {
        let symbol = CellViewRef::new(&amp.library, &amp.cell, "symbol");
        (
            user.app
                .state
                .model
                .load_symbol_document(&symbol)
                .expect("the symbol"),
            wires_of(user, &top.key()),
            wires_of(user, &bench.key()),
        )
    };
    let before = drawn(&user);

    draw_by_hand(
        &mut user,
        &CellViewRef::new(&amp.library, &amp.cell, "symbol"),
    );
    user.settle();
    let after = drawn(&user);
    assert_ne!(after.0, before.0);
    assert_ne!(after.1, before.1, "the top's wires follow the pins");
    assert_ne!(after.2, before.2, "the bench's wires follow the pins");

    user.app.execute_command_key(ids::UNDO);
    user.settle();
    assert_eq!(drawn(&user), before);
    user.app.execute_command_key(ids::REDO);
    user.settle();
    assert_eq!(drawn(&user), after);

    user.app.state.open_workspace_view(bench.clone());
    user.settle();
    let schematic = &mut user.app.state.model.schematic;
    schematic.begin_operation("draw wire");
    schematic
        .add_wire(vec![Point::new(400, 400), Point::new(440, 400)])
        .expect("the wire is drawn");
    assert!(schematic.end_operation());
    user.app.state.sync_active_schematic_to_workspace();
    user.app.state.open_workspace_view(amp.clone());
    user.settle();
    let edited = drawn(&user);
    let CommandAvailability::Disabled(why) = user.app.command_availability(ids::UNDO) else {
        panic!("Undo is greyed");
    };
    assert!(
        why.contains("the drawing of bench, which was edited since"),
        "{why}"
    );
    user.app.execute_command_key(ids::UNDO);
    user.settle();
    assert_eq!(drawn(&user), edited, "nothing is taken back");
}

/// Draw `symbol` by hand: the generated one with `a` standing further out
/// and `y` lower.
fn draw_by_hand(user: &mut User, symbol: &CellViewRef) {
    let model = &mut user.app.state.model;
    let mut document = model
        .load_symbol_document(symbol)
        .expect("the generated symbol is read");
    for pin in &mut document.pins {
        let by = match pin.name.as_str() {
            "a" => Point::new(-20, 0),
            "y" => Point::new(0, 40),
            _ => Point::origin(),
        };
        pin.position = pin.position.map(|at| at + by);
    }
    let mut view = model
        .library_manager
        .get_library(&symbol.library)
        .and_then(|library| library.get_cell(&symbol.cell))
        .and_then(|cell| cell.get_view(&symbol.view))
        .expect("the generated symbol")
        .clone();
    document
        .store_in_view(&mut view)
        .expect("the symbol is stored");
    view.metadata.remove("generated");
    view.metadata.remove("ports");
    let mut candidate = model.library_manager.clone();
    candidate
        .edit_library(&symbol.library)
        .expect("the project library")
        .replace_view_metadata(&symbol.cell, &symbol.view, view.metadata);
    rspice_app_state::workbench::app_state::design_history::publish_symbol_definition_candidate(
        model,
        candidate,
        &symbol.library,
        &symbol.cell,
        "draw the symbol",
    )
    .expect("the drawn symbol is saved");
}

/// `flow::MODULE` with an input `en` declared after `inn`.
fn module_with_en() -> String {
    flow::MODULE
        .replace(
            "module vcvs_gain(inp, inn, out, gnd);",
            "module vcvs_gain(inp, inn, en, out, gnd);",
        )
        .replace("input inp, inn;", "input inp, inn, en;")
        .replace(
            "electrical inp, inn, out, gnd;",
            "electrical inp, inn, en, out, gnd;",
        )
}

/// `flow::MODULE` without its port `inn`, which the wired device ties to
/// ground.
fn module_without_inn() -> String {
    flow::MODULE
        .replace(
            "module vcvs_gain(inp, inn, out, gnd);",
            "module vcvs_gain(inp, out, gnd);",
        )
        .replace("input inp, inn;", "input inp;")
        .replace(
            "electrical inp, inn, out, gnd;",
            "electrical inp, out, gnd;",
        )
        .replace("(V(inp) - V(inn))", "V(inp)")
}

/// Write `module` into the device's view and compile it, as the editor and
/// its toolbar do.
fn recompile(user: &mut User, view: &CellViewRef, module: &str) {
    user.app.state.open_workspace_view(view.clone());
    user.settle();
    crate::workbench::app::veriloga_interface_tests::edit_source(&mut user.app, module);
    user.settle();
    flow::compile(user);
}

/// What the latest compile did to its cell's interface.
fn interface_outcome(user: &User) -> rspice_app_state::state::VerilogAInterfaceOutcome {
    user.app
        .state
        .code
        .source_editing
        .veriloga
        .compiles
        .latest_receipt()
        .and_then(|receipt| receipt.interface.clone())
        .expect("the compile states what it did to the interface")
}

/// The ports the cell of `view` declares, by name.
fn cell_ports(user: &User, view: &CellViewRef) -> Vec<String> {
    let cell = user
        .app
        .state
        .model
        .library_manager
        .get_library(&view.library)
        .and_then(|library| library.get_cell(&view.cell))
        .expect("the cell");
    cell.get_view(&view.view)
        .and_then(|view| view.metadata.get("veriloga.ports"))
        .and_then(|encoded| rspice_design::library::metadata::decode_source_view_ports(encoded))
        .expect("the view states its ports")
        .into_iter()
        .map(|port| port.name)
        .collect()
}

/// A Verilog-A module recompiled with a new port: the instance draws it at
/// once, every pin it had stays where it was with its wire on it, the new
/// pin touches no wire, the deck is written, and the strip above the source
/// says what changed and offers Show.
#[test]
fn a_module_recompiled_with_a_new_port_is_drawn_by_its_wired_instance() {
    use rspice_app_state::state::{VerilogAInterfaceChange, VerilogAInterfaceOutcome};

    let (mut user, device) = flow::wired_device();
    let top = user.app.state.model.workspace.content.active_view.clone();
    let x1 = instance_id(&user);
    let before = drawn_pins(&user, x1);
    let deck = deck_line(&user, "X1").expect("the wired device is written");
    let inn_net = deck
        .split_whitespace()
        .nth(2)
        .expect("inn's node")
        .to_owned();

    recompile(&mut user, &device.view, &module_with_en());
    assert_eq!(
        interface_outcome(&user),
        VerilogAInterfaceOutcome::Defined(VerilogAInterfaceChange {
            added: vec!["en".to_owned()],
            removed: Vec::new(),
            parameters: false,
            instances: 1,
        })
    );
    assert!(user.find("Show").is_some(), "the strip offers Show");
    user.click("Show");
    user.settle();
    assert_eq!(user.app.state.model.workspace.content.active_view, top);
    assert!(
        user.app
            .state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_component(x1),
        "Show selects the instance the compile changed"
    );

    let after = drawn_pins(&user, x1);
    for name in ["inp", "inn", "out", "gnd"] {
        let (_, at) = pin(&after, name);
        assert_eq!(pin(&before, name).1, at, "{name} stays where it was");
        assert_eq!(ends_at(&user, at), 1, "{name}'s wire stays on it");
    }
    let (_, en_at) = pin(&after, "en");
    assert!(
        wires(&user).iter().all(|points| !points.contains(&en_at)),
        "the new pin touches no wire"
    );
    assert_square(&user);
    assert_leave_outward(&user, &after);
    assert!(stale(&user).is_empty());
    let line = deck_line(&user, "X1").expect("the deck is written");
    let nodes = line.split_whitespace().collect::<Vec<_>>();
    assert_eq!(nodes[2], inn_net, "{line}");
    assert_ne!(nodes[3], inn_net, "en is its own node: {line}");
    assert_eq!(
        user.app.state.model.schematic.undo_description(),
        Some(STEP)
    );
}

/// The compile that gave the cell a port and the instance update that drew
/// it are one step: Undo on the sheet takes both back, the cell's ports and
/// the instance's pins together, and Redo puts both back.
#[test]
fn a_recompile_and_the_instances_it_updates_are_one_undo_step() {
    use rspice_app_workbench::workbench::framework::command_registry::ids;

    let (mut user, device) = flow::wired_device();
    let top = user.app.state.model.workspace.content.active_view.clone();
    let x1 = instance_id(&user);
    recompile(&mut user, &device.view, &module_with_en());
    user.app.state.open_workspace_view(top);
    user.settle();
    assert_eq!(
        cell_ports(&user, &device.view),
        ["inp", "inn", "en", "out", "gnd"]
    );
    assert_eq!(drawn_pins(&user, x1).len(), 5);

    assert!(user.app.command_key_enabled(ids::UNDO));
    user.app.execute_command_key(ids::UNDO);
    user.settle();
    assert_eq!(
        cell_ports(&user, &device.view),
        ["inp", "inn", "out", "gnd"],
        "the cell's ports come back with the instance"
    );
    let undone = drawn_pins(&user, x1);
    assert_eq!(undone.len(), 4, "{undone:?}");
    for name in ["inp", "inn", "out", "gnd"] {
        assert_eq!(
            ends_at(&user, pin(&undone, name).1),
            1,
            "{name}'s wire is on it"
        );
    }

    user.app.execute_command_key(ids::REDO);
    user.settle();
    assert_eq!(
        cell_ports(&user, &device.view),
        ["inp", "inn", "en", "out", "gnd"]
    );
    assert_eq!(drawn_pins(&user, x1).len(), 5);
}

/// The starter, compilation, bus and scalar connections, export and project
/// reader all have to agree on the same ports at the same coordinates.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_compiled_bus_and_its_placed_symbols_survive_reload_and_guard_port_removal() {
    use rspice_app_code::workbench::app::dialogs::library::new_veriloga_device::open_new_veriloga_device_form_in;
    use rspice_app_services::workbench::lifecycle::project_lifecycle::{
        DestinationAuthority, SaveScope, save_native,
    };
    use rspice_app_state::state::{
        BusDeclaration, VerilogAInterfaceOutcome, library_cell_placement_candidates,
    };

    let (mut user, top) = flow::new_project();
    let mut place = |name: &str, source: &str, x, y| {
        let state = &mut user.app.state;
        open_new_veriloga_device_form_in(&state.model, &mut state.code.new_veriloga_device);
        let form = &mut state.code.new_veriloga_device;
        form.library.clone_from(&top.library);
        form.name = name.to_owned();
        form.ports.clear();
        let view = user
            .app
            .commit_new_veriloga_device()
            .expect("empty starter");
        recompile(&mut user, &view, source);
        user.app.state.open_workspace_view(top.clone());
        user.settle();
        let model = &mut user.app.state.model;
        let candidate = library_cell_placement_candidates(&model.library_manager, &model.workspace)
            .into_iter()
            .find(|candidate| candidate.cell == name && candidate.ready)
            .expect("compiled device is on the shelf");
        let id = model
            .schematic
            .add_library_cell_component(Point::new(x, y), candidate.binding);
        (view, id)
    };
    let (source, driver) = place(
        "receiver",
        "module receiver(output reg [7:0] rx, output reg valid, output reg bad);
        initial begin rx = 8'h5a; valid = 1; bad = 0; end
        endmodule\n",
        200,
        200,
    );
    let (_, checker) = place("scoreboard", "module scoreboard(input [7:0] rx, input valid, input bad, output reg pass, output reg fail);
        always @(*) begin pass = valid && !bad && (rx == 8'h5a); fail = bad; end
        endmodule\n", 480, 260);
    let selection = &mut user.app.state.model.schematic.session.editor.selection;
    selection.select_component(driver);
    selection.select_component(checker);
    user.app
        .execute_command_key(DesignCommand::AlignMatchingPins.key());
    let pins = |user: &User| [driver, checker].map(|id| drawn_pins(user, id));
    let before = pins(&user);
    let link = |name| before.each_ref().map(|pins| pin(pins, name).1);
    let [from, to] = link("rx[7:0]");
    let schematic = &mut user.app.state.model.schematic;
    schematic
        .add_bus(
            vec![from, to],
            Some(BusDeclaration::parse("rx[7:0]").expect("bus name")),
        )
        .expect("bus");
    for name in ["valid", "bad"] {
        let [from, to] = link(name);
        assert_eq!(from.y, to.y, "the pin rows line up");
        schematic.add_wire(vec![from, to]).expect("scalar wire");
    }
    for name in ["pass", "fail"] {
        schematic.add_net_label(pin(&before[1], name).1, name.to_owned());
    }
    user.settle();
    crate::feature_tests::desktop_review::capture(&mut user.app, "vector-link");
    let cards = |user: &User| ["X1", "X2"].map(|name| deck_line(user, name).expect("export"));
    let deck = cards(&user);
    for line in &deck {
        assert!(
            line.to_ascii_lowercase()
                .contains("rx#7 rx#6 rx#5 rx#4 rx#3 rx#2 rx#1 rx#0"),
            "{line}"
        );
    }
    let path = std::env::temp_dir().join(format!("rspice-bus-{}.rspiceproj", uuid::Uuid::new_v4()));
    save_native(
        &mut user.app.state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::UserSelected,
    )
    .expect("save");
    drop(user);
    let mut reopened = User::new(RSpiceApp::test_instance());
    assert!(reopened.app.state.load_project_from_path(&path));
    reopened.app.state.open_workspace_view(top);
    reopened.settle();
    assert_eq!(pins(&reopened), before);
    assert_eq!(cards(&reopened), deck);
    recompile(
        &mut reopened,
        &source,
        "module receiver(output reg valid, output reg bad);
        initial begin valid = 1; bad = 0; end
        endmodule\n",
    );
    assert_eq!(
        interface_outcome(&reopened),
        VerilogAInterfaceOutcome::Held {
            removed: vec!["rx[7:0]".to_owned()],
            instances: 1,
        }
    );
    drop(reopened);
    let _ = std::fs::remove_file(path);
}

/// A recompile that drops a port a wire holds on a placed instance changes
/// nothing about the ports: the cell keeps them, the instance keeps its pin
/// and its wire, the strip says why with Update symbol and instances beside
/// it, and Problems lists it. Pressing it takes the pin off the cell and the
/// instance and leaves the wire where it was, attached to nothing.
#[test]
fn a_recompile_that_drops_a_wired_port_waits_to_be_asked() {
    use rspice_app_state::state::{VerilogAInterfaceChange, VerilogAInterfaceOutcome};

    let (mut user, device) = flow::wired_device();
    let top = user.app.state.model.workspace.content.active_view.clone();
    let x1 = instance_id(&user);
    let inn_at = pin(&drawn_pins(&user, x1), "inn").1;

    recompile(&mut user, &device.view, &module_without_inn());
    assert_eq!(
        interface_outcome(&user),
        VerilogAInterfaceOutcome::Held {
            removed: vec!["inn".to_owned()],
            instances: 1,
        }
    );
    assert_eq!(
        cell_ports(&user, &device.view),
        ["inp", "inn", "out", "gnd"]
    );
    let receipt = user
        .app
        .state
        .code
        .source_editing
        .veriloga
        .compiles
        .latest_receipt()
        .expect("the compile's receipt");
    assert!(
        receipt
            .diagnostics
            .iter()
            .any(|finding| finding.code() == "VA-INTERFACE-PORTS-HELD"),
        "Problems lists the held ports"
    );
    user.app.state.open_workspace_view(top.clone());
    user.settle();
    assert_eq!(
        pin(&drawn_pins(&user, x1), "inn").1,
        inn_at,
        "the pin stays"
    );
    assert_eq!(ends_at(&user, inn_at), 1);

    user.app.state.open_workspace_view(device.view.clone());
    user.settle();
    assert!(
        user.find("Update symbol and instances").is_some(),
        "the strip offers to take the pin off"
    );
    user.click("Update symbol and instances");
    user.settle();
    assert_eq!(
        interface_outcome(&user),
        VerilogAInterfaceOutcome::Defined(VerilogAInterfaceChange {
            added: Vec::new(),
            removed: vec!["inn".to_owned()],
            parameters: false,
            instances: 1,
        })
    );
    assert_eq!(cell_ports(&user, &device.view), ["inp", "out", "gnd"]);
    user.app.state.open_workspace_view(top.clone());
    user.settle();
    let after = drawn_pins(&user, x1);
    assert!(
        after.iter().all(|(name, _, _)| name != "inn"),
        "the instance no longer draws inn: {after:?}"
    );
    assert_eq!(ends_at(&user, inn_at), 1, "inn's wire is left where it was");
}

/// A vendor subcircuit's symbol made again after its pins changed: the
/// placed instance draws the new pins, kept pins keep their wires, the
/// removed pin's wire is left open, and the deck is written.
#[test]
fn a_model_bound_symbol_made_again_is_drawn_by_its_instance() {
    let dir = std::env::temp_dir().join(format!("rspice-follow-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a scratch folder");
    let lib = dir.join("opa_core.lib");
    let set_vendor = |user: &mut User, ports: &[&str]| {
        use rspice_app_state::state::model_library::{
            ModelLibrary, ModelLibraryManager, ModelSubcircuitInterface,
        };
        std::fs::write(
            &lib,
            format!(
                ".subckt OPA_CORE {}\nE1 out 0 inp inn 1e5\nR1 vcc 0 1meg\n.ends OPA_CORE\n",
                ports.join(" ")
            ),
        )
        .expect("the vendor file is written");
        let mut vendor = ModelLibrary::new("vendor_analog");
        vendor.subcircuits.insert(
            "OPA_CORE".to_owned(),
            ModelSubcircuitInterface {
                name: "OPA_CORE".to_owned(),
                ports: ports.iter().map(|port| (*port).to_owned()).collect(),
                parameter_defaults: Default::default(),
                description: None,
                file_path: Some(lib.clone()),
                source_line: Some(1),
                section: None,
                calls: Vec::new(),
                power_mosfet: None,
            },
        );
        let mut models = ModelLibraryManager::new();
        models.add_library(vendor);
        user.app.state.model.model_library_manager = models;
    };
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Design);
    let mut user = User::new(app);
    set_vendor(&mut user, &["inp", "inn", "out", "vcc", "vee"]);
    user.settle();
    user.app
        .execute_command_key(DesignCommand::SymbolForSubcircuit.key());
    user.settle();
    user.click("Create and place");
    user.settle();
    let binding = user
        .app
        .state
        .model
        .schematic
        .session
        .editor
        .pending_library_cell
        .as_ref()
        .map(|pending| pending.binding.clone())
        .expect("the new part is on the cursor");
    user.app.state.model.schematic.cancel_tool();
    let x1 = user
        .app
        .state
        .model
        .schematic
        .add_library_cell_component(Point::new(200, 100), binding);
    for (index, (name, side, at)) in drawn_pins(&user, x1).into_iter().enumerate() {
        let out = match side {
            SymbolPinSide::Left => Point::new(-40, 0),
            SymbolPinSide::Right => Point::new(40, 0),
            SymbolPinSide::Top => Point::new(0, -40),
            SymbolPinSide::Bottom => Point::new(0, 40),
        };
        let document = user.app.state.model.schematic.document_mut_for_test();
        let wire = 7950 + index as u64;
        document.wires.push(Wire::segment(wire, at, at + out));
        document.connections.push(WireConnection {
            wire_id: wire,
            point_index: 0,
            component_id: x1,
            terminal_name: name.clone(),
        });
        document.net_labels.push(NetLabel::new(
            7980 + index as u64,
            at + out,
            format!("N_{name}"),
        ));
    }
    user.app.state.model.schematic.clear_undo_history();
    user.app.state.sync_active_schematic_to_workspace();
    user.settle();
    let vee_at = pin(&drawn_pins(&user, x1), "vee").1;

    set_vendor(&mut user, &["inp", "inn", "en", "out", "vcc"]);
    user.app
        .execute_command_key(DesignCommand::SymbolForSubcircuit.key());
    user.settle();
    user.click("Create and place");
    user.settle();
    user.app.state.model.schematic.cancel_tool();
    user.settle();

    let after = drawn_pins(&user, x1);
    for name in ["inp", "inn", "out", "vcc"] {
        let (_, at) = pin(&after, name);
        assert_eq!(ends_at(&user, at), 1, "{name}'s wire stays on it");
    }
    assert!(after.iter().all(|(name, _, _)| name != "vee"));
    assert_eq!(ends_at(&user, vee_at), 1, "vee's wire is left open");
    assert_eq!(ends_at(&user, pin(&after, "en").1), 0);
    assert_square(&user);
    assert_leave_outward(&user, &after);
    assert!(stale(&user).is_empty());
    let line = deck_line(&user, "X1").expect("the deck is written");
    let nodes = line.split_whitespace().collect::<Vec<_>>();
    assert_eq!(
        [nodes[1], nodes[2], nodes[4], nodes[5]],
        ["N_inp", "N_inn", "N_out", "N_vcc"],
        "{line}"
    );
    assert_eq!(
        user.app.state.model.schematic.undo_description(),
        Some(STEP)
    );
    let _ = std::fs::remove_dir_all(&dir);
}
