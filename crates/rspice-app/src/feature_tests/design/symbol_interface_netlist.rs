//! The deck a placed part is written into follows its cell's interface,
//! whatever order its symbol draws the pins in, for each thing a symbol can
//! stand for: a schematic, a Verilog-A module and a subcircuit. The prefix a
//! symbol sets names the parts placed from it, and the deck writes the X a
//! subcircuit instance needs in front. A symbol drawn before its cell has a
//! schematic is its own interface: a pin renamed there carries its name into
//! the port Create schematic pins makes.

use crate::feature_tests::replay::Replay;
use crate::workbench::RSpiceApp;
use crate::workbench::app::project_transactions::open_new_project_dialog;
use crate::workbench::app::veriloga_flow_tests as flow;
use rspice_app_design::workbench::app::actions::workspace::symbol_document::{
    commit_active_symbol_edit, record_symbol_edit,
};
use rspice_app_state::state::{
    Cell, CellViewRef, NetLabel, Point, PortDirection, SchematicState, SymbolDocument,
    SymbolEditorMetadata, SymbolPin, View, ViewType, Wire, WireConnection,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_design::symbol::edit::SymbolCommitIntent;
use rspice_design_model::symbol_pin::SymbolPinSide;
use std::collections::BTreeMap;

fn netlist(app: &RSpiceApp) -> String {
    rspice_app_code::workbench::menu_bar::netlist_export::build_menu_netlist_in(
        &app.state.model,
        app.state.workbench.messages(),
    )
    .map(|generated| generated.source)
    .unwrap_or_else(|reasons| panic!("the deck is written: {}", reasons.join(" | ")))
}

/// The card of the instance named `instance` in `deck`, and each formal of
/// its master's `.subckt` with the node the card gives it.
fn instance_card(deck: &str, instance: &str) -> Vec<(String, String)> {
    let card = deck
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .find(|tokens| {
            tokens
                .first()
                .is_some_and(|name| name.eq_ignore_ascii_case(instance))
        })
        .unwrap_or_else(|| panic!("no card for {instance} in\n{deck}"));
    let formals = |master: &str| {
        deck.lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>())
            .find(|tokens| {
                tokens.len() > 1
                    && tokens[0].eq_ignore_ascii_case(".subckt")
                    && tokens[1].eq_ignore_ascii_case(master)
            })
            .map(|tokens| {
                tokens[2..]
                    .iter()
                    .take_while(|token| !token.contains('=') && !token.ends_with(':'))
                    .map(|token| token.to_ascii_lowercase())
                    .collect::<Vec<_>>()
            })
    };
    let (master, formals) = card
        .iter()
        .enumerate()
        .skip(1)
        .find_map(|(index, token)| formals(token).map(|formals| (index, formals)))
        .unwrap_or_else(|| panic!("{instance} names no master in\n{deck}"));
    formals
        .into_iter()
        .zip(card[1..master].iter().map(|node| node.to_ascii_lowercase()))
        .collect()
}

fn new_project() -> Replay {
    let mut app = RSpiceApp::test_instance();
    open_new_project_dialog(&mut app.state);
    app.state.project.new_project.name = "untitled".to_owned();
    let params = app.state.project.new_project.params();
    app.state
        .create_new_project_with(&params)
        .expect("the default identity creates a project");
    app.state.project.new_project = Default::default();
    app.state.workbench.activate(Workspace::Design);
    let mut replay = Replay::of(app);
    replay.frames(Vec::new());
    replay
}

fn open(replay: &mut Replay, view: &CellViewRef) {
    replay.app.state.open_workspace_view(view.clone());
    replay.app.state.workbench.activate(Workspace::Design);
    replay.frames(Vec::new());
}

