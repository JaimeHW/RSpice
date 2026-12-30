//! Creating a cell view through the whole application: New view drawn in the
//! feature's context lent from RSpiceApp, the view it creates there, with
//! what the creation raised answered as the dialog step answers it, and the
//! first commit of a generated symbol through the application's editor.

use egui::accesskit::Role;
use egui::{Context, Key, Modifiers};
use rspice_ui_kit::raster::HeadlessContext as _;

use crate::workbench::RSpiceApp;
use rspice_app_code::workbench::documents::source_editing::{VerilogACellSymbol, symbol_standing};
use rspice_app_project::workbench::app::dialogs::library::LIBRARY_CATALOG_STALE_MESSAGE;
use rspice_app_project::workbench::project::ProjectFeature;
use rspice_app_project::workbench::project::commands::ProjectRequest;
use rspice_app_project::workbench::project::library_dialogs::new_view::{
    CREATABLE_VIEW_TYPES, NEW_VIEW_NAME_MISSING, NameLine, create_new_view, new_view_name_line,
    seeded_symbol_view, view_type_label,
};
use rspice_app_state::state::{
    Cell, CellViewRef, ComponentType, Library, NetNamingPolicy, Point, PortDirection, PortSpec,
    ProjectSourceBundle, ProjectSourceOwner, SchematicState, SymbolDocument, SymbolPin, View,
    ViewType,
};
use rspice_app_state::workbench::preferences::ChoicePreference;
use rspice_design::library::metadata::decode_port_list;

use super::super::replay::Replay;
use super::{in_front, published, shown, with_cx};

/// Create the view the dialog names in the feature's context, with
/// what it raised answered as the dialog step answers it, and whether
/// it was created.
fn create(app: &mut RSpiceApp) -> bool {
    let created = with_cx(app, create_new_view);
    app.after_contribution();
    created
}

fn port(name: &str, direction: PortDirection) -> PortSpec {
    PortSpec {
        name: name.to_owned(),
        direction,
    }
}

fn schematic_with_ports(names: &[&str]) -> SchematicState {
    let mut schematic = SchematicState::default();
    for (index, name) in names.iter().enumerate() {
        let id = schematic.add_component(ComponentType::Port, Point::new(index as i32 * 20, 0));
        schematic
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|component| component.id == id)
            .expect("the placed interface port")
            .value = (*name).to_owned();
    }
    schematic
}

/// New view is a command form: a 420 pt card with Library and Cell on
/// its label/value grid, not a 760 pt transaction with its two facts
/// pushed to the far edge; and an empty name says what Create waits for.
#[test]
fn new_view_is_a_command_form_that_says_what_create_waits_for() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = RSpiceApp::test_instance();
    let mut library = Library::new("form_test");
    let mut cell = Cell::new("amp");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    library.add_cell(cell);
    app.state.model.library_manager.add_library(library);
    app.state
        .project
        .open_new_view_dialog(&app.state.model, "form_test", "amp")
        .expect("writable target");
    app.state.project.new_view_name.clear();

    // Access updates are incremental: keep the latest of every node.
    let mut nodes = std::collections::HashMap::new();
    for _ in 0..4 {
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1440.0, 900.0),
                )),
                ..egui::RawInput::default()
            },
            |ctx| {
                with_cx(&mut app, |cx| {
                    ProjectFeature::process_new_view_dialog(cx, ctx)
                })
            },
        );
        if let Some(update) = output.platform_output.accesskit_update {
            nodes.extend(update.nodes);
        }
    }
    // The modal's own node is the whole screen. The surface is centred
    // on it, and Create ends 12 pt in from the surface's right edge.
    let create = nodes
        .values()
        .find(|node| node.role() == egui::accesskit::Role::Button && node.label() == Some("Create"))
        .and_then(egui::accesskit::Node::bounds)
        .expect("Create has bounds");
    let width = 2.0 * (create.x1 + 12.0) - 1440.0;
    assert!(width <= 524.0, "New view is {width} pt wide");
    // Six types are one list, as Virtuoso's New File form offers them:
    // one control in the Type row, never a row of segments run past the
    // card. Each reads in sentence case; the view keeps its lowercase name.
    assert_eq!(
        CREATABLE_VIEW_TYPES.map(view_type_label),
        [
            "Schematic",
            "Testbench",
            "Symbol",
            "Verilog-A",
            "Verilog-AMS",
            "Verilog"
        ]
    );
    let type_list = nodes
        .values()
        .find(|node| node.role() == egui::accesskit::Role::ComboBox && node.label() == Some("Type"))
        .and_then(egui::accesskit::Node::bounds)
        .expect("Type is one list");
    assert!(
        !nodes
            .values()
            .any(|node| node.role() == egui::accesskit::Role::RadioButton
                && node.label() == Some("Verilog-AMS")),
        "the types are not segments"
    );
    assert!(nodes.values().any(|node| {
        node.role() == egui::accesskit::Role::TextInput && node.label() == Some("View name")
    }));
    assert!(
        nodes.values().any(|node| {
            node.label() == Some(NEW_VIEW_NAME_MISSING)
                || node.value() == Some(NEW_VIEW_NAME_MISSING)
        }),
        "Create does not say what it waits for"
    );
    // Library, Cell, View name and Type keep one pitch: no blank line
    // stands between the name and the types. Measured at row bottoms, as
    // the kit lays the first fact row out shorter at its top.
    let row = |label: &str| {
        nodes
            .values()
            .filter(|node| node.label() == Some(label))
            .filter_map(egui::accesskit::Node::bounds)
            .map(|bounds| bounds.y1)
            .next()
            .unwrap_or_else(|| panic!("{label} is published"))
    };
    // The kit paints row labels; the Type row stands where its list does.
    let [library, cell, name] = ["Library", "Cell", "View name"].map(row);
    let bottoms = [library, cell, name, type_list.y1];
    for pair in bottoms.windows(2) {
        assert!(
            ((pair[1] - pair[0]) - (bottoms[1] - bottoms[0])).abs() < 1.0,
            "rows are not evenly pitched: {bottoms:?}"
        );
    }
    assert!(matches!(
        new_view_name_line("bad name"),
        Some(NameLine::Refused(_))
    ));
    assert!(new_view_name_line("symbol").is_none());
}

