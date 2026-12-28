//! Symbol for subcircuit through the whole application: the Design menu's
//! form makes a cell for a loaded subcircuit whose pins are the
//! subcircuit's formals in its own order, and the part it places netlists
//! in that order.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use egui::accesskit::Role;

use crate::feature_tests::replay::Replay;
use crate::workbench::RSpiceApp;
use rspice_app_design::workbench::app::dialogs::subcircuit_symbol::{CREATE, OPEN, PLACE, TITLE};
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_state::state::model_library::{
    DeviceModel, ModelFileChoice, ModelLibrary, ModelLibraryManager, ModelSubcircuitInterface,
    ModelType,
};
use rspice_app_state::state::{
    CellViewRef, ComponentType, LibraryCellInstance, NetLabel, Point, SymbolGraphicTemplate,
    SymbolParameterVisibility, SymbolPinSide, Tool, Wire, WireConnection,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_design::schematic::component::InstanceMultiplicity;

/// The vendor model file both subcircuits are read from, written once per
/// test run: a placed part netlists only when its file declares it.
fn vendor_file() -> &'static Path {
    static FILE: OnceLock<PathBuf> = OnceLock::new();
    FILE.get_or_init(|| {
        let path = std::env::temp_dir().join(format!(
            "rspice-subcircuit-symbol-{}.lib",
            std::process::id()
        ));
        std::fs::write(
            &path,
            ".subckt OPA_CORE inp inn out vcc vee PARAMS: GAIN=1e5\n\
             E1 out 0 inp inn {GAIN}\n\
             .ends OPA_CORE\n\
             .subckt AMP 1 2 99 50 45\n\
             R1 1 2 1k\n\
             .ends AMP\n\
             .subckt pmos_3p3_sab d g s b w=1u l=0.28u nf=1 m=1 sa=0\n\
             M0 d g s b pch w={w} l={l}\n\
             .ends pmos_3p3_sab\n",
        )
        .expect("the vendor file is written");
        path
    })
}

fn subckt(name: &str, ports: &[&str], params: &[(&str, &str)]) -> ModelSubcircuitInterface {
    ModelSubcircuitInterface {
        name: name.to_owned(),
        ports: ports.iter().map(|port| (*port).to_owned()).collect(),
        parameter_defaults: params
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect(),
        description: None,
        file_path: Some(vendor_file().to_path_buf()),
        source_line: Some(1),
        section: None,
        calls: Vec::new(),
        power_mosfet: None,
    }
}

/// An open project, its top schematic in front on Design, holding a vendor
/// op-amp, a vendor amplifier whose nodes are numbered, and a MOS card.
fn vendor_project() -> Replay {
    let mut replay = Replay::of(RSpiceApp::test_instance());
    let state = &mut replay.app.state;
    state.open_project_session();
    state.workbench.activate(Workspace::Design);
    let mut vendor = ModelLibrary::new("vendor_analog");
    vendor.subcircuits.insert(
        "OPA_CORE".to_owned(),
        subckt(
            "OPA_CORE",
            &["inp", "inn", "out", "vcc", "vee"],
            &[("GAIN", "1e5")],
        ),
    );
    vendor.subcircuits.insert(
        "AMP".to_owned(),
        subckt("AMP", &["1", "2", "99", "50", "45"], &[]),
    );
    let mut cmos = ModelLibrary::new("vendor_cmos");
    let mut card = DeviceModel::new("nmos_core", ModelType::Nmos);
    card.file_path = Some(PathBuf::from("/models/cmos.lib"));
    cmos.add_model(card);
    let mut models = ModelLibraryManager::new();
    models.add_library(vendor);
    models.add_library(cmos);
    state.model.model_library_manager = models;
    replay.frames(Vec::new());
    replay
}