/// Edit the symbol in front as the symbol editor does, as one undo step:
/// `edit` changes the drawing and its editor data and answers the pins it
/// renamed, old name to new.
fn edit_symbol(
    replay: &mut Replay,
    step: &str,
    edit: impl FnOnce(&mut SymbolDocument, &mut SymbolEditorMetadata) -> BTreeMap<String, String>,
) {
    let state = &mut replay.app.state;
    let before = state.model.load_active_symbol_document().expect("loads");
    let mut metadata = state
        .model
        .load_symbol_editor_metadata(&state.model.workspace.content.active_view, &before)
        .expect("its editor data loads");
    let mut edited = before.clone();
    let renames = edit(&mut edited, &mut metadata);
    record_symbol_edit(&mut state.design.symbol, &state.model, &before, step);
    commit_active_symbol_edit(
        &mut state.design.symbol,
        &mut state.model,
        &mut state.workbench,
        &edited,
        &metadata,
        &SymbolCommitIntent { renames },
    )
    .expect("the edit commits");
    replay.frames(Vec::new());
}

/// Where a pin's wire runs to: straight out from the body.
fn outward(side: SymbolPinSide) -> Point {
    match side {
        SymbolPinSide::Left => Point::new(-40, 0),
        SymbolPinSide::Right => Point::new(40, 0),
        SymbolPinSide::Top => Point::new(0, -40),
        SymbolPinSide::Bottom => Point::new(0, 40),
    }
}

/// A new cell `parent` placing `cell` once, as the shelf places it, with
/// each pin wired out to a net label `N_<pin>`; the parent becomes the
/// project's top cell. Answers the name placement gave the part.
fn place_wired(replay: &mut Replay, cell: &CellViewRef) -> String {
    let symbol = CellViewRef::new(&cell.library, &cell.cell, "symbol");
    let document = replay
        .app
        .state
        .model
        .load_symbol_document(&symbol)
        .expect("the symbol loads");
    let top = CellViewRef::new(&cell.library, "parent", "schematic");
    let mut top_cell = Cell::new("parent");
    top_cell.add_view(View::new("schematic", ViewType::Schematic));
    replay
        .app
        .state
        .model
        .library_manager
        .get_library_mut(&cell.library)
        .expect("the project library")
        .add_cell(top_cell);
    let binding = rspice_app_state::state::library_cell_placement_candidates(
        &replay.app.state.model.library_manager,
        &replay.app.state.model.workspace,
    )
    .into_iter()
    .find(|candidate| candidate.library == cell.library && candidate.cell == cell.cell)
    .expect("the cell is on the shelf")
    .binding;
    let mut sheet = SchematicState::default();
    let id = sheet.add_library_cell_component(Point::origin(), binding);
    let drawing = sheet.document_mut_for_test();
    for (index, pin) in document.pins.iter().enumerate() {
        let at = pin.position.expect("placed") - document.origin;
        let end = at + outward(pin.side);
        let wire = 950 + index as u64;
        drawing.wires.push(Wire::segment(wire, at, end));
        drawing.connections.push(WireConnection {
            wire_id: wire,
            point_index: 0,
            component_id: id,
            terminal_name: pin.name.clone(),
        });
        drawing.net_labels.push(NetLabel::new(
            980 + index as u64,
            end,
            format!("N_{}", pin.name),
        ));
    }
    let name = sheet
        .document()
        .components
        .iter()
        .find(|component| component.id == id)
        .expect("placed")
        .name
        .clone();
    replay
        .app
        .state
        .model
        .workspace
        .insert_schematic_editor(top.key(), sheet);
    replay.app.state.model.workspace.content.project.top_cell = "parent".to_owned();
    open(replay, &top);
    name
}

/// Each formal wired to the label named for it.
fn wired_by_name(card: &[(String, String)]) -> bool {
    card.iter()
        .all(|(formal, node)| *node == format!("n_{formal}"))
}