#[test]
fn creating_schematic_view_freezes_current_defaults_into_its_buffer() {
    let mut app = RSpiceApp::test_instance();
    let mut library = Library::new("view_policy_test");
    library.add_cell(Cell::new("filter"));
    app.state.model.library_manager.add_library(library);
    app.state
        .model
        .preferences
        .set_choice(ChoicePreference::NetNamingPolicy, 1)
        .unwrap();
    app.state.project.new_view_library = "view_policy_test".to_owned();
    app.state.project.new_view_cell = "filter".to_owned();
    app.state.project.new_view_name = "schematic".to_owned();
    app.state.project.new_view_type = rspice_app_state::state::ViewType::Schematic;
    app.state.project.new_view_library_revision = app.state.model.library_manager.revision();
    let project_revision_before = app.state.model.workspace.content.project.revision().get();

    let created = create(&mut app);

    assert!(created);
    assert_eq!(
        app.state.model.workspace.content.project.revision().get(),
        project_revision_before + 1
    );
    let key =
        rspice_app_state::state::CellViewRef::new("view_policy_test", "filter", "schematic").key();
    let document = app
        .state
        .model
        .workspace
        .content
        .schematic_buffers
        .get(&key)
        .expect("new schematic view owns an explicit document buffer");
    assert_eq!(
        document.document().document_policy.net_naming,
        NetNamingPolicy::SpiceCompatibleRelaxed
    );
}

#[test]
fn new_symbol_view_reflects_the_cells_current_schematic_interface() {
    let mut app = RSpiceApp::test_instance();
    let mut library = Library::new("interface_test");
    let mut cell = Cell::new("amp");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    library.add_cell(cell);
    app.state.model.library_manager.add_library(library);
    app.state.model.workspace.insert_schematic_editor(
        CellViewRef::new("interface_test", "amp", "schematic").key(),
        schematic_with_ports(&["IN", "OUT"]),
    );
    app.state.project.new_view_library = "interface_test".to_owned();
    app.state.project.new_view_cell = "amp".to_owned();
    app.state.project.new_view_name = "symbol".to_owned();
    app.state.project.new_view_type = ViewType::Symbol;
    app.state.project.new_view_library_revision = app.state.model.library_manager.revision();

    let created = create(&mut app);

    assert!(created, "{:?}", app.state.project.new_view_error);
    let view = app
        .state
        .model
        .library_manager
        .get_library("interface_test")
        .and_then(|library| library.get_cell("amp"))
        .and_then(|cell| cell.get_view("symbol"))
        .expect("the created symbol view");
    assert_eq!(
        view.metadata.get("generated").map(String::as_str),
        Some("ports")
    );
    assert_eq!(
        view.metadata.get("ports").map(String::as_str),
        Some("IN:inout OUT:inout")
    );
    assert_eq!(
        SymbolDocument::load_from_view(view)
            .expect("the seeded symbol document parses")
            .pins
            .iter()
            .map(|pin| pin.name.as_str())
            .collect::<Vec<_>>(),
        ["IN", "OUT"],
        "a symbol created against an existing schematic starts on its ports"
    );
}

