//! The canvas scene composed for a whole application.

use crate::workbench::app_state::AppState;
use egui::Rect;
use rspice_app_state::state::Point;
use rspice_app_state::state::{Component, ComponentType};
use rspice_ui_kit::raster::HeadlessContext as _;

/// Which of `pins` one canvas frame marks with an open-pin square: the view is
/// at 100 % with the origin at the canvas's top-left corner.
fn marked_pins(ctx: &egui::Context, state: &mut AppState, pins: &[Point]) -> Vec<Point> {
    let size = egui::vec2(800.0, 600.0);
    let editor = &mut state.model.schematic.session.editor;
    (editor.needs_fit, editor.needs_drawing_sheet_fit) = (false, false);
    (editor.pan, editor.zoom) = ((0.0, 0.0), 1.0);
    let mut canvas = Rect::NOTHING;
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
            ..Default::default()
        },
        |ui| {
            canvas = ui.available_rect_before_wrap();
            rspice_app_design::schematic::view::render_schematic_view(
                ui,
                &mut state.canvas_frame(),
                None,
            );
        },
    );
    // The square's outline is a ring of about twenty pixels in the ink of the
    // symbol; the lead alone crosses it on six.
    let picture = rspice_ui_kit::raster::rasterize(ctx, size, &output);
    let ink = rspice_ui_kit::tokens::Tokens::get(ctx).color.symbol;
    let is_marked = |pin: &&Point| {
        let at = canvas.min + egui::vec2(pin.x as f32, pin.y as f32);
        let around = picture.pixels_in(Rect::from_center_size(at, egui::Vec2::splat(6.0)));
        around.filter(|pixel| *pixel == ink).count() >= 12
    };
    pins.iter().filter(is_marked).copied().collect()
}

/// An open pin is marked on the terminal it belongs to, on every sheet.
/// The marks used to be read off the whole cell's projection, which lays
/// the sheet at catalog index k a stride along x, so Sheet 2's marks were
/// drawn a stride away from its pins, off the canvas. Switching sheets
/// changes no topology, and the marks still follow the sheet.
#[test]
fn an_open_pin_on_sheet_two_is_marked_at_its_own_point() {
    let mut state = super::two_sheet_state(&[6], &[7]);
    state.design.grid = rspice_app_state::state::GridStyle::Off;
    let first = Component::new(6, ComponentType::Resistor, Point::new(100, 100));
    let second = Component::new(7, ComponentType::Capacitor, Point::new(300, 200));
    let terminals = |component: &Component| {
        let mut points = component
            .terminal_positions()
            .into_iter()
            .map(|(_, point)| point)
            .collect::<Vec<_>>();
        points.sort_by_key(|point| (point.x, point.y));
        points
    };
    let (first_pins, second_pins) = (terminals(&first), terminals(&second));
    let document = state.model.schematic.document_mut_for_test();
    document.components.extend([first, second]);
    state.model.schematic.bump_topology_version();
    state.sync_active_schematic_to_workspace();
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);

    let pins = [first_pins.clone(), second_pins.clone()].concat();
    assert_eq!(marked_pins(&ctx, &mut state, &pins), first_pins, "Sheet 1");

    let key = state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    let catalog = state
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog_mut(&key)
        .expect("two sheets");
    let sheet_two = catalog.sheets()[1].id();
    catalog.set_active(sheet_two).expect("Sheet 2 opens");
    assert_eq!(
        marked_pins(&ctx, &mut state, &pins),
        second_pins,
        "Sheet 2's open pins are marked where the canvas draws them"
    );
}
