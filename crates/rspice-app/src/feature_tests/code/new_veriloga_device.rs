//! What New Verilog-A device… refuses, what its port table does with what
//! the reader types, and what Create makes.

use crate::workbench::AppState;
use crate::workbench::app::RSpiceApp;
use crate::workbench::app::veriloga_flow_tests::new_project;
use rspice_app_code::workbench::app::dialogs::library::new_veriloga_device::{
    Draft, PortDraft, create_enabled_in, draft_in, open_new_veriloga_device_form_in, refusal_in,
};
use rspice_app_state::state::{
    Cell, CellViewRef, Library, PortDirection, ProjectSourceBundle, ProjectSourceOwner,
    SymbolDocument, View,
};
use rspice_design::library::metadata::decode_source_view_ports;
use rspice_design::symbol::generated::is_generated_symbol;

/// The tests' form of [`draft_in`], over the application state.
fn draft(state: &AppState) -> Draft {
    draft_in(
        &state.code.new_veriloga_device,
        &state.model,
        &state.workbench.messages(),
    )
}

const LIBRARY: &str = "behavioral";

/// An open project with a writable `behavioral` library holding `taken`, and
/// the form open on it with `name` typed and a row for each of `ports`.
fn app_with_draft(name: &str, ports: &[(&str, PortDirection)]) -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let mut library = Library::new(LIBRARY);
    library.add_cell(Cell::new("taken"));
    app.state.model.library_manager.add_library(library);
    open_new_veriloga_device_form_in(&app.state.model, &mut app.state.code.new_veriloga_device);
    let form = &mut app.state.code.new_veriloga_device;
    form.library = LIBRARY.to_owned();
    form.name = name.to_owned();
    form.ports = ports
        .iter()
        .map(|(name, direction)| PortDraft::new(name, *direction))
        .collect();
    app
}

/// Whether Create is on.
fn create_enabled(app: &RSpiceApp) -> bool {
    create_enabled_in(&app.state.code.new_veriloga_device, &app.state.model)
}

/// What the footer says.
fn refusal(app: &RSpiceApp) -> Option<String> {
    refusal_in(
        &app.state.code.new_veriloga_device,
        &app.state.model,
        &app.state.workbench.messages(),
    )
}

fn view<'a>(app: &'a RSpiceApp, cell: &str, view: &str) -> Option<&'a View> {
    app.state
        .model
        .library_manager
        .get_library(LIBRARY)?
        .get_cell(cell)?
        .get_view(view)
}

fn root_source(app: &RSpiceApp, reference: &CellViewRef) -> String {
    app.state
        .model
        .workspace
        .content
        .project_sources
        .bundle_for_owner(&ProjectSourceOwner::cell_view(reference.clone()))
        .expect("the view owns its source")
        .root()
        .content()
        .to_owned()
}

/// A cell name is refused as New cell refuses one: Create stays on for any
/// name, and pressing it states the refusal over the footer, where it stays
/// until the name is edited. Nothing is created.
#[test]
fn a_cell_name_that_cannot_be_taken_is_refused_in_the_footer_when_create_is_pressed() {
    for (name, refused) in [
        ("taken", "behavioral already has a cell named taken."),
        // The same cell under another case is the same canonical identity.
        ("TAKEN", "behavioral already has a cell named TAKEN."),
        (
            "amp-v2",
            "A cell name can hold only letters, digits and underscores.",
        ),
    ] {
        let mut app = app_with_draft(name, &[("inp", PortDirection::In)]);
        assert!(create_enabled(&app), "{name}");
        assert_eq!(
            refusal(&app),
            None,
            "{name}: the footer says nothing before Create"
        );
        let revision = app.state.model.workspace.content.project.revision();

        let error = app
            .commit_new_veriloga_device()
            .expect_err("the cell cannot be made");

        assert_eq!(error, refused);
        assert_eq!(
            app.state.model.workspace.content.project.revision(),
            revision
        );
        app.state.code.new_veriloga_device.error = Some(error);
        assert_eq!(refusal(&app).as_deref(), Some(refused));
    }
    // Create waits for a name, saying nothing.
    let app = app_with_draft(" ", &[]);
    assert!(!create_enabled(&app));
    assert_eq!(draft(&app.state), Draft::Empty);
    assert_eq!(refusal(&app), None);
}

/// A refused port name keeps Create off and says nothing over the footer: its
/// reason stands on its row. A bus is a name.
#[test]
fn a_refused_port_name_keeps_create_off() {
    let mut app = app_with_draft(
        "amp",
        &[("inp", PortDirection::In), ("2x", PortDirection::In)],
    );
    assert!(!create_enabled(&app));
    assert_eq!(refusal(&app), None);
    assert_eq!(
        draft(&app.state),
        Draft::Refused("2x starts with a digit.".to_owned())
    );
    app.state.code.new_veriloga_device.ports[1].name = "d[7:0]".to_owned();
    assert!(create_enabled(&app));
    assert!(matches!(draft(&app.state), Draft::Ready { .. }));
}