/// A project kept in a folder of its own, holding `cell` in the library
/// `parts` with the schematic `sch` on `ports`, and that folder.
fn project_in_a_folder(name: &str, cell: Cell, ports: &[&str]) -> (RSpiceApp, std::path::PathBuf) {
    let folder = rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir(name);
    let mut app = RSpiceApp::test_instance();
    let mut library = Library::new("parts");
    let mut cell = cell;
    cell.add_view(View::new("sch", ViewType::Schematic));
    let drawing = CellViewRef::new("parts", &cell.name, "sch");
    library.add_cell(cell);
    app.state.model.library_manager.add_library(library);
    app.state
        .model
        .workspace
        .insert_schematic_editor(drawing.key(), schematic_with_ports(ports));
    assert!(
        app.state
            .save_project_to_path(&folder.join("parts.rspiceproj"))
    );
    (app, folder)
}

/// Ask New view for a `view_type` view named `view` of `parts/amp`.
fn ask_for(app: &mut RSpiceApp, view: &str, view_type: ViewType) {
    app.state.project.new_view_library = "parts".to_owned();
    app.state.project.new_view_cell = "amp".to_owned();
    app.state.project.new_view_name = view.to_owned();
    app.state.project.new_view_type = view_type;
    app.state.project.new_view_library_revision = app.state.model.library_manager.revision();
}

/// Every file under `folder` with this extension.
fn files_with(folder: &std::path::Path, extension: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder).expect("the folder is listed") {
        let path = entry.expect("the entry is read").path();
        if path.is_dir() {
            found.extend(files_with(&path, extension));
        } else if path.extension().is_some_and(|found| found == extension) {
            found.push(path);
        }
    }
    found
}

/// A source view that is refused leaves no file in the project's folder: one
/// of a read-only project, and one whose starter could not be written.
#[test]
fn a_refused_source_view_leaves_no_file_behind() {
    let (mut app, folder) = project_in_a_folder("refused-view", Cell::new("amp"), &["IN", "OUT"]);
    app.state.model.safe_mode.active = true;
    app.state.model.safe_mode.applied.open_project_read_only = true;
    ask_for(&mut app, "veriloga", ViewType::VerilogA);
    assert!(!create(&mut app));
    assert!(app.state.project.new_view_error.is_some());
    assert_eq!(files_with(&folder, "va"), Vec::<std::path::PathBuf>::new());

    app.state.model.safe_mode.active = false;
    app.state.model.safe_mode.applied.open_project_read_only = false;
    assert!(create(&mut app), "{:?}", app.state.project.new_view_error);
    assert_eq!(files_with(&folder, "va").len(), 1);
    drop(app);
    let _ = std::fs::remove_dir_all(folder);
}

