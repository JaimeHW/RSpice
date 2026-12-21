//! Commands that change what a workspace shows, and the ones that reset it.
//!
//! None of these edits a document. Cycling the grid is display state and must
//! not rewrite the snap configuration behind it; a reset captures the exact
//! workspace it will restore and puts that up for review before the host
//! window or the dock layout moves.

use super::*;
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_workbench::workbench::framework::command_registry::{
    CommandFlags, WorkbenchCommand,
};
use rspice_ui_kit::raster::HeadlessContext as _;

#[test]
fn canvas_grid_command_cycles_display_without_mutating_snap_configuration() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = Workspace::Design;
    app.state
        .design
        .set_grid_style(rspice_app_state::state::GridStyle::Dots);
    app.state.model.schematic.session.editor.snap_engine.enabled = true;
    app.state
        .model
        .schematic
        .session
        .editor
        .snap_engine
        .snap_to_wire_segments = false;
    app.state.design.schematic_snap = app.state.model.schematic.session.editor.snap_engine.clone();

    assert_eq!(DesignCommand::CycleGrid.key().as_str(), "cycle-grid");
    assert_eq!(
        DesignCommand::CycleGrid.declared_spec().label,
        "Cycle grid display"
    );

    app.execute_command_key(DesignCommand::CycleGrid.key());
    assert_eq!(
        app.state.design.grid,
        rspice_app_state::state::GridStyle::Lines
    );
    assert!(app.state.model.schematic.session.editor.snap_engine.enabled);
    assert!(app.state.design.schematic_snap.enabled);
    assert!(
        !app.state
            .model
            .schematic
            .session
            .editor
            .snap_engine
            .snap_to_wire_segments,
        "display cycling must preserve detailed snap target choices"
    );

    app.execute_command_key(DesignCommand::CycleGrid.key());
    assert_eq!(
        app.state.design.grid,
        rspice_app_state::state::GridStyle::Off
    );
    assert!(app.state.model.schematic.session.editor.snap_engine.enabled);

    app.execute_command_key(DesignCommand::CycleGrid.key());
    assert_eq!(
        app.state.design.grid,
        rspice_app_state::state::GridStyle::Dots
    );
}

/// The grid button paints, on the frame that takes its click, the style the
/// cycle is about to set: the prediction is what the command sets, from
/// every style.
#[test]
fn the_grid_buttons_predicted_style_is_what_cycling_sets() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = Workspace::Design;
    for style in [
        rspice_app_state::state::GridStyle::Dots,
        rspice_app_state::state::GridStyle::Lines,
        rspice_app_state::state::GridStyle::Off,
    ] {
        app.state.design.set_grid_style(style);
        let predicted = app.state.design.next_grid_style();
        app.execute_command_key(DesignCommand::CycleGrid.key());
        assert_eq!(app.state.design.grid, predicted, "cycling from {style:?}");
    }
}

/// In a symbol, G and View > Grid set the schematic's own grid style, which
/// the symbol canvas draws, and leave the symbol's snap and pitch alone;
/// View > Grid's symbol rows set those.
#[test]
fn a_symbol_draws_the_schematic_grid_style_and_keeps_its_own_snap() {
    use rspice_app_state::state::GridStyle;
    use rspice_schematic_editor::symbol_editor::session::SymbolGridSpacing;
    let mut app = app_with_selected_authored_symbol();
    app.state
        .open_workspace_view(rspice_app_state::state::CellViewRef::new(
            "command_test",
            "amp",
            "symbol",
        ));
    assert!(active_symbol_editor(&app));
    app.state.design.set_grid_style(GridStyle::Dots);
    app.state.design.symbol.editor.snap_to_grid = false;

    app.execute_command_key(DesignCommand::CycleGrid.key());
    assert_eq!(app.state.design.grid, GridStyle::Lines);
    assert!(!app.state.design.symbol.editor.snap_to_grid);

    let off = DesignCommand::GridOff.key();
    assert!(
        app.command_key_enabled(off),
        "View > Grid works in a symbol"
    );
    app.execute_command_key(off);
    assert_eq!(app.state.design.grid, GridStyle::Off);

    let snap = DesignCommand::SymbolSnapToGrid.key();
    app.execute_command_key(snap);
    assert!(app.state.design.symbol.editor.snap_to_grid);

    let fine = DesignCommand::SymbolGridSpacing(SymbolGridSpacing::Two).key();
    app.execute_command_key(fine);
    assert_eq!(
        app.state.design.symbol.editor.grid_spacing,
        SymbolGridSpacing::Two
    );
    assert_eq!(
        app.state.design.grid,
        GridStyle::Off,
        "the pitch is not the style"
    );
}

