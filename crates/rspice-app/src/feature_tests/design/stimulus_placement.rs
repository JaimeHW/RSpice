//! Placing a stimulus drawn through a whole application.

use crate::workbench::RSpiceApp;
use rspice_app_design::workbench::app::actions::stimulus_placement::arm_placement_from_definition;
use rspice_app_state::state::Tool;
use rspice_app_state::state::stimulus_library::definition::StimulusDefinition;
use rspice_app_state::state::{ComponentType, Point};

fn app_with_definition() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    let mut definition = StimulusDefinition::new(
        "sensor_drive",
        ComponentType::VoltageSourceSin,
        rspice_app_state::state::stimulus_library::now_unix_ms,
    )
    .expect("definition");
    definition.value = "0".to_owned();
    definition.params = "va=3m freq=1k".to_owned();
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(definition)
        .expect("insert");
    app
}

#[test]
fn the_armed_stimulus_is_the_one_the_next_placement_follows() {
    let mut app = app_with_definition();
    arm_placement_from_definition(
        &mut app.state.model,
        &mut app.state.workbench,
        "sensor_drive",
    )
    .expect("armed");

    assert_eq!(
        app.state.model.schematic.session.editor.tool,
        Tool::Place(ComponentType::VoltageSourceSin)
    );
    let armed = app
        .state
        .model
        .schematic
        .session
        .editor
        .pending_stimulus
        .clone()
        .expect("a definition is armed");
    assert_eq!(armed.definition(), "sensor_drive");

    let id = app
        .state
        .model
        .schematic
        .add_stimulus_component(&armed, Point::new(6, 6));
    let component = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == id)
        .expect("placed");
    let library = &app.state.model.workspace.content.stimulus_library;
    assert_eq!(
        component.follows,
        library.by_name("sensor_drive").map(|held| held.id())
    );
    assert!(
        component.value.is_empty() && component.params.is_empty(),
        "a follower holds no drive of its own: {component:?}"
    );
}

#[test]
fn arming_refuses_a_definition_the_library_does_not_hold() {
    let mut app = app_with_definition();
    let refusal =
        arm_placement_from_definition(&mut app.state.model, &mut app.state.workbench, "absent")
            .expect_err("nothing to arm");
    assert!(refusal.contains("defines no 'absent'"), "{refusal}");
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .pending_stimulus
            .is_none()
    );
    assert_eq!(app.state.model.schematic.session.editor.tool, Tool::Select);
}

/// Design places a source only on a schematic or testbench in front; a
/// symbol in front refuses the arming in Design's own words, and nothing is
/// armed or shown.
#[test]
fn arming_refuses_unless_a_schematic_is_in_front_in_design() {
    use rspice_app_state::state::{Cell, CellViewRef, Library, View, ViewType};
    let mut app = app_with_definition();
    let mut library = Library::new("work");
    let mut amp = Cell::new("amp");
    amp.add_view(View::new("symbol", ViewType::Symbol));
    library.add_cell(amp);
    app.state.model.library_manager.add_library(library);
    app.state
        .open_workspace_view(CellViewRef::new("work", "amp", "symbol"));
    assert_eq!(
        app.state.model.workspace.content.active_view_type(),
        Some(ViewType::Symbol)
    );

    let refusal = arm_placement_from_definition(
        &mut app.state.model,
        &mut app.state.workbench,
        "sensor_drive",
    )
    .expect_err("a symbol takes no source");
    assert_eq!(
        refusal,
        "'sensor_drive' cannot be placed: open an editable schematic or testbench."
    );
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .pending_stimulus
            .is_none()
    );
}

