//! Create symbol from schematic, carried out through whole frames of the
//! application on a project that has just been created.

use egui::accesskit::Role;

use crate::workbench::RSpiceApp;
use crate::workbench::app::project_transactions::open_new_project_dialog;
use rspice_app_project::workbench::project::commands::ProjectCommand;
use rspice_app_state::state::{CellViewRef, ComponentType, Point, SchematicState, View, ViewType};
use rspice_app_state::workbench::workspace::Workspace;

use super::super::replay::{Control, Replay, only};

/// A project just created under the defaults New project offers, holding
/// only its top cell's schematic, with the Design workspace in front.
fn new_project() -> Replay {
    let mut app = RSpiceApp::test_instance();
    open_new_project_dialog(&mut app.state);
    app.state.project.new_project.name = "untitled".to_owned();
    let params = app.state.project.new_project.params();
    app.state
        .create_new_project_with(&params)
        .expect("the default identity creates a project");
    // As the shell closes New project once it has created the project.
    app.state.project.new_project = Default::default();
    app.state.workbench.activate(Workspace::Design);
    Replay::of(app)
}

/// The view type the catalog records for `reference`.
fn catalog_type(app: &RSpiceApp, reference: &CellViewRef) -> Option<ViewType> {
    app.state
        .model
        .library_manager
        .get_library(&reference.library)
        .and_then(|library| library.get_cell(&reference.cell))
        .and_then(|cell| cell.get_view(&reference.view))
        .map(|view| view.view_type)
}

/// No form was drawn: Create symbol makes the symbol in one step.
fn no_dialog(controls: &[Control]) -> bool {
    controls.iter().all(|control| control.role != Role::Dialog)
}

/// Whether a frame drew the symbol editor's canvas, and whether it drew the
/// schematic canvas.
fn canvases(controls: &[Control]) -> (bool, bool) {
    let canvas = |prefix: &str| {
        controls
            .iter()
            .any(|control| control.role == Role::Canvas && control.label.starts_with(prefix))
    };
    (canvas("Symbol editor canvas."), canvas("Schematic canvas"))
}

/// Create symbol on a new project's schematic adds a symbol view to the top
/// cell and opens it in the symbol editor, not in a schematic canvas, with
/// no form to fill first.
#[test]
fn create_symbol_on_a_new_project_opens_the_symbol_editor() {
    let mut replay = new_project();
    let top = replay.app.state.model.workspace.content.active_view.clone();
    assert_eq!((top.cell.as_str(), top.view.as_str()), ("top", "schematic"));
    replay.frames(Vec::new());

    replay
        .app
        .execute_command_key(ProjectCommand::CreateSymbol.key());
    let controls = replay.frames(Vec::new());
    assert!(no_dialog(&controls), "Create symbol asks nothing");

    let symbol = CellViewRef::new(&top.library, &top.cell, "symbol");
    assert_eq!(
        catalog_type(&replay.app, &symbol),
        Some(ViewType::Symbol),
        "the library holds a symbol view named symbol"
    );
    let content = &replay.app.state.model.workspace.content;
    assert_eq!(content.active_view, symbol);
    assert_eq!(content.active_view_type(), Some(ViewType::Symbol));
    assert_eq!(
        canvases(&controls),
        (true, false),
        "the symbol editor is drawn in place of the schematic canvas"
    );
}

/// Opening a view the library does not hold is refused with a notice that
/// says why; no schematic document is made up for it.
#[test]
fn a_view_the_library_does_not_hold_is_refused_not_opened_as_a_schematic() {
    let mut replay = new_project();
    let top = replay.app.state.model.workspace.content.active_view.clone();
    let gone = CellViewRef::new(&top.library, &top.cell, "symbol");

    replay.app.state.open_workspace_view(gone.clone());

    let content = &replay.app.state.model.workspace.content;
    assert_eq!(content.active_view, top);
    assert!(content.open_views.iter().all(|open| open.reference != gone));
    assert!(!content.schematic_buffers.contains_key(&gone.key()));
    assert_eq!(catalog_type(&replay.app, &gone), None);
    let notices = replay.app.state.raised_notices();
    assert!(
        matches!(
            notices.as_slice(),
            [(title, why)] if title == "View not opened" && why.contains("is not in the library")
        ),
        "{notices:?}"
    );
}

