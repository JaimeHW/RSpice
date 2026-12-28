//! What a frame of the Design page does on a sheet of 2,000 parts, counted.
//!
//! A frame that works out the sheet's connections again draws exactly what one
//! that does not draws. So these count: a frame in which nothing changed works
//! out no connections.

use rspice_app_design::schematic::view::frame_cost::{COLUMNS, ROWS, scale_fixture_of};
use rspice_app_state::state::{Component, ComponentType, Point};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_design_model::work_tally;
use rspice_simulation_contract::cost_probe::{Derivation, count, reset};

use super::app_state_of;
use super::navigator::NavigatorPanel;
use crate::workbench::RSpiceApp;

/// The scale fixture with two sources and an RF port beside its parts.
fn large_design() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state = app_state_of(scale_fixture_of(COLUMNS, ROWS).state);
    app.state.workbench.activate(Workspace::Design);
    for (index, kind, name) in [
        (0, ComponentType::VoltageSource, "VIN"),
        (1, ComponentType::CurrentSource, "IBIAS"),
        (2, ComponentType::RfPort, "P1"),
    ] {
        let at = Point::new(100, 300 + index * 200);
        let part = Component::new(900_001 + index as u64, kind, at).with_name_value(name, "1");
        let schematic = &mut app.state.model.schematic;
        schematic.document_mut_for_test().components.push(part);
    }
    app.state.sync_active_schematic_to_workspace();
    app
}

/// The value of the source `name`, as the live drawing holds it.
fn set_value(panel: &mut NavigatorPanel, name: &str, value: &str) {
    let document = panel.app.state.model.schematic.document_mut_for_test();
    let mut parts = document.components.iter_mut();
    let source = parts.find(|part| part.name == name).expect("placed");
    source.value = value.to_owned();
}

/// The connectivity passes of one frame of the navigator, and how often it
/// read the sheet's excitations.
fn work_of_a_frame(panel: &mut NavigatorPanel) -> (usize, usize) {
    reset();
    let _ = work_tally::take();
    panel.pass(vec![egui::Event::PointerMoved(egui::pos2(5.0, 5.0))]);
    let passes = work_tally::take().connectivity_passes;
    (passes, count(Derivation::PlacedSources))
}

/// Moving the mouse with the navigator open works out no connections, and
/// neither does a frame of a drag. An edit not saved shows in the next frame.
#[test]
fn a_navigator_frame_works_the_connections_out_only_after_an_edit() {
    let mut panel = NavigatorPanel::open_within(large_design(), 6000.0);
    assert_eq!(work_of_a_frame(&mut panel), (0, 0));

    set_value(&mut panel, "VIN", "3.3");
    panel.pass(Vec::new());
    let said = |panel: &NavigatorPanel| {
        let mut rows = panel.controls.iter().map(|(label, _, _)| label.as_str());
        rows.any(|label| label.contains("3.3"))
            || panel.runs.iter().any(|(text, _, _)| text.contains("3.3"))
    };
    assert!(said(&panel), "the source's row follows the edit");
    assert_eq!(work_of_a_frame(&mut panel), (0, 0));

    panel.app.state.model.schematic.begin_operation("Move");
    set_value(&mut panel, "VIN", "3.4");
    assert_eq!(work_of_a_frame(&mut panel), (0, 0));
}