/// With more ports than the dialog has room for, only the rows scroll: Add
/// port stays where it stood, the row it adds is in view with the keyboard
/// in its name, and a row Alt+Up moves stays in view as it goes.
#[test]
fn a_long_port_list_scrolls_its_rows_to_the_row_the_keyboard_is_in() {
    let (mut user, _) = new_project();
    let canvas = user.expect("Schematic canvas");
    user.press(canvas.center(), egui::PointerButton::Secondary);
    user.settle();
    user.click("New Verilog-A device…");
    user.app.state.code.new_veriloga_device.ports = (1..=20)
        .map(|number| PortDraft::new(&format!("p{number}"), PortDirection::In))
        .collect();
    user.settle();
    let head = user.expect("Port");
    let add = user.expect("Add port");
    let in_view = |user: &crate::workbench::app::veriloga_flow_tests::User, name: &str| {
        let row = user.expect(name);
        row.top() >= head.bottom() - 0.5 && row.bottom() <= add.top() + 0.5
    };
    assert!(in_view(&user, "Port 1"));
    assert!(
        !in_view(&user, "Port 20"),
        "twenty rows are more than the dialog shows at once"
    );

    user.click("Add port");
    user.settle();
    assert_eq!(user.focused.as_deref(), Some("Port 21"));
    assert!(
        in_view(&user, "Port 21"),
        "the added row is scrolled into view"
    );
    assert_eq!(
        user.expect("Add port"),
        add,
        "Add port stays where it stood"
    );
    assert_eq!(user.expect("Port"), head, "the head stays where it stood");

    let alt_up = |pressed| egui::Event::Key {
        key: egui::Key::ArrowUp,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::ALT,
    };
    for _ in 0..15 {
        user.frame(vec![alt_up(true), alt_up(false)]);
        user.settle();
    }
    assert_eq!(user.focused.as_deref(), Some("Port 6"));
    assert_eq!(user.app.state.code.new_veriloga_device.ports[5].name, "");
    assert!(in_view(&user, "Port 6"), "the moved row stays in view");
}

/// The table as someone at the application uses it: Add port makes a row
/// with the keyboard in its name, pointing as the row before it; a list
/// pasted into a name makes a row each; Alt+Up moves the row the keyboard
/// is in; and the cross takes a row away.
#[test]
fn the_port_table_grows_moves_and_loses_rows_from_the_mouse_and_the_keyboard() {
    let (mut user, _) = new_project();
    let canvas = user.expect("Schematic canvas");
    user.press(canvas.center(), egui::PointerButton::Secondary);
    user.settle();
    user.click("New Verilog-A device…");
    let names = |user: &crate::workbench::app::veriloga_flow_tests::User| {
        user.app
            .state
            .code
            .new_veriloga_device
            .ports
            .iter()
            .map(|port| (port.name.clone(), port.direction))
            .collect::<Vec<_>>()
    };
    let owned = |rows: &[(&str, PortDirection)]| {
        rows.iter()
            .map(|(name, direction)| ((*name).to_owned(), *direction))
            .collect::<Vec<_>>()
    };
    use PortDirection::{In, Out};

    // The first row is an input, with the keyboard in its name.
    user.click("Add port");
    user.settle();
    user.frame(vec![egui::Event::Text("inp".to_owned())]);
    user.settle();
    assert_eq!(names(&user), owned(&[("inp", In)]));

    // A row after an output is an output.
    user.app.state.code.new_veriloga_device.ports[0].direction = Out;
    user.click("Add port");
    user.settle();
    user.frame(vec![egui::Event::Paste("a b, c".to_owned())]);
    user.settle();
    assert_eq!(
        names(&user),
        owned(&[("inp", Out), ("a", Out), ("b", Out), ("c", Out)]),
        "the paste fills the empty row and a row after it for each further name"
    );

    // Alt+Up moves the row the keyboard is in, and the keyboard with it.
    user.focus_on("Port 4");
    user.settle();
    let alt_up = |pressed| egui::Event::Key {
        key: egui::Key::ArrowUp,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::ALT,
    };
    user.frame(vec![alt_up(true), alt_up(false)]);
    user.settle();
    assert_eq!(
        names(&user),
        owned(&[("inp", Out), ("a", Out), ("c", Out), ("b", Out)])
    );
    assert_eq!(user.focused.as_deref(), Some("Port 3"));

    // The cross shows on the row the keyboard is in, and takes it away.
    user.focus_on("Port 2");
    user.click("Remove a");
    user.settle();
    assert_eq!(names(&user), owned(&[("inp", Out), ("c", Out), ("b", Out)]));
}