/// The part on the cursor, placed at the origin with every pin wired out to
/// a label `N_<pin>`; the deck's line for it.
fn place_wired(replay: &mut Replay) -> String {
    let binding: LibraryCellInstance = replay
        .app
        .state
        .model
        .schematic
        .session
        .editor
        .pending_library_cell
        .as_ref()
        .expect("the new part is on the cursor")
        .binding
        .clone();
    let state = &mut replay.app.state;
    state.model.schematic.cancel_tool();
    let symbol = CellViewRef::new(&binding.library, &binding.cell, "symbol");
    let document = state.model.load_symbol_document(&symbol).expect("symbol");
    let id = state
        .model
        .schematic
        .add_library_cell_component(Point::new(0, 0), binding);
    let drawing = state.model.schematic.document_mut_for_test();
    for (index, pin) in document.pins.iter().enumerate() {
        let at = pin.position.expect("every pin is placed") - document.origin;
        let step = match pin.side {
            SymbolPinSide::Left => Point::new(-40, 0),
            SymbolPinSide::Right => Point::new(40, 0),
            SymbolPinSide::Top => Point::new(0, -40),
            SymbolPinSide::Bottom => Point::new(0, 40),
        };
        let wire = 900 + index as u64;
        drawing.wires.push(Wire::segment(wire, at, at + step));
        drawing.connections.push(WireConnection {
            wire_id: wire,
            point_index: 0,
            component_id: id,
            terminal_name: pin.name.clone(),
        });
        drawing.net_labels.push(NetLabel::new(
            950 + index as u64,
            at + step,
            format!("N_{}", pin.name),
        ));
    }
    state.sync_active_schematic_to_workspace();
    replay.frames(Vec::new());
    let deck = rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_export(
        &replay.app.state.model,
    )
    .map(|exported| exported.netlist)
    .expect("the drawing netlists");
    deck.lines()
        .find(|line| line.trim_start().starts_with("X1 "))
        .unwrap_or_else(|| panic!("no X1 line in\n{deck}"))
        .trim()
        .to_owned()
}

/// From a drawing, the form opens on the subcircuit with its pins listed in
/// the subcircuit's own order; Create and place puts the part on the cursor
/// there, and the deck connects each net to the formal of the pin it is
/// wired to: the inputs are not swapped.
#[test]
fn a_symbol_for_a_subcircuit_places_a_part_whose_deck_keeps_the_subcircuits_order() {
    let mut replay = vendor_project();
    let drawing = replay.app.state.model.workspace.content.active_view.clone();
    replay.app.state.models.selected_model = Some("OPA_CORE".to_owned());
    replay
        .app
        .execute_command_key(DesignCommand::SymbolForSubcircuit.key());
    let shown = replay.frames(Vec::new());
    assert!(
        shown
            .iter()
            .any(|control| control.role == Role::Dialog && control.label == TITLE),
        "the form is drawn"
    );
    for label in [PLACE, OPEN, "Cancel"] {
        assert!(
            shown
                .iter()
                .any(|control| control.role == Role::Button && control.label == label),
            "{label} is in the footer"
        );
    }
    let draft = &replay.app.state.design.subcircuit_symbol;
    assert_eq!(draft.cell_name, "opa_core");
    assert_eq!(
        draft
            .choices
            .iter()
            .map(|choice| choice.name.as_str())
            .collect::<Vec<_>>(),
        ["AMP", "OPA_CORE"],
        "only subcircuits are offered; the MOS card places from the shelf"
    );

    replay.click(PLACE, Role::Button);
    let state = &replay.app.state;
    assert!(
        !state.design.subcircuit_symbol.open,
        "{:?}",
        state.design.subcircuit_symbol.validation_error
    );
    assert_eq!(state.model.workspace.content.active_view, drawing);
    assert_eq!(
        state.model.schematic.session.editor.tool,
        Tool::Place(ComponentType::CellInstance)
    );
    let line = place_wired(&mut replay);
    assert!(
        line.starts_with("X1 N_inp N_inn N_out N_vcc N_vee OPA_CORE"),
        "{line}"
    );
}