/// A schematic cell's part is written with its ports in the schematic's
/// order, each on the net wired to it, after its symbol draws its pins in
/// another order. The symbol's prefix names the part (U1), and the deck
/// writes the X its subcircuit instance needs (XU1).
#[test]
fn a_schematic_cells_part_follows_its_ports_and_is_named_with_its_symbols_prefix() {
    let mut replay = new_project();
    let cell = replay.app.state.model.workspace.content.active_view.clone();
    let pins = [
        ("IN", PortDirection::In),
        ("OUT", PortDirection::Out),
        ("VDD", PortDirection::Supply),
        ("VSS", PortDirection::InOut),
    ]
    .map(|(name, direction)| SymbolPin::new(name, direction, None));
    let model = &mut replay.app.state.model;
    let area = model.schematic_drawing_area(&model.workspace.content.active_view.clone());
    let outcome = model
        .schematic
        .declare_ports_for_symbol_pins(&pins, "Place pins", area)
        .expect("the schematic takes the ports");
    assert!(outcome.refused.is_empty(), "{:?}", outcome.refused);
    replay.frames(Vec::new());

    open(
        &mut replay,
        &CellViewRef::new(&cell.library, &cell.cell, "symbol"),
    );
    edit_symbol(&mut replay, "Reorder pins", |document, metadata| {
        document.pins.reverse();
        metadata.reference_prefix = "U".to_owned();
        BTreeMap::new()
    });

    let name = place_wired(&mut replay, &cell);
    assert_eq!(name, "U1");
    let card = instance_card(&netlist(&replay.app), "XU1");
    assert_eq!(
        card.iter()
            .map(|(formal, _)| formal.as_str())
            .collect::<Vec<_>>(),
        ["in", "out", "vdd", "vss"],
        "the schematic's port order"
    );
    assert!(wired_by_name(&card), "{card:?}");
}