/// The cell, its module, the module's compiled interface and the symbol it
/// generates arrive as one library transaction, and the module opens in
/// Design.
#[test]
fn creating_a_device_makes_the_cell_its_module_and_its_generated_symbol_at_once() {
    use PortDirection::{In, InOut, Out};
    let mut app = app_with_draft(
        "opamp",
        &[
            ("inp", In),
            ("inn", In),
            ("out", Out),
            ("vdd", InOut),
            ("vss", InOut),
        ],
    );
    let revision = app.state.model.workspace.content.project.revision().get();

    let reference = app
        .commit_new_veriloga_device()
        .expect("the device is created");

    assert_eq!(reference, CellViewRef::new(LIBRARY, "opamp", "veriloga"));
    assert_eq!(
        app.state.model.workspace.content.project.revision().get(),
        revision + 1,
        "one library transaction"
    );
    let source = root_source(&app, &reference);
    assert!(
        source.contains(
            "module opamp(inp, inn, out, vdd, vss);\n    input inp, inn;\n    output out;\n    inout vdd, vss;\n    electrical inp, inn, out, vdd, vss;\nendmodule\n"
        ),
        "{source}"
    );
    let root = app
        .state
        .model
        .workspace
        .content
        .project_sources
        .bundle_for_owner(&ProjectSourceOwner::cell_view(reference.clone()))
        .expect("the view owns its source")
        .root()
        .logical_path()
        .to_owned();
    assert_eq!(root, "opamp.va", "the root file is named after its module");
    let veriloga = view(&app, "opamp", "veriloga").expect("the veriloga view");
    assert_eq!(
        veriloga.metadata.get("veriloga.module").map(String::as_str),
        Some("opamp")
    );
    let interface = decode_source_view_ports(
        veriloga
            .metadata
            .get("veriloga.ports")
            .expect("the compile states the interface"),
    )
    .expect("a structured interface");
    assert_eq!(
        interface
            .iter()
            .map(|port| (port.name.as_str(), port.direction))
            .collect::<Vec<_>>(),
        [
            ("inp", PortDirection::In),
            ("inn", PortDirection::In),
            ("out", PortDirection::Out),
            ("vdd", PortDirection::InOut),
            ("vss", PortDirection::InOut),
        ]
    );
    let symbol = view(&app, "opamp", "symbol").expect("the generated symbol view");
    assert!(is_generated_symbol(symbol));
    assert_eq!(
        SymbolDocument::load_from_view(symbol)
            .expect("the symbol loads")
            .pins
            .iter()
            .map(|pin| pin.name.as_str())
            .collect::<Vec<_>>(),
        ["inp", "inn", "out", "vdd", "vss"]
    );
    assert_eq!(app.state.model.workspace.content.active_view, reference);
    assert_eq!(
        app.state.workbench.workspace,
        rspice_app_state::workbench::workspace::Workspace::Design
    );
    assert!(
        app.state
            .code
            .source_editing
            .veriloga
            .compiles
            .latest_receipt()
            .is_some()
    );
    assert!(!app.state.code.new_veriloga_device.open);
}

/// The second step, retaining the module's source, fails: the cell made in
/// the first step and the interface the third would write go with it.
#[test]
fn a_failure_after_the_cell_is_made_creates_nothing() {
    let mut app = app_with_draft(
        "opamp",
        &[("inp", PortDirection::In), ("out", PortDirection::Out)],
    );
    let reference = CellViewRef::new(LIBRARY, "opamp", "veriloga");
    app.state
        .model
        .workspace
        .content
        .project_sources
        .insert_bundle(
            ProjectSourceBundle::try_new(
                ProjectSourceOwner::cell_view(reference.clone()),
                "stale.va",
                "module stale; endmodule\n",
                [],
                [],
            )
            .expect("a bundle"),
        )
        .expect("an orphaned owner the source registry still holds");
    let bundles = app
        .state
        .model
        .workspace
        .content
        .project_sources
        .iter_bundles()
        .count();
    let revision = app.state.model.workspace.content.project.revision();
    let catalog = app.state.model.library_manager.revision();

    let error = app
        .commit_new_veriloga_device()
        .expect_err("the source cannot be kept");

    assert!(
        error.contains("could not be kept in the project"),
        "{error}"
    );
    assert!(view(&app, "opamp", "veriloga").is_none());
    assert!(
        app.state
            .model
            .library_manager
            .get_library(LIBRARY)
            .is_some_and(|library| library.get_cell("opamp").is_none()),
        "the cell made before the failure is not published"
    );
    assert_eq!(
        app.state
            .model
            .workspace
            .content
            .project_sources
            .iter_bundles()
            .count(),
        bundles
    );
    assert_eq!(
        app.state.model.workspace.content.project.revision(),
        revision
    );
    assert_eq!(app.state.model.library_manager.revision(), catalog);
}