/// A symbol for a subcircuit is made and placed whether the project holds a
/// copy of its file or links it, and the run reads the file once, where the
/// test reads the project's model files: a file the test leaves out defines
/// nothing.
#[test]
fn a_symbol_for_a_subcircuit_reads_its_file_among_the_projects_model_files() {
    for copied in [true, false] {
        let mut replay = vendor_project();
        let files = &mut replay.app.state.model.model_library_manager;
        files.remove_library("vendor_analog");
        let file = if copied {
            let text = std::fs::read(vendor_file()).expect("the vendor file");
            files.load_library_bytes("vendor_copy.lib", text, None)
        } else {
            files.load_library_file(vendor_file(), None)
        }
        .expect("the file reads");
        replay.app.state.models.selected_model = Some("OPA_CORE".to_owned());
        replay
            .app
            .execute_command_key(DesignCommand::SymbolForSubcircuit.key());
        replay.frames(Vec::new());
        replay.click(PLACE, Role::Button);
        assert!(
            !replay.app.state.design.subcircuit_symbol.open,
            "{:?}",
            replay.app.state.design.subcircuit_symbol.validation_error
        );
        let line = place_wired(&mut replay);
        assert!(
            line.starts_with("X1 N_inp N_inn N_out N_vcc N_vee OPA_CORE"),
            "{line}"
        );
        for (read, definitions) in [(true, 1), (false, 0)] {
            let model = &mut replay.app.state.model;
            model.sim_setup.model_file_choices = vec![ModelFileChoice {
                enabled: read,
                ..ModelFileChoice::unchosen(&file)
            }];
            let deck = rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_export(model)
                .map(|exported| exported.netlist)
                .expect("the drawing netlists");
            let defined = deck
                .lines()
                .filter(|line| line.to_ascii_uppercase().starts_with(".SUBCKT OPA_CORE"))
                .count();
            assert_eq!(defined, definitions, "copied: {copied}\n{deck}");
            assert!(!deck.contains(".include"), "{deck}");
        }
    }
}

/// A vendor amplifier whose nodes are numbered places as it is: the pins
/// are named 1, 2, 99, 50 and 45, and the deck keeps that order.
#[test]
fn numbered_formals_place() {
    let mut replay = vendor_project();
    replay.app.state.models.selected_model = Some("AMP".to_owned());
    replay
        .app
        .execute_command_key(DesignCommand::SymbolForSubcircuit.key());
    replay.frames(Vec::new());
    assert_eq!(replay.app.state.design.subcircuit_symbol.cell_name, "amp");
    replay.click(PLACE, Role::Button);
    assert!(
        !replay.app.state.design.subcircuit_symbol.open,
        "{:?}",
        replay.app.state.design.subcircuit_symbol.validation_error
    );
    let line = place_wired(&mut replay);
    assert!(line.starts_with("X1 N_1 N_2 N_99 N_50 N_45 AMP"), "{line}");
}