/// The cell's drawing gives a new view its pins whatever the drawing is
/// called. A symbol that holds the same pins in another order agrees with
/// it, since instances are wired by name; one that holds others is refused
/// with each pin that differs named.
#[test]
fn a_new_view_takes_the_drawings_pins_whatever_it_is_called() {
    let pin = |name: &str, direction| PortSpec {
        name: name.to_owned(),
        direction,
    };
    let symbol_of = |app: &RSpiceApp, view: &str| {
        let library = app
            .state
            .model
            .library_manager
            .get_library("parts")
            .unwrap();
        let view = library.get_cell("amp").unwrap().get_view(view).unwrap();
        SymbolDocument::load_from_view(view)
            .expect("the symbol reads")
            .pins
            .into_iter()
            .map(|pin| pin.name)
            .collect::<Vec<_>>()
    };
    let (mut app, folder) = project_in_a_folder("drawn-view", Cell::new("amp"), &["IN", "OUT"]);
    ask_for(&mut app, "symbol", ViewType::Symbol);
    assert!(create(&mut app), "{:?}", app.state.project.new_view_error);
    assert_eq!(symbol_of(&app, "symbol"), ["IN", "OUT"]);
    drop(app);
    let _ = std::fs::remove_dir_all(folder);

    let mut turned = Cell::new("amp");
    turned.add_view(
        seeded_symbol_view(
            "symbol",
            &[
                pin("OUT", PortDirection::InOut),
                pin("IN", PortDirection::InOut),
            ],
        )
        .expect("the symbol seeds"),
    );
    let (mut app, folder) = project_in_a_folder("turned-view", turned, &["IN", "OUT"]);
    ask_for(&mut app, "veriloga", ViewType::VerilogA);
    assert!(create(&mut app), "{:?}", app.state.project.new_view_error);
    let [source] = files_with(&folder, "va").try_into().expect("one source");
    let source = std::fs::read_to_string(source).expect("the source reads");
    assert!(source.contains("(IN, OUT)"), "{source}");
    drop(app);
    let _ = std::fs::remove_dir_all(folder);

    let mut other = Cell::new("amp");
    other.add_view(
        seeded_symbol_view(
            "symbol",
            &[pin("IN", PortDirection::In), pin("EN", PortDirection::In)],
        )
        .expect("the symbol seeds"),
    );
    let (mut app, folder) = project_in_a_folder("other-view", other, &["IN", "OUT"]);
    ask_for(&mut app, "veriloga", ViewType::VerilogA);
    assert!(!create(&mut app));
    let refusal = app.state.project.new_view_error.clone().unwrap_or_default();
    for named in [
        "IN is bidirectional in the drawing and an input on the symbol",
        "OUT is not on the symbol",
        "EN is only on the symbol",
    ] {
        assert!(refusal.contains(named), "{refusal}");
    }
    assert_eq!(files_with(&folder, "va"), Vec::<std::path::PathBuf>::new());
    drop(app);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn first_symbol_editor_commit_takes_the_view_off_the_generated_marker() {
    let mut app = RSpiceApp::test_instance();
    let mut library = Library::new("marker_test");
    let mut cell = Cell::new("amp");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    cell.add_view(
        seeded_symbol_view(
            "symbol",
            &[PortSpec {
                name: "IN".to_owned(),
                direction: PortDirection::In,
            }],
        )
        .expect("the generated symbol seeds"),
    );
    library.add_cell(cell);
    app.state.model.library_manager.add_library(library);
    app.state
        .open_workspace_view(CellViewRef::new("marker_test", "amp", "symbol"));
    let document = app
        .state
        .model
        .load_active_symbol_document()
        .expect("the generated symbol loads into the editor");

    app.state
        .store_active_symbol_document(&document)
        .expect("the editor commits the symbol");

    let view = app
        .state
        .model
        .library_manager
        .get_library("marker_test")
        .and_then(|library| library.get_cell("amp"))
        .and_then(|cell| cell.get_view("symbol"))
        .expect("the committed symbol view");
    assert!(!view.metadata.contains_key("generated"));
    assert!(!view.metadata.contains_key("ports"));
}

/// A hand-drawn symbol is never redrawn, so a port added to its schematic
/// leaves it behind: the status line says which port it has no pin for and
/// names the step that brings it up to date. Opening the drawing is not a
/// change and says nothing, and the symbol itself is left as drawn.
#[test]
fn a_port_added_beside_a_hand_drawn_symbol_says_the_symbol_is_behind() {
    let mut app = RSpiceApp::test_instance();
    let mut library = Library::new("hand_test");
    let mut cell = Cell::new("amp");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    let mut symbol = seeded_symbol_view(
        "symbol",
        &[PortSpec {
            name: "IN".to_owned(),
            direction: PortDirection::In,
        }],
    )
    .expect("the symbol seeds");
    symbol.metadata.remove("generated");
    cell.add_view(symbol);
    library.add_cell(cell);
    app.state.model.library_manager.add_library(library);
    let schematic = CellViewRef::new("hand_test", "amp", "schematic");
    app.state
        .model
        .workspace
        .insert_schematic_editor(schematic.key(), schematic_with_ports(&["IN"]));
    app.state.open_workspace_view(schematic);
    assert_eq!(app.state.model.sync_active_schematic_to_workspace(), None);

    let port = app
        .state
        .model
        .schematic
        .add_component(ComponentType::Port, Point::new(100, 0));
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == port)
        .expect("the placed port")
        .value = "OUT".to_owned();
    let notice = app
        .state
        .model
        .sync_active_schematic_to_workspace()
        .unwrap_or_default();

    assert!(
        notice.contains("no pin for OUT") && notice.contains("Update pins from schematic"),
        "{notice}"
    );
    let view = app
        .state
        .model
        .library_manager
        .get_library("hand_test")
        .and_then(|library| library.get_cell("amp"))
        .and_then(|cell| cell.get_view("symbol"))
        .expect("the symbol view");
    assert_eq!(
        SymbolDocument::load_from_view(view)
            .expect("the symbol parses")
            .pins
            .iter()
            .map(|pin| pin.name.as_str())
            .collect::<Vec<_>>(),
        ["IN"],
        "the hand-drawn symbol is left as drawn"
    );
    assert_eq!(app.state.model.sync_active_schematic_to_workspace(), None);
}