#[test]
fn schematic_zoom_commands_match_the_mockup_bounds_and_request_a_real_fit() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    app.state.model.schematic.session.editor.needs_fit = false;
    app.state
        .model
        .schematic
        .session
        .editor
        .needs_drawing_sheet_fit = false;

    // The canvas carries a zoom command out on its next frame, pivoting on
    // its middle (audit E-1), so each step draws one.
    app.state.model.schematic.session.editor.zoom = 1.0;
    app.execute_command_key(ids::ZOOM_IN);
    draw_schematic_canvas(&mut app.state, 800.0, 600.0);
    assert!((app.state.model.schematic.session.editor.zoom - 1.2).abs() < f64::EPSILON);

    app.state.model.schematic.session.editor.zoom = 1.0;
    app.execute_command_key(ids::ZOOM_OUT);
    draw_schematic_canvas(&mut app.state, 800.0, 600.0);
    assert!((app.state.model.schematic.session.editor.zoom - (1.0 / 1.2)).abs() < f64::EPSILON);

    app.state.model.schematic.session.editor.zoom = 0.251;
    app.execute_command_key(ids::ZOOM_OUT);
    draw_schematic_canvas(&mut app.state, 800.0, 600.0);
    assert_eq!(app.state.model.schematic.session.editor.zoom, 0.25);

    app.state.model.schematic.session.editor.zoom = 7.99;
    app.execute_command_key(ids::ZOOM_IN);
    draw_schematic_canvas(&mut app.state, 800.0, 600.0);
    assert_eq!(app.state.model.schematic.session.editor.zoom, 8.0);

    app.state.model.schematic.session.editor.zoom = 3.5;
    app.state.model.schematic.session.editor.pan = (127.0, -81.0);
    app.state.model.schematic.session.editor.needs_fit = false;
    app.state
        .model
        .schematic
        .session
        .editor
        .needs_drawing_sheet_fit = false;
    app.execute_command_key(ids::ZOOM_FIT);
    assert_eq!(app.state.model.schematic.session.editor.zoom, 3.5);
    assert_eq!(app.state.model.schematic.session.editor.pan, (127.0, -81.0));
    assert!(!app.state.model.schematic.session.editor.needs_fit);
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .needs_drawing_sheet_fit
    );

    app.execute_command_key(DesignCommand::FitSchematicContent.key());
    assert!(app.state.model.schematic.session.editor.needs_fit);
    assert!(
        !app.state
            .model
            .schematic
            .session
            .editor
            .needs_drawing_sheet_fit
    );
}

/// Draw the schematic canvas for one frame in a `width` x `height` panel, so
/// requests the commands leave for the canvas are carried out with its rect.
fn draw_schematic_canvas(state: &mut AppState, width: f32, height: f32) {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let _ = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, height),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    rspice_app_design::schematic::view::render_schematic_view(
                        ui,
                        &mut state.canvas_frame(),
                        None,
                    );
                });
        },
    );
}

/// The world point under the middle of a `width` x `height` canvas.
fn world_at_canvas_centre(app: &RSpiceApp, width: f64, height: f64) -> (f64, f64) {
    let editor = &app.state.model.schematic.session.editor;
    (
        (width / 2.0 - editor.pan.0) / editor.zoom,
        (height / 2.0 - editor.pan.1) / editor.zoom,
    )
}