/// Symbol for subcircuit draws an amplifier as every generated amplifier is
/// drawn: `+` and `-` name the inputs, the apex the output and the rails are
/// known by where they stand, so no pin's name is lettered. A vendor that
/// numbers its nodes and lists the inverting input first has its `+` on the
/// node it lists second.
#[test]
fn an_amplifier_marks_its_inputs_and_letters_no_pin_name() {
    let mut replay = vendor_project();
    replay
        .app
        .state
        .model
        .model_library_manager
        .get_library_mut("vendor_analog")
        .and_then(|library| library.subcircuits.get_mut("AMP"))
        .expect("the vendor amplifier")
        .description = Some(
        "Connections: inverting input, non-inverting input, positive power supply, \
         negative power supply, output"
            .to_owned(),
    );
    replay.app.state.models.selected_model = Some("AMP".to_owned());
    replay
        .app
        .execute_command_key(DesignCommand::SymbolForSubcircuit.key());
    replay.click(OPEN, Role::Button);
    let symbol = replay.app.state.model.workspace.content.active_view.clone();
    assert_eq!(symbol.cell, "amp", "Create and open symbol opens it");
    let document = replay
        .app
        .state
        .model
        .load_symbol_document(&symbol)
        .expect("the symbol");
    let at = |name: &str| {
        document
            .pin(name)
            .and_then(|pin| pin.position)
            .map(|position| position - document.origin)
    };
    assert_eq!(at("2"), Some(Point::new(-40, -20)), "+ on the upper input");
    assert_eq!(at("1"), Some(Point::new(-40, 20)));
    assert_eq!(at("45"), Some(Point::new(40, 0)), "the output at the apex");
    assert_eq!(
        at("99"),
        Some(Point::new(0, -40)),
        "the positive rail on top"
    );
    assert_eq!(at("50"), Some(Point::new(0, 40)));
    assert!(
        document.pins.iter().all(|pin| pin.name_hidden),
        "{:?}",
        document.pins
    );
}

/// A foundry transistor's subcircuit, `d g s b` with its sizes on its
/// `.subckt` line, is drawn as the four-terminal MOSFET of the channel its
/// name states, its pins where the built-in transistors put them. Its width,
/// length and fingers are the form's shown fields; `m` is no field, being
/// the instance's own multiplicity, which its `X` line ends with.
#[test]
fn a_foundry_transistor_is_drawn_as_a_mosfet_and_its_line_carries_its_multiplicity() {
    let mut replay = vendor_project();
    let mut pdk = ModelLibrary::new("vendor_pdk");
    pdk.subcircuits.insert(
        "pmos_3p3_sab".to_owned(),
        subckt(
            "pmos_3p3_sab",
            &["d", "g", "s", "b"],
            &[
                ("w", "1u"),
                ("l", "0.28u"),
                ("nf", "1"),
                ("m", "1"),
                ("sa", "0"),
            ],
        ),
    );
    replay
        .app
        .state
        .model
        .model_library_manager
        .add_library(pdk);
    replay.app.state.models.selected_model = Some("pmos_3p3_sab".to_owned());
    replay
        .app
        .execute_command_key(DesignCommand::SymbolForSubcircuit.key());
    replay.frames(Vec::new());
    replay.click(PLACE, Role::Button);
    assert!(
        !replay.app.state.design.subcircuit_symbol.open,
        "{:?}",
        replay.app.state.design.subcircuit_symbol.validation_error
    );
    let binding = replay
        .app
        .state
        .model
        .schematic
        .session
        .editor
        .pending_library_cell
        .as_ref()
        .expect("the transistor is on the cursor")
        .binding
        .clone();
    let symbol = CellViewRef::new(&binding.library, &binding.cell, "symbol");
    let view = replay
        .app
        .state
        .model
        .library_manager
        .get_library(&binding.library)
        .and_then(|library| library.get_cell(&binding.cell))
        .and_then(|cell| cell.get_view("symbol"))
        .expect("the symbol view");
    let definition = rspice_design::model_bound_symbol::load_model_bound_symbol(view)
        .expect("the definition reads")
        .expect("the symbol has a definition");
    assert_eq!(
        definition.graphic_template,
        SymbolGraphicTemplate::PChannelMosfet
    );
    let fields = definition
        .parameter_form
        .sections
        .iter()
        .flat_map(|section| &section.fields)
        .map(|field| (field.key.as_str(), field.visibility))
        .collect::<Vec<_>>();
    assert_eq!(
        fields,
        [
            ("l", SymbolParameterVisibility::Visible),
            ("nf", SymbolParameterVisibility::Visible),
            ("sa", SymbolParameterVisibility::Advanced),
            ("w", SymbolParameterVisibility::Visible),
        ]
    );

    let document = replay
        .app
        .state
        .model
        .load_symbol_document(&symbol)
        .expect("the symbol");
    let at = |name: &str| {
        document
            .pin(name)
            .and_then(|pin| pin.position)
            .map(|position| position - document.origin)
    };
    assert_eq!(at("d"), Some(Point::new(20, -40)), "the drain on top");
    assert_eq!(at("g"), Some(Point::new(-20, 0)), "the gate on the left");
    assert_eq!(at("s"), Some(Point::new(20, 40)), "the source below");
    assert_eq!(at("b"), Some(Point::new(20, 0)), "the bulk on the right");
    assert!(document.pins.iter().all(|pin| pin.name_hidden));

    let line = place_wired(&mut replay);
    assert!(
        line.starts_with("X1 N_d N_g N_s N_b pmos_3p3_sab"),
        "{line}"
    );
    assert!(!line.contains(" m="), "{line}");
    // The part's property sheet offers it, as a built-in part's does.
    let schematic = &mut replay.app.state.model.schematic;
    let placed = schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "X1")
        .expect("the placed transistor")
        .id;
    schematic
        .session
        .editor
        .selection
        .select_only_component(placed);
    replay.frames(Vec::new());
    replay.click("Multiplicity (m)", Role::TextInput);
    replay.key(egui::Key::A, egui::Modifiers::COMMAND);
    replay.type_text("4\n");
    let state = &replay.app.state;
    assert_eq!(
        state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == placed)
            .and_then(|component| component.multiplicity),
        Some(InstanceMultiplicity::new(4.0).expect("a multiplicity"))
    );
    let deck = rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_export(
        &replay.app.state.model,
    )
    .map(|exported| exported.netlist)
    .expect("the drawing netlists");
    let line = deck
        .lines()
        .find(|line| line.trim_start().starts_with("X1 "))
        .unwrap_or_else(|| panic!("no X1 line in\n{deck}"));
    assert!(line.trim_end().ends_with(" m=4"), "{line}");
}