#[test]
fn unsupported_view_type_is_rejected_before_project_mutation() {
    let mut app = RSpiceApp::test_instance();
    let mut library = Library::new("view_policy_test");
    library.add_cell(Cell::new("filter"));
    app.state.model.library_manager.add_library(library);
    app.state.project.new_view_library = "view_policy_test".to_owned();
    app.state.project.new_view_cell = "filter".to_owned();
    app.state.project.new_view_name = "doc".to_owned();
    app.state.project.new_view_type = rspice_app_state::state::ViewType::Document;
    app.state.project.new_view_library_revision = app.state.model.library_manager.revision();

    let created = create(&mut app);

    assert!(!created);
    assert!(
        app.state
            .model
            .library_manager
            .get_library("view_policy_test")
            .and_then(|library| library.get_cell("filter"))
            .is_some_and(|cell| cell.get_view("doc").is_none())
    );
    assert!(
        app.state
            .project
            .new_view_error
            .as_deref()
            .is_some_and(|error| error.contains("production editor"))
    );
}

#[test]
fn new_view_rejects_accented_canonical_collision_without_mutation() {
    let mut app = RSpiceApp::test_instance();
    let mut library = Library::new("identity_test");
    let mut cell = Cell::new("filter");
    cell.add_view(View::new("Mod\u{e8}le", ViewType::Symbol));
    library.add_cell(cell);
    app.state.model.library_manager.add_library(library);
    app.state.project.new_view_library = "identity_test".to_owned();
    app.state.project.new_view_cell = "filter".to_owned();
    app.state.project.new_view_name = "MOD\u{c8}LE".to_owned();
    app.state.project.new_view_type = ViewType::Schematic;
    app.state.project.new_view_library_revision = app.state.model.library_manager.revision();
    let buffers_before = app.state.model.workspace.content.schematic_buffers.len();

    let created = create(&mut app);

    assert!(!created);
    let cell = app
        .state
        .model
        .library_manager
        .get_library("identity_test")
        .and_then(|library| library.get_cell("filter"))
        .expect("identity cell remains");
    assert_eq!(cell.view_count(), 1);
    assert!(cell.get_view("Mod\u{e8}le").is_some());
    assert_eq!(
        app.state.model.workspace.content.schematic_buffers.len(),
        buffers_before
    );
    assert!(
        app.state
            .project
            .new_view_error
            .as_deref()
            .is_some_and(|error| error.contains("clashes with an existing view"))
    );
}

#[test]
fn creating_veriloga_view_atomically_retains_contract_and_opens_exact_editor() {
    let mut app = RSpiceApp::test_instance();
    let mut library = Library::new("behavioral_models");
    let mut cell = Cell::new("precision_amp");
    let mut symbol = View::new("symbol", ViewType::Symbol);
    let symbol_document = SymbolDocument {
        pins: vec![
            SymbolPin::new("inp", PortDirection::In, None),
            SymbolPin::new("inn", PortDirection::In, None),
            SymbolPin::new("out", PortDirection::Out, None),
            SymbolPin::new("vss", PortDirection::Supply, None),
        ],
        ..SymbolDocument::default()
    };
    symbol_document.store_in_view(&mut symbol).unwrap();
    cell.add_view(symbol);
    library.add_cell(cell);
    app.state.model.library_manager.add_library(library);
    app.state.project.new_view_library = "behavioral_models".to_owned();
    app.state.project.new_view_cell = "precision_amp".to_owned();
    app.state.project.new_view_name = "veriloga".to_owned();
    app.state.project.new_view_type = ViewType::VerilogA;
    app.state.project.new_view_library_revision = app.state.model.library_manager.revision();
    let project_revision_before = app.state.model.workspace.content.project.revision().get();

    let created = create(&mut app);

    assert!(created, "{:?}", app.state.project.new_view_error);
    assert_eq!(
        app.state.model.workspace.content.project.revision().get(),
        project_revision_before + 1
    );
    let reference =
        rspice_app_state::state::CellViewRef::new("behavioral_models", "precision_amp", "veriloga");
    let owner = ProjectSourceOwner::cell_view(reference.clone());
    let bundle = app
        .state
        .model
        .workspace
        .content
        .project_sources
        .bundle_for_owner(&owner)
        .expect("created view owns a sealed source bundle");
    assert_eq!(bundle.root().logical_path(), "precision_amp.va");
    assert!(
        bundle
            .root()
            .content()
            .contains("module precision_amp(inp, inn, out, vss);")
    );
    assert!(bundle.root().content().contains("input inp, inn;"));
    assert!(bundle.root().content().contains("output out;"));
    assert!(bundle.root().content().contains("inout vss;"));
    let view = app
        .state
        .model
        .library_manager
        .get_library("behavioral_models")
        .and_then(|library| library.get_cell("precision_amp"))
        .and_then(|cell| cell.get_view("veriloga"))
        .unwrap();
    assert_eq!(
        view.metadata.get("veriloga.module").map(String::as_str),
        Some("precision_amp")
    );
    assert_eq!(
        view.metadata
            .get("veriloga.ports")
            .map(|encoded| decode_port_list(encoded)),
        Some(vec![
            port("inp", PortDirection::In),
            port("inn", PortDirection::In),
            port("out", PortDirection::Out),
            port("vss", PortDirection::InOut),
        ])
    );
    assert_eq!(app.state.model.workspace.content.active_view, reference);
    assert_eq!(
        app.state.workbench.workspace,
        rspice_app_state::workbench::workspace::Workspace::Design,
        "a new Verilog-A view opens as a Design document"
    );
    assert_eq!(
        app.state.workbench.current_route().surface_id(),
        rspice_app_workbench::workbench::routing::surface_catalog::SurfaceId::Design,
        "reached through navigation, not by writing the workspace"
    );
    let selected =
        rspice_app_code::workbench::documents::source_editing::selected_veriloga_source_in(
            &app.state.model,
        )
        .unwrap();
    assert_eq!(selected.bundle().id(), bundle.id());
    assert_eq!(selected.selected_module(), Some("precision_amp"));
    assert!(selected.bundle().validation_is_current());
    assert!(
        app.state
            .code
            .source_editing
            .veriloga
            .compiles
            .latest_receipt()
            .is_some()
    );
}