/// A Verilog-A module's part is written in the module's port order however
/// its symbol orders the pins: reversing them changes no card.
#[test]
fn a_veriloga_modules_part_follows_the_modules_ports() {
    let (mut user, device) = flow::wired_device();
    let top = user.app.state.model.workspace.content.active_view.clone();
    let cards = |deck: &str| {
        deck.lines()
            .filter(|line| !line.trim_start().starts_with('*'))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let before = cards(&netlist(&user.app));

    let symbol = CellViewRef::new(&device.view.library, &device.view.cell, "symbol");
    user.app.state.open_workspace_view(symbol);
    user.app.state.workbench.activate(Workspace::Design);
    user.settle();
    {
        let state = &mut user.app.state;
        let document = state.model.load_active_symbol_document().expect("loads");
        let metadata = state
            .model
            .load_symbol_editor_metadata(&state.model.workspace.content.active_view, &document)
            .expect("its editor data loads");
        let mut reversed = document.clone();
        reversed.pins.reverse();
        assert_ne!(reversed, document, "the module has pins to reorder");
        commit_active_symbol_edit(
            &mut state.design.symbol,
            &mut state.model,
            &mut state.workbench,
            &reversed,
            &metadata,
            &SymbolCommitIntent::default(),
        )
        .expect("the edit commits");
    }
    user.settle();
    user.app.state.open_workspace_view(top);
    user.settle();

    assert_eq!(cards(&netlist(&user.app)), before);
}

/// A symbol drawn while its cell's schematic declares no ports is its own
/// interface: a pin renamed and the pins reordered there are what Create
/// schematic pins declares, and the part placed from the cell is wired by
/// those names.
#[test]
fn a_symbol_first_rename_and_reorder_carry_into_the_ports_and_the_deck() {
    let mut replay = new_project();
    let cell = replay.app.state.model.workspace.content.active_view.clone();
    let symbol = CellViewRef::new(&cell.library, &cell.cell, "symbol");
    replay
        .app
        .state
        .model
        .library_manager
        .get_library_mut(&cell.library)
        .and_then(|library| library.get_cell_mut(&cell.cell))
        .expect("the new project's cell")
        .add_view(View::new("symbol", ViewType::Symbol));
    open(&mut replay, &symbol);
    edit_symbol(&mut replay, "Draw pins", |document, _| {
        document.pins = vec![
            SymbolPin::new("A", PortDirection::In, Some(Point::new(-40, 0)))
                .with_side(SymbolPinSide::Left),
            SymbolPin::new("B", PortDirection::Out, Some(Point::new(40, 0)))
                .with_side(SymbolPinSide::Right),
        ];
        BTreeMap::new()
    });
    edit_symbol(&mut replay, "Rename pin B", |document, _| {
        document.pins[1].name = "Y".to_owned();
        document.pins.reverse();
        BTreeMap::from([("B".to_owned(), "Y".to_owned())])
    });

    replay.app.execute_command_key(
        rspice_app_design::workbench::design::commands::DesignCommand::SymbolCreateSchematicPins
            .key(),
    );
    replay.frames(Vec::new());
    let rspice_app_state::state::SymbolInterface::Declared(ports) =
        replay.app.state.model.symbol_interface(&symbol)
    else {
        panic!(
            "Create schematic pins declared no port: {:?}",
            replay.app.state.prompt_text()
        );
    };
    assert_eq!(
        ports
            .iter()
            .map(|port| (port.name.as_str(), port.direction))
            .collect::<Vec<_>>(),
        [("Y", PortDirection::Out), ("A", PortDirection::In)],
        "the ports the schematic declares"
    );

    let name = place_wired(&mut replay, &cell);
    let written = rspice_vocabulary::hierarchy_path::written_instance_name("X", &name);
    let card = instance_card(&netlist(&replay.app), &written);
    assert_eq!(card.len(), 2, "{card:?}");
    assert!(wired_by_name(&card), "{card:?}");
}

/// A cell that has only its symbol is on the shelf, placed by the symbol
/// and wired by the pins it draws; a run refuses the part by name, saying
/// what the cell still lacks.
#[test]
fn a_symbol_only_cell_is_placed_and_a_run_refuses_it_by_name() {
    let mut replay = new_project();
    let library = replay
        .app
        .state
        .model
        .workspace
        .content
        .active_view
        .library
        .clone();
    let mut symbol = View::new("symbol", ViewType::Symbol);
    SymbolDocument {
        pins: vec![
            SymbolPin::new("IN", PortDirection::In, Some(Point::new(-40, 0)))
                .with_side(SymbolPinSide::Left),
            SymbolPin::new("OUT", PortDirection::Out, Some(Point::new(40, 0)))
                .with_side(SymbolPinSide::Right),
        ],
        ..SymbolDocument::default()
    }
    .store_in_view(&mut symbol)
    .expect("the symbol stores");
    let mut amp = Cell::new("amp");
    amp.add_view(symbol);
    replay
        .app
        .state
        .model
        .library_manager
        .get_library_mut(&library)
        .expect("the project library")
        .add_cell(amp);

    let candidate = rspice_app_state::state::library_cell_placement_candidates(
        &replay.app.state.model.library_manager,
        &replay.app.state.model.workspace,
    )
    .into_iter()
    .find(|candidate| candidate.library == library && candidate.cell == "amp")
    .expect("the shelf offers the cell");
    assert!(candidate.ready, "{}", candidate.unavailable_reason);
    assert_eq!(candidate.view, "symbol");
    assert_eq!(candidate.binding.terminal_order, ["IN", "OUT"]);

    let name = place_wired(&mut replay, &CellViewRef::new(&library, "amp", "symbol"));
    assert_eq!(name, "X1");
    let reasons = rspice_app_code::workbench::menu_bar::netlist_export::build_menu_netlist_in(
        &replay.app.state.model,
        replay.app.state.workbench.messages(),
    )
    .err()
    .expect("the run is refused");
    assert!(
        reasons.iter().any(|reason| reason
            .contains("X1 places amp, which has no schematic, Verilog-A or SPICE view yet")),
        "{reasons:?}"
    );
}

/// A subcircuit's part is written in the `.subckt` line's terminal order
/// however its symbol orders the pins: reversing them changes no node on
/// the instance's card.
#[test]
fn a_subcircuits_part_follows_the_subcircuits_terminals() {
    use rspice_app_design::workbench::design::commands::DesignCommand;
    use rspice_app_state::state::model_library::{
        ModelLibrary, ModelLibraryManager, ModelSubcircuitInterface,
    };
    let dir = std::env::temp_dir().join(format!(
        "rspice-symbol-interface-netlist-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("opa_core.lib");
    std::fs::write(
        &source,
        ".subckt OPA_CORE inp inn out vcc vee\nE1 out 0 inp inn 1e5\nR1 vcc vee 1meg\nR2 inp inn 1meg\n.ends OPA_CORE\n",
    )
    .unwrap();
    let mut replay = Replay::of(RSpiceApp::test_instance());
    let state = &mut replay.app.state;
    state.open_project_session();
    state.workbench.activate(Workspace::Design);
    let mut vendor = ModelLibrary::new("vendor_analog");
    vendor.subcircuits.insert(
        "OPA_CORE".to_owned(),
        ModelSubcircuitInterface {
            name: "OPA_CORE".to_owned(),
            ports: ["inp", "inn", "out", "vcc", "vee"]
                .map(str::to_owned)
                .to_vec(),
            parameter_defaults: Default::default(),
            description: None,
            file_path: Some(source),
            source_line: Some(1),
            section: None,
            calls: Vec::new(),
            power_mosfet: None,
        },
    );
    let mut models = ModelLibraryManager::new();
    models.add_library(vendor);
    state.model.model_library_manager = models;
    let drawing = state.model.workspace.content.active_view.clone();
    replay
        .app
        .execute_command_key(DesignCommand::SymbolForSubcircuit.key());
    replay.click("Create and place", egui::accesskit::Role::Button);
    let binding = replay
        .app
        .state
        .model
        .schematic
        .session
        .editor
        .pending_library_cell
        .as_ref()
        .expect("the part is on the cursor")
        .binding
        .clone();
    replay.app.state.model.schematic.cancel_tool();
    let symbol = CellViewRef::new(&binding.library, &binding.cell, "symbol");
    let document = replay
        .app
        .state
        .model
        .load_symbol_document(&symbol)
        .expect("the symbol loads");
    let id = replay
        .app
        .state
        .model
        .schematic
        .add_library_cell_component(Point::origin(), binding);
    {
        let sheet = replay.app.state.model.schematic.document_mut_for_test();
        for (index, pin) in document.pins.iter().enumerate() {
            let at = pin.position.expect("placed") - document.origin;
            let end = at + outward(pin.side);
            let wire = 7950 + index as u64;
            sheet.wires.push(Wire::segment(wire, at, end));
            sheet.connections.push(WireConnection {
                wire_id: wire,
                point_index: 0,
                component_id: id,
                terminal_name: pin.name.clone(),
            });
            sheet.net_labels.push(NetLabel::new(
                7980 + index as u64,
                end,
                format!("N_{}", pin.name),
            ));
        }
    }
    replay.app.state.sync_active_schematic_to_workspace();
    replay.frames(Vec::new());
    let card = |app: &RSpiceApp| {
        netlist(app)
            .lines()
            .find(|line| {
                line.starts_with(['X', 'x'])
                    && line
                        .split_whitespace()
                        .any(|token| token.eq_ignore_ascii_case("OPA_CORE"))
            })
            .expect("the instance's card")
            .to_owned()
    };
    let before = card(&replay.app);
    let nodes = before
        .split_whitespace()
        .skip(1)
        .take(5)
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>();
    assert_eq!(nodes, ["n_inp", "n_inn", "n_out", "n_vcc", "n_vee"]);

    open(&mut replay, &symbol);
    edit_symbol(&mut replay, "Reorder pins", |document, _| {
        document.pins.reverse();
        BTreeMap::new()
    });
    open(&mut replay, &drawing);
    assert_eq!(card(&replay.app), before);
    let _ = std::fs::remove_dir_all(dir);
}