/// Zoom In, Zoom Out and Zoom 1:1 used to scale about the world origin, so a
/// sheet whose content sits far from (0, 0) slid off the screen one press at
/// a time. With the pointer off the canvas (a toolbar button, a menu row)
/// they pivot on the middle of the canvas.
#[test]
fn zoom_commands_keep_the_middle_of_the_canvas_where_it_was() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    app.state.model.schematic.session.editor.needs_fit = false;
    app.state
        .model
        .schematic
        .session
        .editor
        .needs_drawing_sheet_fit = false;
    app.state.model.schematic.session.editor.zoom = 0.5;
    app.state.model.schematic.session.editor.pan = (400.0 - 2000.0 * 0.5, 300.0 - 100.0 * 0.5);
    draw_schematic_canvas(&mut app.state, 800.0, 600.0);
    assert_eq!(world_at_canvas_centre(&app, 800.0, 600.0), (2000.0, 100.0));

    for (command, zoom) in [
        (WorkbenchCommand::ZoomIn, 0.6),
        (WorkbenchCommand::ZoomIn, 0.72),
        (WorkbenchCommand::ZoomOut, 0.6),
        (WorkbenchCommand::ZoomOneToOne, 1.0),
    ] {
        app.execute_command_key(command.key());
        draw_schematic_canvas(&mut app.state, 800.0, 600.0);
        let editor = &app.state.model.schematic.session.editor;
        assert!(
            (editor.zoom - zoom).abs() < 1e-9,
            "{command:?}: zoom {}",
            editor.zoom
        );
        let (x, y) = world_at_canvas_centre(&app, 800.0, 600.0);
        assert!(
            (x - 2000.0).abs() < 1e-6 && (y - 100.0).abs() < 1e-6,
            "{command:?} moved the middle of the canvas to ({x}, {y})"
        );
    }
}

/// With the pointer resting on a detail, Zoom In and Zoom Out keep that
/// detail under the pointer, as the wheel does, rather than sliding it away
/// toward the middle.
#[test]
fn zoom_keys_keep_the_detail_under_the_pointer_where_it_is() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    app.state.model.schematic.session.editor.needs_fit = false;
    app.state
        .model
        .schematic
        .session
        .editor
        .needs_drawing_sheet_fit = false;
    app.state.model.schematic.session.editor.zoom = 0.5;
    app.state.model.schematic.session.editor.pan = (-600.0, 50.0);
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let pointer = egui::pos2(650.0, 120.0);
    drive_schematic_canvas(
        &mut app.state,
        &ctx,
        vec![egui::Event::PointerMoved(pointer)],
    );
    let world_under_pointer = |app: &RSpiceApp| {
        let editor = &app.state.model.schematic.session.editor;
        (
            (f64::from(pointer.x) - editor.pan.0) / editor.zoom,
            (f64::from(pointer.y) - editor.pan.1) / editor.zoom,
        )
    };
    let before = world_under_pointer(&app);

    for (command, zoom) in [
        (WorkbenchCommand::ZoomIn, 0.6),
        (WorkbenchCommand::ZoomIn, 0.72),
        (WorkbenchCommand::ZoomOut, 0.6),
    ] {
        app.execute_command_key(command.key());
        drive_schematic_canvas(&mut app.state, &ctx, Vec::new());
        let editor = &app.state.model.schematic.session.editor;
        assert!(
            (editor.zoom - zoom).abs() < 1e-9,
            "{command:?}: zoom {}",
            editor.zoom
        );
        let (x, y) = world_under_pointer(&app);
        assert!(
            (x - before.0).abs() < 1e-6 && (y - before.1).abs() < 1e-6,
            "{command:?} slid the detail under the pointer from {before:?} to ({x}, {y})"
        );
    }
}