/// A Verilog-A view made beside a hand-drawn symbol keeps the directions its
/// module declares, so the symbol stands in step with it from the start. The
/// view used to keep the port names alone, which read back as every port
/// inout: the editor opened saying the symbol's input and output pins had
/// changed direction.
#[test]
fn a_veriloga_view_beside_a_drawn_symbol_opens_in_step_with_it() {
    let mut app = RSpiceApp::test_instance();
    let mut library = Library::new("behavioral_models");
    let mut cell = Cell::new("amp");
    let mut symbol = View::new("symbol", ViewType::Symbol);
    SymbolDocument {
        pins: vec![
            SymbolPin::new("inp", PortDirection::In, Some(Point::new(-40, 0))),
            SymbolPin::new("out", PortDirection::Out, Some(Point::new(40, 0))),
            SymbolPin::new("bias", PortDirection::InOut, Some(Point::new(0, 40))),
        ],
        ..SymbolDocument::default()
    }
    .store_in_view(&mut symbol)
    .unwrap();
    cell.add_view(symbol);
    library.add_cell(cell);
    app.state.model.library_manager.add_library(library);
    app.state.project.new_view_library = "behavioral_models".to_owned();
    app.state.project.new_view_cell = "amp".to_owned();
    app.state.project.new_view_name = "veriloga".to_owned();
    app.state.project.new_view_type = ViewType::VerilogA;
    app.state.project.new_view_library_revision = app.state.model.library_manager.revision();

    assert!(create(&mut app), "{:?}", app.state.project.new_view_error);

    let reference = CellViewRef::new("behavioral_models", "amp", "veriloga");
    let saved = app
        .state
        .model
        .library_manager
        .get_library("behavioral_models")
        .and_then(|library| library.get_cell("amp"))
        .and_then(|cell| cell.get_view("veriloga"))
        .and_then(|view| view.metadata.get("veriloga.ports"))
        .map(|encoded| decode_port_list(encoded));
    assert_eq!(
        saved,
        Some(vec![
            port("inp", PortDirection::In),
            port("out", PortDirection::Out),
            port("bias", PortDirection::InOut),
        ]),
        "the saved ports keep the symbol's directions"
    );
    assert_eq!(
        symbol_standing(&app.state.model.library_manager, &reference),
        Some(VerilogACellSymbol::InStep),
        "nothing says the symbol is out of date"
    );
}