/// Ports are a starting point: with no row, or only rows left without a
/// name, the module declares none and the symbol has no pins until a compile
/// gives it some.
#[test]
fn a_device_made_without_ports_starts_a_module_that_declares_none() {
    let mut app = app_with_draft(
        "blank",
        &[("", PortDirection::In), ("  ", PortDirection::Out)],
    );
    assert!(create_enabled(&app));
    assert_eq!(refusal(&app), None);

    let reference = app
        .commit_new_veriloga_device()
        .expect("the device is created");

    let source = root_source(&app, &reference);
    assert!(source.contains("module blank;\nendmodule\n"), "{source}");
    assert!(!source.contains("electrical"), "{source}");
    assert_eq!(
        view(&app, "blank", "veriloga")
            .and_then(|view| view.metadata.get("veriloga.ports"))
            .map(String::as_str),
        Some("[]")
    );
    let symbol = view(&app, "blank", "symbol").expect("the generated symbol view");
    assert!(is_generated_symbol(symbol));
    assert!(
        SymbolDocument::load_from_view(symbol)
            .expect("the symbol loads")
            .pins
            .is_empty()
    );
}

/// Replacing a starter module used to keep its empty rectangle. The third
/// pin sat on the border and the two columns of lettering met over the bus.
#[test]
fn compiling_spi_ports_into_a_starter_fits_the_whole_symbol_before_placement() {
    use super::veriloga_interface::compile_and_publish;
    use crate::workbench::app::veriloga_interface_tests::edit_source;
    use rspice_app_state::state::SymbolElectricalType;

    for (cell, ports, stimulus, third) in [
        (
            "spi_link",
            "output reg cs_n, output reg sclk, output reg mosi",
            "cs_n = 1; sclk = 0; mosi = 0;",
            "mosi",
        ),
        (
            "spi_rx",
            "input cs_n, input sclk, input mosi, output reg [7:0] rx, output reg valid, output reg bad",
            "rx = 0; valid = 0; bad = 0;",
            "bad",
        ),
        (
            "scoreboard",
            "input [7:0] rx, input valid, input bad, output reg pass, output reg fail",
            "pass = 0; fail = 0;",
            "bad",
        ),
    ] {
        let mut app = app_with_draft(cell, &[]);
        let reference = app.commit_new_veriloga_device().expect("create a starter");
        let symbol = CellViewRef::new(LIBRARY, cell, "symbol");
        edit_source(
            &mut app,
            &format!("module {cell}({ports});\n  initial begin {stimulus} end\nendmodule\n"),
        );
        compile_and_publish(&mut app);

        let model = &app.state.model;
        let actual = model
            .load_symbol_document(&symbol)
            .expect("compiled symbol");
        let expected = model.generated_symbol_document(&symbol, &model.symbol_ports(&symbol));
        assert_eq!(actual, expected, "{cell} should match a fresh layout");
        let (min, max) = actual.body_bounds();
        assert_eq!(actual.pin(third).unwrap().position.unwrap().y, 20);
        for pin in &actual.pins {
            let at = pin.position.expect("every pin is placed");
            assert!(at.y >= min.y + 10 && at.y <= max.y - 10, "{}", pin.name);
            assert_eq!(pin.electrical_type, Some(SymbolElectricalType::Logic));
        }
        if cell != "spi_link" {
            assert!(actual.pin("rx[7:0]").is_some());
            assert!(max.x - min.x >= 80, "leave room for both columns");
        }
        let revision = model.workspace.content.project.revision().get();
        compile_and_publish(&mut app);
        assert_eq!(
            app.state.model.workspace.content.project.revision().get(),
            revision
        );
        assert_eq!(app.state.model.workspace.content.active_view, reference);
    }
}

/// The form opens on the library holding the active design when it can be
/// written, and on the first writable one when it cannot.
#[test]
fn the_form_opens_on_the_active_designs_library() {
    let mut app = app_with_draft("", &[]);
    let active = app
        .state
        .model
        .workspace
        .content
        .active_view
        .library
        .clone();
    open_new_veriloga_device_form_in(&app.state.model, &mut app.state.code.new_veriloga_device);
    assert_eq!(app.state.code.new_veriloga_device.library, active);

    app.state
        .model
        .library_manager
        .get_library_mut(&active)
        .expect("the active design's library")
        .read_only = true;
    open_new_veriloga_device_form_in(&app.state.model, &mut app.state.code.new_veriloga_device);
    assert_eq!(app.state.code.new_veriloga_device.library, LIBRARY);
}