/// The stimulus is checked again when the click lands: armed, then deleted
/// from the library, the click places nothing, disarms the cursor and says
/// why, so no source is ever born following a stimulus the project lacks.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_stimulus_deleted_while_armed_is_not_placed_at_the_click() {
    let mut app = app_with_definition();
    let editor = &mut app.state.model.schematic.session.editor;
    (editor.needs_fit, editor.needs_drawing_sheet_fit) = (false, false);
    (editor.pan, editor.zoom) = ((0.0, 0.0), 1.0);
    arm_placement_from_definition(
        &mut app.state.model,
        &mut app.state.workbench,
        "sensor_drive",
    )
    .expect("armed");
    let library = &mut app.state.model.workspace.content.stimulus_library;
    let id = library.by_name("sensor_drive").expect("held").id();
    library.delete(id).expect("deleted");

    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
    let at = egui::pos2(300.0, 300.0);
    for events in [
        vec![egui::Event::PointerMoved(at)],
        vec![egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        }],
        vec![egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }],
        Vec::new(),
    ] {
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            },
            |ui| {
                rspice_app_design::schematic::view::render_schematic_view(
                    ui,
                    &mut app.state.canvas_frame(),
                    None,
                );
            },
        );
    }

    assert!(
        app.state.model.schematic.document().components.is_empty(),
        "nothing is placed for a stimulus the project no longer has"
    );
    assert_eq!(app.state.model.schematic.session.editor.tool, Tool::Select);
    assert!(
        app.state
            .prompt_text()
            .is_some_and(|prompt| prompt.contains(
                "Nothing was placed: this project no longer has the stimulus 'sensor_drive'."
            )),
        "{:?}",
        app.state.prompt_text()
    );
}

#[test]
fn arming_refuses_a_read_only_view() {
    let mut app = app_with_definition();
    app.state.model.schematic.session.read_only = true;
    let refusal = arm_placement_from_definition(
        &mut app.state.model,
        &mut app.state.workbench,
        "sensor_drive",
    )
    .expect_err("a read-only sheet takes no placement");
    assert!(refusal.contains("read-only"), "{refusal}");
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .pending_stimulus
            .is_none()
    );
}

/// A press and release on the schematic at `at`, through the real canvas.
#[cfg(not(target_arch = "wasm32"))]
fn click_canvas(app: &mut RSpiceApp, at: egui::Pos2) {
    let editor = &mut app.state.model.schematic.session.editor;
    (editor.needs_fit, editor.needs_drawing_sheet_fit) = (false, false);
    (editor.pan, editor.zoom) = ((0.0, 0.0), 1.0);
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    for events in [
        vec![egui::Event::PointerMoved(at)],
        vec![button(true)],
        vec![button(false)],
        Vec::new(),
    ] {
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            },
            |ui| {
                rspice_app_design::schematic::view::render_schematic_view(
                    ui,
                    &mut app.state.canvas_frame(),
                    None,
                );
            },
        );
    }
}

/// The cursor carries the stimulus as the library holds it now: armed as a
/// voltage sine, then changed to a current pulse, the click places a current
/// pulse source that follows it, never a voltage sine.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_stimulus_retyped_while_armed_is_placed_as_its_new_type() {
    use rspice_app_state::state::stimulus_library::definition::{StimulusFamily, StimulusKind};
    let mut app = app_with_definition();
    arm_placement_from_definition(
        &mut app.state.model,
        &mut app.state.workbench,
        "sensor_drive",
    )
    .expect("armed");
    let library = &mut app.state.model.workspace.content.stimulus_library;
    let held = library.by_name("sensor_drive").expect("held");
    let (id, retyped) = (
        held.id(),
        held.with_family(StimulusFamily::Pulse)
            .with_kind(StimulusKind::Current),
    );
    let kind = retyped.component_type();
    assert_eq!(kind, ComponentType::CurrentSourcePulse);
    library.replace(retyped).expect("replaced");

    click_canvas(&mut app, egui::pos2(300.0, 300.0));

    let placed = &app.state.model.schematic.document().components;
    assert_eq!(placed.len(), 1, "one source is placed: {placed:?}");
    assert_eq!(placed[0].kind, kind, "placed as the stimulus's type now");
    assert_eq!(placed[0].follows, Some(id));
}