/// A cell with no schematic ports and no symbol pins has no interface yet,
/// and its module declares none. It used to be handed a `p`/`n` pair that
/// nothing had asked for, which then became the cell's interface.
#[test]
fn a_veriloga_view_of_a_cell_with_no_interface_starts_without_ports() {
    let mut app = RSpiceApp::test_instance();
    let mut library = Library::new("behavioral_models");
    library.add_cell(Cell::new("blank"));
    app.state.model.library_manager.add_library(library);
    app.state.project.new_view_library = "behavioral_models".to_owned();
    app.state.project.new_view_cell = "blank".to_owned();
    app.state.project.new_view_name = "veriloga".to_owned();
    app.state.project.new_view_type = ViewType::VerilogA;
    app.state.project.new_view_library_revision = app.state.model.library_manager.revision();

    let created = create(&mut app);

    assert!(created, "{:?}", app.state.project.new_view_error);
    let owner =
        ProjectSourceOwner::cell_view(CellViewRef::new("behavioral_models", "blank", "veriloga"));
    let source = app
        .state
        .model
        .workspace
        .content
        .project_sources
        .bundle_for_owner(&owner)
        .expect("the view owns its source")
        .root()
        .content()
        .to_owned();
    assert!(source.contains("module blank;\nendmodule"), "{source}");
    assert!(!source.contains("electrical"), "{source}");
    let view = app
        .state
        .model
        .library_manager
        .get_library("behavioral_models")
        .and_then(|library| library.get_cell("blank"))
        .and_then(|cell| cell.get_view("veriloga"))
        .expect("the created view");
    assert_eq!(
        view.metadata.get("veriloga.ports").map(String::as_str),
        Some("[]")
    );
}

#[test]
fn duplicate_cell_view_source_owner_rolls_back_view_creation() {
    let mut app = RSpiceApp::test_instance();
    let mut library = Library::new("behavioral_models");
    library.add_cell(Cell::new("gain_stage"));
    app.state.model.library_manager.add_library(library);
    let reference =
        rspice_app_state::state::CellViewRef::new("behavioral_models", "gain_stage", "veriloga");
    app.state
        .model
        .workspace
        .content
        .project_sources
        .insert_bundle(
            ProjectSourceBundle::try_new(
                ProjectSourceOwner::cell_view(reference.clone()),
                "existing.va",
                "module existing; endmodule\n",
                [],
                [],
            )
            .unwrap(),
        )
        .unwrap();
    let sources_before = app
        .state
        .model
        .workspace
        .content
        .project_sources
        .iter_bundles()
        .count();
    app.state.project.new_view_library = "behavioral_models".to_owned();
    app.state.project.new_view_cell = "gain_stage".to_owned();
    app.state.project.new_view_name = "veriloga".to_owned();
    app.state.project.new_view_type = ViewType::VerilogA;
    app.state.project.new_view_library_revision = app.state.model.library_manager.revision();

    let created = create(&mut app);

    assert!(!created);
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .project_sources
            .iter_bundles()
            .count(),
        sources_before
    );
    assert!(
        app.state
            .model
            .library_manager
            .get_library("behavioral_models")
            .and_then(|library| library.get_cell("gain_stage"))
            .is_some_and(|cell| cell.get_view("veriloga").is_none())
    );
    assert!(app.state.project.new_view_error.is_some());
}

#[test]
fn new_view_rejects_catalog_change_after_dialog_open_without_mutation() {
    let mut app = RSpiceApp::test_instance();
    let mut library = Library::new("stale_test");
    library.add_cell(Cell::new("filter"));
    app.state.model.library_manager.add_library(library);
    app.state.project.new_view_library = "stale_test".to_owned();
    app.state.project.new_view_cell = "filter".to_owned();
    app.state.project.new_view_name = "schematic".to_owned();
    app.state.project.new_view_type = ViewType::Schematic;
    app.state.project.new_view_library_revision = app.state.model.library_manager.revision();
    app.state
        .model
        .library_manager
        .add_library(Library::new("intervening_change"));
    let project_revision_before = app.state.model.workspace.content.project.revision();

    let created = create(&mut app);

    assert!(!created);
    assert!(
        app.state
            .model
            .library_manager
            .get_library("stale_test")
            .and_then(|library| library.get_cell("filter"))
            .is_some_and(|cell| cell.get_view("schematic").is_none())
    );
    assert_eq!(
        app.state.model.workspace.content.project.revision(),
        project_revision_before
    );
    assert_eq!(
        app.state.project.new_view_error.as_deref(),
        Some(LIBRARY_CATALOG_STALE_MESSAGE)
    );
}

/// A cell of its own in an editable library, with New View open on it
/// to create a `view_type` view named `name`.
fn creating(view_type: ViewType, name: &str) -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    let mut library = Library::new("designs");
    library.add_cell(Cell::new("amp"));
    app.state.model.library_manager.add_library(library);
    let project = &mut app.state.project;
    project.new_view_library = "designs".to_owned();
    project.new_view_cell = "amp".to_owned();
    project.new_view_name = name.to_owned();
    project.new_view_type = view_type;
    app.state.project.new_view_library_revision = app.state.model.library_manager.revision();
    app
}