/// The 25 % floor could not show a whole sheet on a small canvas: Fit Sheet
/// stopped short and cropped the paper. The floor is now the lower of 25 %
/// and the zoom that fits the sheet, so Fit Sheet shows all of it and Zoom
/// Out reaches the same framing.
#[test]
fn fit_sheet_shows_the_whole_sheet_on_a_small_canvas() {
    let (width, height) = (240.0_f32, 180.0_f32);
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    let paper = app
        .state
        .model
        .active_drawing_sheet()
        .geometry
        .paper
        .as_tuple();
    let fits_on_screen = |app: &RSpiceApp| {
        let editor = &app.state.model.schematic.session.editor;
        let left = editor.pan.0 + paper.0 * editor.zoom;
        let top = editor.pan.1 + paper.1 * editor.zoom;
        let right = editor.pan.0 + paper.2 * editor.zoom;
        let bottom = editor.pan.1 + paper.3 * editor.zoom;
        left >= -1e-6
            && top >= -1e-6
            && right <= f64::from(width) + 1e-6
            && bottom <= f64::from(height) + 1e-6
    };

    app.execute_command_key(ids::ZOOM_FIT);
    draw_schematic_canvas(&mut app.state, width, height);
    assert!(
        fits_on_screen(&app),
        "Fit Sheet left the paper cropped at zoom {}",
        app.state.model.schematic.session.editor.zoom
    );
    let fit_zoom = app.state.model.schematic.session.editor.zoom;
    assert!(fit_zoom < 0.25, "a small canvas needs less than 25 %");

    app.state.model.schematic.session.editor.zoom = 0.25;
    for _ in 0..20 {
        app.execute_command_key(ids::ZOOM_OUT);
        draw_schematic_canvas(&mut app.state, width, height);
    }
    assert!(
        (app.state.model.schematic.session.editor.zoom - fit_zoom).abs() < 1e-9,
        "Zoom Out stops at the zoom that fits the sheet, not above or below it"
    );
}

/// Zoom to Selection frames what is selected; Zoom Box frames a rectangle
/// dragged on the canvas. Neither existed.
#[test]
fn zoom_to_selection_and_zoom_box_are_commands() {
    let registry = vocabulary::command_registry();
    for id in ["zoom-to-selection", "zoom-box"] {
        let key = registry.resolve(id);
        assert!(
            key.and_then(WorkbenchCommand::from_key).is_some(),
            "{id} is not a command"
        );
        assert!(
            key.and_then(|key| registry.spec(key))
                .is_some_and(|spec| spec.flags.contains(CommandFlags::PALETTE_VISIBLE)),
            "{id} is not offered in the palette"
        );
    }
}

#[test]
fn zoom_to_selection_frames_what_is_selected() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    app.state.model.schematic.session.editor.needs_fit = false;
    app.state
        .model
        .schematic
        .session
        .editor
        .needs_drawing_sheet_fit = false;
    let resistor = rspice_app_state::state::Component::new(
        41,
        rspice_app_state::state::ComponentType::Resistor,
        rspice_app_state::state::Point::new(3000, 2000),
    );
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(resistor.clone());
    let (min, max) = rspice_app_design::schematic::view::schematic_symbol_context(&app.state)
        .component_bounds(&resistor);
    let (min_x, min_y, max_x, max_y) = (min.x, min.y, max.x, max.y);
    draw_schematic_canvas(&mut app.state, 800.0, 600.0);
    assert!(
        !app.command_key_enabled(ids::ZOOM_TO_SELECTION),
        "nothing is selected"
    );

    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(41);
    assert!(app.command_key_enabled(ids::ZOOM_TO_SELECTION));
    app.execute_command_key(ids::ZOOM_TO_SELECTION);
    draw_schematic_canvas(&mut app.state, 800.0, 600.0);

    let (x, y) = world_at_canvas_centre(&app, 800.0, 600.0);
    let centre = (
        f64::from(min_x + max_x) / 2.0,
        f64::from(min_y + max_y) / 2.0,
    );
    assert!((x - centre.0).abs() < 1e-6 && (y - centre.1).abs() < 1e-6);
    assert!(
        app.state.model.schematic.session.editor.zoom > 1.0,
        "one part fills the canvas"
    );
}