/// Create symbol draws its pins from the schematic in front, whatever that
/// view is named: from a second schematic `alt` holding ports IN and OUT,
/// the symbol has pins IN and OUT, not an empty box.
#[test]
fn create_symbol_draws_the_ports_of_the_schematic_in_front() {
    let mut replay = new_project();
    let top = replay.app.state.model.workspace.content.active_view.clone();
    let alt = CellViewRef::new(&top.library, &top.cell, "alt");
    replay
        .app
        .state
        .model
        .library_manager
        .edit_library(&top.library)
        .expect("the project library")
        .add_view(&top.cell, View::new("alt", ViewType::Schematic))
        .expect("the top cell");
    let mut drawing = SchematicState::default();
    for (index, name) in ["IN", "OUT"].into_iter().enumerate() {
        let id = drawing.add_component(ComponentType::Port, Point::new(index as i32 * 40, 0));
        drawing
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|component| component.id == id)
            .expect("the port")
            .value = name.to_owned();
    }
    replay
        .app
        .state
        .model
        .workspace
        .insert_schematic_editor(alt.key(), drawing);
    replay.app.state.open_workspace_view(alt.clone());
    assert_eq!(replay.app.state.model.workspace.content.active_view, alt);

    replay
        .app
        .execute_command_key(ProjectCommand::CreateSymbol.key());
    replay.frames(Vec::new());

    let symbol = CellViewRef::new(&top.library, &top.cell, "symbol");
    assert_eq!(replay.app.state.model.workspace.content.active_view, symbol);
    let document = replay
        .app
        .state
        .model
        .load_symbol_document(&symbol)
        .expect("the symbol decodes");
    let mut pins = document
        .pins
        .iter()
        .map(|pin| pin.name.as_str())
        .collect::<Vec<_>>();
    pins.sort_unstable();
    assert_eq!(pins, ["IN", "OUT"]);
}

/// A testbench is a cell's stimulus, not its interface: with one in front,
/// Create symbol is not offered.
#[test]
fn create_symbol_is_not_offered_on_a_testbench() {
    let mut replay = new_project();
    let top = replay.app.state.model.workspace.content.active_view.clone();
    assert!(
        replay
            .app
            .command_availability(ProjectCommand::CreateSymbol.key())
            .is_available()
    );
    let bench = CellViewRef::new(&top.library, &top.cell, "testbench");
    replay
        .app
        .state
        .model
        .library_manager
        .edit_library(&top.library)
        .expect("the project library")
        .add_view(&top.cell, View::new("testbench", ViewType::Testbench))
        .expect("the top cell");
    replay
        .app
        .state
        .model
        .workspace
        .insert_schematic_editor(bench.key(), SchematicState::default());
    replay.app.state.open_workspace_view(bench.clone());
    assert_eq!(replay.app.state.model.workspace.content.active_view, bench);

    assert!(
        !replay
            .app
            .command_availability(ProjectCommand::CreateSymbol.key())
            .is_available()
    );
}

/// Create symbol on a cell that already has a symbol opens that symbol in
/// the symbol editor and offers no second one.
#[test]
fn create_symbol_opens_the_symbol_the_cell_already_has() {
    let mut replay = new_project();
    replay.frames(Vec::new());
    replay
        .app
        .execute_command_key(ProjectCommand::CreateSymbol.key());
    replay.frames(Vec::new());
    let symbol = replay.app.state.model.workspace.content.active_view.clone();
    let top = CellViewRef::new(&symbol.library, &symbol.cell, "schematic");
    replay.app.state.open_workspace_view(top.clone());
    assert_eq!(replay.app.state.model.workspace.content.active_view, top);
    let views_before = replay
        .app
        .state
        .model
        .library_manager
        .get_library(&top.library)
        .and_then(|library| library.get_cell(&top.cell))
        .map(|cell| cell.views.len());

    replay
        .app
        .execute_command_key(ProjectCommand::CreateSymbol.key());
    let controls = replay.frames(Vec::new());

    assert!(
        no_dialog(&controls),
        "no form is offered for a second symbol"
    );
    let content = &replay.app.state.model.workspace.content;
    assert_eq!(content.active_view, symbol);
    assert_eq!(content.active_view_type(), Some(ViewType::Symbol));
    assert_eq!(canvases(&controls), (true, false));
    assert_eq!(
        replay
            .app
            .state
            .model
            .library_manager
            .get_library(&top.library)
            .and_then(|library| library.get_cell(&top.cell))
            .map(|cell| cell.views.len()),
        views_before
    );
}

/// The canvas's right-click menu names Create symbol from schematic as the
/// Design menu does, and makes the same symbol for the cell in front.
#[test]
fn the_canvas_menu_creates_the_cells_symbol_as_the_design_menu_does() {
    let mut replay = new_project();
    let controls = replay.frames(Vec::new());
    let canvas = controls
        .iter()
        .find(|control| {
            control.role == Role::Canvas && control.label.starts_with("Schematic canvas")
        })
        .expect("the schematic canvas is drawn")
        .center;
    let right = |pressed| egui::Event::PointerButton {
        pos: canvas,
        button: egui::PointerButton::Secondary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    replay.frames(vec![egui::Event::PointerMoved(canvas), right(true)]);
    let menu = replay.frames(vec![right(false)]);

    let label = ProjectCommand::CreateSymbol.declared_spec().label;
    let row = only(&menu, label, Role::MenuItem);
    assert!(row.description.is_empty(), "{label}: {}", row.description);
    let top = replay.app.state.model.workspace.content.active_view.clone();
    replay.click(label, Role::MenuItem);
    let controls = replay.frames(Vec::new());

    assert!(no_dialog(&controls));
    assert_eq!(
        replay.app.state.model.workspace.content.active_view,
        CellViewRef::new(&top.library, &top.cell, "symbol")
    );
    assert_eq!(canvases(&controls), (true, false));
}