/// Carry out what the creation handed over in the order the creation
/// once did it in place, with the new document it read before it
/// changed the catalog.
fn carry_out_in_place(app: &mut RSpiceApp, seeded: SchematicState) {
    let request = app.state.workbench.outbox.take::<ProjectRequest>();
    let state = &mut app.state;
    match request {
        Some(ProjectRequest::CellViewsCreated {
            schematics,
            mutation,
            notice,
            open,
        }) => {
            for reference in schematics {
                state
                    .model
                    .workspace
                    .insert_schematic_editor(reference.key(), seeded.clone());
            }
            state.model.publish_project_library_mutation(
                mutation
                    .take()
                    .expect("the reserved revision is published once"),
            );
            state.record(
                rspice_app_state::diagnostics::LogSeverity::Info,
                rspice_app_state::diagnostics::LogSource::Studio,
                notice,
            );
            if let Some(view) = open {
                state.open_workspace_view(view);
            }
        }
        Some(ProjectRequest::ViewOpened {
            mutation,
            view,
            veriloga,
            notice,
        }) => {
            state.model.publish_project_library_mutation(
                mutation
                    .take()
                    .expect("the reserved revision is published once"),
            );
            state.open_workspace_view(view);
            if let Some(receipt) = veriloga {
                state
                    .workbench
                    .activate(rspice_app_state::workbench::workspace::Workspace::Design);
                state
                    .code
                    .source_editing
                    .veriloga
                    .compiles
                    .keep_receipt(*receipt);
            }
            state.record(
                rspice_app_state::diagnostics::LogSeverity::Info,
                rspice_app_state::diagnostics::LogSource::Studio,
                notice,
            );
        }
        _ => panic!("the creation hands the shell what it left"),
    }
}

/// A view created in the feature's context, with what it left handed to
/// the shell, ends where the creation carried out in place did. A view
/// a schematic or symbol editor edits: the new document, the revision,
/// the creation's line in the log, then the view opened. A Verilog-A
/// view: the revision, the view opened, the Verilog-A receipt
/// with Design in front, then the creation's line in the log.
#[test]
fn a_created_view_ends_where_the_creation_carried_out_in_place_did() {
    for (view_type, name) in [
        (ViewType::Schematic, "schematic"),
        (ViewType::Symbol, "symbol"),
        (ViewType::VerilogA, "veriloga"),
    ] {
        let mut in_place = creating(view_type, name);
        let seeded = in_place.state.new_schematic_document();
        assert!(
            with_cx(&mut in_place, create_new_view),
            "{view_type:?}: {:?}",
            in_place.state.project.new_view_error
        );
        carry_out_in_place(&mut in_place, seeded);

        let mut handed = creating(view_type, name);
        assert!(create(&mut handed), "{view_type:?}");

        assert_eq!(shown(&handed), shown(&in_place), "{view_type:?}");
        assert_eq!(published(&handed), published(&in_place), "{view_type:?}");
        assert_eq!(in_front(&handed), in_front(&in_place), "{view_type:?}");
        assert_eq!(in_front(&handed).1, view_type == ViewType::VerilogA);
    }
}

/// The name New view offers follows the type the reader picks until the
/// reader types one of their own: picking Verilog-AMS on a cell that
/// offered a testbench no longer makes a view called "testbench".
#[test]
fn the_offered_view_name_follows_the_type_until_the_reader_types_one() {
    let mut replay = Replay::new();
    let top = replay.app.state.model.workspace.content.active_view.clone();
    let model = &replay.app.state.model;
    replay
        .app
        .state
        .project
        .open_new_view_dialog(model, &top.library, &top.cell)
        .expect("the open project's top cell takes a new view");
    let offered = replay.app.state.project.new_view_type;
    assert_ne!(offered, ViewType::Symbol, "the cell has a symbol already");
    assert_eq!(
        replay.app.state.project.new_view_name,
        offered.display_name()
    );

    replay.click("Type", Role::ComboBox);
    replay.click(view_type_label(ViewType::VerilogAms), Role::ListBoxOption);
    assert_eq!(replay.app.state.project.new_view_type, ViewType::VerilogAms);
    assert_eq!(replay.app.state.project.new_view_name, "verilogams");

    replay.click("View name", Role::TextInput);
    replay.key(Key::A, Modifiers::COMMAND);
    replay.type_text("sym_alt");
    assert_eq!(replay.app.state.project.new_view_name, "sym_alt");

    replay.click("Type", Role::ComboBox);
    replay.click(view_type_label(ViewType::VerilogA), Role::ListBoxOption);
    assert_eq!(replay.app.state.project.new_view_type, ViewType::VerilogA);
    assert_eq!(
        replay.app.state.project.new_view_name, "sym_alt",
        "a name the reader typed stays when the type changes"
    );
}