/// One frame of the canvas with these pointer events, on a context that
/// lives across frames so egui can tell a drag from a click.
fn drive_schematic_canvas(state: &mut AppState, ctx: &egui::Context, events: Vec<egui::Event>) {
    let _ = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            events,
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    rspice_app_design::schematic::view::render_schematic_view(
                        ui,
                        &mut state.canvas_frame(),
                        None,
                    );
                });
        },
    );
}

#[test]
fn zoom_box_frames_the_dragged_rectangle_and_lets_go() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    app.state.model.schematic.session.editor.needs_fit = false;
    app.state
        .model
        .schematic
        .session
        .editor
        .needs_drawing_sheet_fit = false;
    app.state.model.schematic.session.editor.zoom = 1.0;
    app.state.model.schematic.session.editor.pan = (0.0, 0.0);
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    drive_schematic_canvas(&mut app.state, &ctx, Vec::new());

    app.execute_command_key(ids::ZOOM_BOX);
    assert!(app.state.model.schematic.session.editor.zoom_box.armed);
    let (from, to) = (egui::pos2(100.0, 100.0), egui::pos2(300.0, 250.0));
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    for events in [
        vec![egui::Event::PointerMoved(from)],
        vec![button(from, true)],
        vec![egui::Event::PointerMoved(egui::pos2(200.0, 175.0))],
        vec![egui::Event::PointerMoved(to)],
        vec![button(to, false)],
        Vec::new(),
    ] {
        drive_schematic_canvas(&mut app.state, &ctx, events);
    }

    let editor = &app.state.model.schematic.session.editor;
    assert!(!editor.zoom_box.armed, "the box is one-shot");
    assert!(
        editor.zoom > 3.0,
        "the 200 x 150 box fills the canvas, zoom {}",
        editor.zoom
    );
    let (x, y) = world_at_canvas_centre(&app, 800.0, 600.0);
    assert!(
        (x - 200.0).abs() < 1.0 && (y - 175.0).abs() < 1.0,
        "the box's middle is the canvas's middle, not ({x}, {y})"
    );
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .is_empty(),
        "the drag drew a zoom box, not a selection marquee"
    );
}

#[test]
fn escape_lets_go_of_an_armed_zoom_box() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    app.execute_command_key(ids::ZOOM_BOX);
    assert!(app.state.model.schematic.session.editor.zoom_box.armed);
    app.execute_command_key(ids::CANCEL);
    assert!(!app.state.model.schematic.session.editor.zoom_box.armed);
}

#[test]
fn full_screen_command_enters_in_the_same_frame_with_no_dialog() {
    let mut app = RSpiceApp::test_instance();
    assert!(!app.state.workbench.full_screen_presentation);
    assert_eq!(take_full_screen_request(&mut app), None);

    app.execute_command_key(ShellCommand::ToggleFullScreen.key());

    assert!(!app.state.dialog_modal_open());
    assert!(app.state.workbench.full_screen_presentation);
    assert!(app.state.workbench.full_screen);
    assert_eq!(take_full_screen_request(&mut app), Some(true));

    app.execute_command_key(ShellCommand::ToggleFullScreen.key());

    assert!(!app.state.workbench.full_screen_presentation);
    assert!(!app.state.workbench.full_screen);
    assert_eq!(take_full_screen_request(&mut app), Some(false));
}

fn take_full_screen_request(app: &mut RSpiceApp) -> Option<bool> {
    use rspice_app_workbench::workbench::framework::requests::FullScreen;
    app.state
        .workbench
        .outbox
        .take::<FullScreen>()
        .map(|FullScreen(enabled)| enabled)
}
