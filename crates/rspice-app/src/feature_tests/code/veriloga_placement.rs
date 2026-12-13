//! Place in <schematic> puts the Verilog-A device in front on a schematic:
//! the one New Verilog-A device… was opened from while its tab is open, else
//! the schematic tab in front most recently, else the design's top, never
//! the device's own cell; greyed, saying why, while there is nothing to
//! place or nowhere to place it, and offered for as long as the view is.
//!
//! These pins create a device through the form, compile it the way a
//! worker's answer is published, and run the command as its menu row does,
//! or press the toolbar's caret as a screen reader does.

use std::sync::mpsc;

use super::veriloga_interface::compile_and_publish;
use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_design_tests::{
    DESKTOP, frame_with, open_in_design, open_project_app, themed_context,
};
use crate::workbench::app::veriloga_interface_tests::edit_source;
use crate::workbench::commands::vocabulary::ShellCommand;
use rspice_app_code::workbench::app::actions::veriloga_placement::{
    VerilogAPlaceRefusal, front_veriloga_device, other_placement_targets,
    veriloga_placement_refusal, veriloga_placement_target,
};
use rspice_app_code::workbench::app::dialogs::library::new_veriloga_device::open_new_veriloga_device_form_in;
use rspice_app_code::workbench::code::commands::SourceCommand;
use rspice_app_code::workbench::documents::source_editing::{
    self, PendingVerilogACompile, VerilogACompileOutcome, VerilogAModuleKey,
};
use rspice_app_state::state::{
    Cell, CellViewRef, ComponentType, Library, SchematicState, Tool, View, ViewType,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::app_state::session::shortcuts::engineering_canvas_has_focus;
use rspice_app_workbench::workbench::framework::command_registry::CommandAvailability;
use rspice_app_workbench::workbench::framework::host::Host;

const LIBRARY: &str = "behavioral";

/// The module the reader writes: two ports, named the way the form named it.
const TWO_PORTS: &str = "`include \"disciplines.vams\"\nmodule gain(inp, out);\n  input inp;\n  output out;\n  electrical inp, out;\n  analog V(out) <+ 2 * V(inp);\nendmodule\n";

/// A schematic cell `cell` in the device's library, opened as a tab.
fn open_schematic(app: &mut RSpiceApp, cell: &str) -> CellViewRef {
    let reference = CellViewRef::new(LIBRARY, cell, "schematic");
    let library = app
        .state
        .model
        .library_manager
        .get_library_mut(LIBRARY)
        .expect("the library");
    if library.get_cell(cell).is_none() {
        library.add_cell(Cell::new(cell));
    }
    library
        .get_cell_mut(cell)
        .expect("the cell")
        .add_view(View::new("schematic", ViewType::Schematic));
    app.state
        .model
        .workspace
        .insert_schematic_editor(reference.key(), SchematicState::default());
    app.state.open_workspace_view(reference.clone());
    reference
}

/// An open project with a writable library, New Verilog-A device… opened
/// from a `bench` schematic that is not the design's top, and a device `gain`
/// created with no ports, its view in front. Returns the device's view and
/// the schematic the form was opened from.
fn device_created_from_a_schematic() -> (RSpiceApp, CellViewRef, CellViewRef) {
    let mut app = open_project_app();
    app.state
        .model
        .library_manager
        .add_library(Library::new(LIBRARY));
    let origin = open_schematic(&mut app, "bench");
    app.state.workbench.activate(Workspace::Design);
    open_new_veriloga_device_form_in(&app.state.model, &mut app.state.code.new_veriloga_device);
    let form = &mut app.state.code.new_veriloga_device;
    form.library = LIBRARY.to_owned();
    form.name = "gain".to_owned();
    let reference = app
        .commit_new_veriloga_device()
        .expect("the device is created");
    assert_eq!(app.state.model.workspace.content.active_view, reference);
    (app, reference, origin)
}

/// The device of [`device_created_from_a_schematic`], written with two ports
/// and compiled.
fn placeable_device() -> (RSpiceApp, CellViewRef, CellViewRef) {
    let (mut app, reference, origin) = device_created_from_a_schematic();
    edit_source(&mut app, TWO_PORTS);
    compile_and_publish(&mut app);
    (app, reference, origin)
}

/// Where Place in <schematic> places the device in front.
fn target(app: &RSpiceApp) -> Option<CellViewRef> {
    let device = front_veriloga_device(&app.state.model, &app.state.code.source_editing.veriloga)
        .expect("a Verilog-A view is in front");
    veriloga_placement_target(&app.state.model, &device)
}

/// Why Place in <schematic> is greyed for the device in front.
fn refusal(app: &RSpiceApp) -> Option<VerilogAPlaceRefusal> {
    let veriloga = &app.state.code.source_editing.veriloga;
    let device =
        front_veriloga_device(&app.state.model, veriloga).expect("a Verilog-A view is in front");
    veriloga_placement_refusal(&app.state.model, veriloga, &device)
}

/// Publish a compile of the text in front that failed, as a worker's answer
/// is published.
fn publish_failed_compile(app: &mut RSpiceApp) {
    let selected = source_editing::selected_veriloga_source_in(&app.state.model)
        .expect("a Verilog-A view is open");
    let token = selected.token(app.state.model.workspace.content.project.id());
    let (sender, receiver) = mpsc::channel();
    sender
        .send(VerilogACompileOutcome::Failure(Vec::new()))
        .expect("the channel is open");
    app.state
        .code
        .source_editing
        .veriloga
        .compiles
        .set_running(PendingVerilogACompile::new(
            VerilogAModuleKey::of(&selected),
            token,
            receiver,
            None,
            Default::default(),
        ));
    source_editing::poll_veriloga_compile(
        &mut app.state.model,
        &mut app.state.code.source_editing,
        &mut app.state.workbench,
    );
}

/// The device goes to the schematic the form was opened from while its tab
/// is open; else to the schematic tab in front most recently, passing over
/// the device's own cell; else to the design's top schematic, open or not;
/// and nowhere when the top is the device's own cell.
#[test]
fn the_target_is_the_origin_then_the_last_schematic_in_front_then_the_top() {
    let (mut app, reference, origin) = placeable_device();
    let other = open_schematic(&mut app, "other");
    open_in_design(&mut app.state, &reference);
    assert_eq!(
        target(&app),
        Some(origin.clone()),
        "the origin's tab is open"
    );

    app.state.model.workspace.content.close_view(&origin);
    assert_eq!(target(&app), Some(other.clone()), "in front most recently");

    let own = open_schematic(&mut app, "gain");
    open_in_design(&mut app.state, &reference);
    assert_eq!(
        target(&app),
        Some(other.clone()),
        "never the device's own cell"
    );

    for open in app
        .state
        .model
        .workspace
        .content
        .open_views
        .iter()
        .filter(|open| open.view_type == ViewType::Schematic)
        .map(|open| open.reference.clone())
        .collect::<Vec<_>>()
    {
        app.state.model.workspace.content.close_view(&open);
    }
    let project = &app.state.model.workspace.content.project;
    let top = CellViewRef::new(&project.root_library, &project.top_cell, "schematic");
    assert_eq!(target(&app), Some(top), "no schematic tab is open");

    let project = &mut app.state.model.workspace.content.project;
    project.root_library = LIBRARY.to_owned();
    project.top_cell = own.cell.clone();
    assert_eq!(target(&app), None, "the top is the device's own cell");
    assert_eq!(refusal(&app), Some(VerilogAPlaceRefusal::NoSchematic));
}

/// Beside the target, every other open schematic tab is offered, in tab
/// order; never the target again, nor the device's own cell.
#[test]
fn the_other_schematics_are_every_open_tab_but_the_target_and_the_devices_own_cell() {
    let (mut app, reference, origin) = placeable_device();
    let other = open_schematic(&mut app, "other");
    let third = open_schematic(&mut app, "third");
    open_schematic(&mut app, "gain");
    open_in_design(&mut app.state, &reference);
    let device = front_veriloga_device(&app.state.model, &app.state.code.source_editing.veriloga)
        .expect("the device in front");
    let target = veriloga_placement_target(&app.state.model, &device);
    assert_eq!(target.as_ref(), Some(&origin));

    let others = other_placement_targets(&app.state.model, &device, target.as_ref());

    let top = app.state.model.workspace.content.project.top_reference();
    let expected = [top, other, third]
        .into_iter()
        .filter(|reference| {
            app.state
                .model
                .workspace
                .content
                .open_views
                .iter()
                .any(|open| &open.reference == reference)
        })
        .collect::<Vec<_>>();
    assert_eq!(others, expected);
}

/// Place is greyed, saying why, until there is something to place: a module
/// with no port has nothing to wire, and one whose text did not compile
/// cannot be placed until it does. The reason is the command's, in the menu
/// and the palette alike.
#[test]
fn place_is_greyed_while_there_is_nothing_to_place_and_says_why() {
    let (mut app, reference, _) = device_created_from_a_schematic();
    let key = SourceCommand::VerilogAPlace.key();
    assert_eq!(refusal(&app), Some(VerilogAPlaceRefusal::NoPorts));
    let CommandAvailability::Disabled(reason) = Host::availability(&app, key) else {
        panic!("Place is greyed");
    };
    assert_eq!(
        reason,
        VerilogAPlaceRefusal::NoPorts.sentence(&reference),
        "the command says the refusal's sentence"
    );

    edit_source(&mut app, TWO_PORTS);
    compile_and_publish(&mut app);
    assert_eq!(refusal(&app), None);
    assert_eq!(
        Host::availability(&app, key),
        CommandAvailability::Available
    );

    edit_source(&mut app, &TWO_PORTS.replace("2 * V(inp)", "2 * V(nowhere)"));
    publish_failed_compile(&mut app);
    assert_eq!(refusal(&app), Some(VerilogAPlaceRefusal::CompileFailed));

    // Edited since: the ports the last clean compile gave stand.
    edit_source(&mut app, TWO_PORTS);
    assert_eq!(refusal(&app), None);
}

/// Place switches to the schematic it names and arms the device there as
/// the shelf would; the offer stands afterwards, so it places again. Run
/// from the command palette, it leaves the keyboard where the toolbar's
/// button and the Design menu's row leave it: on the canvas, so R, M and
/// Esc act on the armed device at once.
#[test]
fn place_arms_the_device_in_its_schematic_as_often_as_asked() {
    let (mut app, reference, origin) = placeable_device();
    let key = SourceCommand::VerilogAPlace.key();
    assert_eq!(Host::label(&app, key), "Place in bench");

    for _ in 0..2 {
        open_in_design(&mut app.state, &reference);
        assert!(app.command_key_enabled(key));
        app.execute_command_key(key);

        assert_eq!(app.state.model.workspace.content.active_view, origin);
        assert_eq!(app.state.workbench.workspace, Workspace::Design);
        assert_eq!(
            app.state.model.schematic.session.editor.tool,
            Tool::Place(ComponentType::CellInstance)
        );
        let binding = &app
            .state
            .model
            .schematic
            .session
            .editor
            .pending_library_cell
            .as_ref()
            .expect("the device is armed")
            .binding;
        assert_eq!(
            (
                binding.library.as_str(),
                binding.cell.as_str(),
                binding.view.as_str()
            ),
            (LIBRARY, "gain", "veriloga")
        );
        assert_eq!(binding.terminal_order, ["inp", "out"]);
        app.state.model.schematic.cancel_tool();
    }

    // The palette, opened while the module's source holds the keyboard, as
    // it does while the reader writes the module, having come from the
    // schematic Place goes back to.
    let ctx = themed_context();
    open_in_design(&mut app.state, &origin);
    frame_with(&ctx, &mut app, DESKTOP, Vec::new());
    frame_with(&ctx, &mut app, DESKTOP, Vec::new());
    open_in_design(&mut app.state, &reference);
    frame_with(&ctx, &mut app, DESKTOP, Vec::new());
    frame_with(&ctx, &mut app, DESKTOP, Vec::new());
    let editor = {
        let selected = source_editing::selected_veriloga_source_in(&app.state.model)
            .expect("the module's source is open");
        source_editing::source_editor_id(selected.bundle().id(), selected.document().logical_path())
    };
    ctx.memory_mut(|memory| memory.request_focus(editor));
    frame_with(&ctx, &mut app, DESKTOP, Vec::new());
    app.execute_command_key(ShellCommand::CommandPalette.key());
    app.state.workbench.command_palette.query = "Place in bench".to_owned();
    for _ in 0..3 {
        frame_with(&ctx, &mut app, DESKTOP, Vec::new());
    }
    let enter = |pressed| egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: Some(egui::Key::Enter),
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    frame_with(&ctx, &mut app, DESKTOP, vec![enter(true), enter(false)]);
    for _ in 0..3 {
        frame_with(&ctx, &mut app, DESKTOP, Vec::new());
    }
    assert_eq!(app.state.model.workspace.content.active_view, origin);
    assert_eq!(
        app.state.model.schematic.session.editor.tool,
        Tool::Place(ComponentType::CellInstance),
        "the palette's run arms the device"
    );
    assert!(
        engineering_canvas_has_focus(&ctx, Workspace::Design, Some(ViewType::Schematic)),
        "the canvas holds the keyboard after the palette's run"
    );
}

/// The buttons a whole frame of `app` draws, by node and name.
fn buttons(ctx: &egui::Context, app: &mut RSpiceApp) -> Vec<(egui::accesskit::NodeId, String)> {
    frame_with(ctx, app, DESKTOP, Vec::new())
        .platform_output
        .accesskit_update
        .iter()
        .flat_map(|update| update.nodes.iter())
        .filter(|(_, node)| node.role() == egui::accesskit::Role::Button)
        .filter_map(|(id, node)| Some((*id, node.label()?.to_owned())))
        .collect()
}

/// Press the button `node` as a screen reader does.
fn press(ctx: &egui::Context, app: &mut RSpiceApp, node: egui::accesskit::NodeId) {
    use egui::accesskit::{Action, ActionRequest, TreeId};

    frame_with(
        ctx,
        app,
        DESKTOP,
        vec![egui::Event::AccessKitActionRequest(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: node,
            data: None,
        })],
    );
}