/// Run again on a subcircuit that has its cell, the form says so in one
/// line and Create updates the cell: the next revision of the same binding,
/// with its symbol opened.
#[test]
fn a_cell_of_the_name_is_updated_and_the_form_says_so() {
    let mut replay = vendor_project();
    replay.app.state.models.selected_model = Some("OPA_CORE".to_owned());
    replay
        .app
        .execute_command_key(DesignCommand::SymbolForSubcircuit.key());
    replay.click(OPEN, Role::Button);
    let library = replay
        .app
        .state
        .model
        .workspace
        .content
        .active_view
        .library
        .clone();
    assert_eq!(
        replay.app.state.model.workspace.content.active_view,
        CellViewRef::new(&library, "opa_core", "symbol"),
        "Create and open symbol opens it"
    );

    rspice_app_design::workbench::app::dialogs::subcircuit_symbol::open_subcircuit_symbol_dialog(
        &mut replay.app.state.design.subcircuit_symbol,
        &replay.app.state.model,
        &mut replay.app.state.workbench,
        (None, Some("OPA_CORE")),
        None,
        None,
    );
    let shown = replay.frames(Vec::new());
    let note = format!("{library} already has opa_core: Create updates its symbol.");
    assert!(
        shown
            .iter()
            .any(|control| control.label == note || control.value == note),
        "the footer says the cell exists: {:?}",
        shown
            .iter()
            .map(|control| &control.label)
            .collect::<Vec<_>>()
    );
    replay.click(CREATE, Role::Button);
    assert!(!replay.app.state.design.subcircuit_symbol.open);
    let view = replay
        .app
        .state
        .model
        .library_manager
        .get_library(&library)
        .and_then(|library| library.get_cell("opa_core"))
        .and_then(|cell| cell.get_view("symbol"))
        .expect("the symbol");
    let definition = rspice_app_state::state::load_model_bound_symbol(view)
        .expect("decodes")
        .expect("bound");
    assert_eq!(definition.identity.revision, 2);
}