/// The caret beside Place in <schematic> lists the other open schematics
/// by name, never the one Place names nor the device's own cell, and a pick
/// arms the device in the schematic picked.
#[test]
fn the_caret_lists_the_other_open_schematics_and_a_pick_places_there() {
    let (mut app, reference, origin) = placeable_device();
    let other = open_schematic(&mut app, "other");
    open_schematic(&mut app, "gain");
    open_in_design(&mut app.state, &reference);
    let ctx = themed_context();
    frame_with(&ctx, &mut app, DESKTOP, Vec::new());

    let before = buttons(&ctx, &mut app);
    let (caret, _) = before
        .iter()
        .find(|(_, name)| name == "Place in another schematic")
        .expect("the toolbar has the caret");
    press(&ctx, &mut app, *caret);
    let rows = buttons(&ctx, &mut app)
        .into_iter()
        .filter(|row| !before.contains(row))
        .collect::<Vec<_>>();
    let names = rows
        .iter()
        .map(|(_, name)| name.as_str())
        .collect::<Vec<_>>();
    assert!(names.contains(&"other"), "{names:?}");
    assert!(
        !names.contains(&"gain"),
        "never the device's own cell: {names:?}"
    );
    assert!(
        !names.contains(&origin.cell.as_str()),
        "never Place's own: {names:?}"
    );

    let (row, _) = rows
        .iter()
        .find(|(_, name)| name == "other")
        .expect("the row");
    press(&ctx, &mut app, *row);
    assert_eq!(app.state.model.workspace.content.active_view, other);
    assert_eq!(
        app.state.model.schematic.session.editor.tool,
        Tool::Place(ComponentType::CellInstance)
    );
    let armed = &app
        .state
        .model
        .schematic
        .session
        .editor
        .pending_library_cell
        .as_ref()
        .expect("the device is armed")
        .binding;
    assert_eq!(
        (armed.cell.as_str(), armed.view.as_str()),
        ("gain", "veriloga")
    );
}
