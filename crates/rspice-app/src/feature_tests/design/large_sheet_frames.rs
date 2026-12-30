//! What a frame of the Design page does on a sheet of 2,000 parts, counted.
//!
//! A frame that works out the sheet's connections again, or searches the
//! drawing once for every selected object, draws exactly what one that does
//! neither draws. So these count: a frame in which nothing changed works out
//! no connections, and a menu's rows all answer from one look at the
//! selection.

use rspice_app_design::schematic::view::context_menu::{
    action_availability, context_menu_view, select_context_target,
};
use rspice_app_design::schematic::view::frame_cost::{COLUMNS, ROWS, scale_fixture_of};
use rspice_app_design::schematic::view::schematic_symbol_context;
use rspice_app_design::workbench::design::navigator::lists::NavigatorList;
use rspice_app_state::state::{Component, ComponentType, Point};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_design_model::work_tally;
use rspice_schematic_editor::view::context_menu::ContextAction;
use rspice_schematic_editor::view::pointer_target::PointerTarget;
use rspice_simulation_contract::cost_probe::{Derivation, count, reset};

use super::app_state_of;
use super::navigator::NavigatorPanel;
use crate::workbench::RSpiceApp;

/// The first of the parts [`large_design`] places beside the fixture's.
const VIN: u64 = 900_001;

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
        let part = Component::new(VIN + index as u64, kind, at).with_name_value(name, "1");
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

/// Turn the switch to `list`, and settle on it.
fn show_list(panel: &mut NavigatorPanel, list: NavigatorList) {
    panel.app.state.design.navigator.view.list = list;
    panel.pass(Vec::new());
    panel.pass(Vec::new());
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

/// Moving the mouse with any list of the navigator open works out no
/// connections, and neither does a frame of a drag. An edit not saved shows in
/// the next frame.
#[test]
fn a_navigator_frame_works_the_connections_out_only_after_an_edit() {
    let mut panel = NavigatorPanel::open_within(large_design(), 6000.0);
    for list in NavigatorList::ALL {
        show_list(&mut panel, list);
        assert_eq!(work_of_a_frame(&mut panel), (0, 0), "{list:?}");
    }

    // The list brings the part selected on the drawing into view.
    let selection = &mut panel.app.state.model.schematic.session.editor.selection;
    selection.select_component(VIN);
    show_list(&mut panel, NavigatorList::Parts);
    panel.settle();
    set_value(&mut panel, "VIN", "3.3");
    panel.pass(Vec::new());
    let said = |panel: &NavigatorPanel| {
        let mut rows = panel.controls.iter().map(|(label, _, _)| label.as_str());
        rows.any(|label| label.contains("3.3"))
            || panel.runs.iter().any(|(text, _, _)| text.contains("3.3"))
    };
    assert!(said(&panel), "the source's row follows the edit");
    for list in NavigatorList::ALL {
        show_list(&mut panel, list);
        assert_eq!(work_of_a_frame(&mut panel), (0, 0), "{list:?}");
    }

    panel.app.state.model.schematic.begin_operation("Move");
    for (list, value) in NavigatorList::ALL
        .into_iter()
        .zip(["3.4", "3.5", "3.6", "3.7"])
    {
        show_list(&mut panel, list);
        set_value(&mut panel, "VIN", value);
        assert_eq!(work_of_a_frame(&mut panel), (0, 0), "{list:?} in a drag");
    }
}

/// Every row of the menu answers from one look at the selection, however
/// much is selected.
#[test]
fn a_menu_over_everything_selected_looks_at_the_selection_once() {
    let mut app = large_design();
    let state = &mut app.state;
    let document = state.model.schematic.document();
    let parts: Vec<u64> = document.components.iter().map(|part| part.id).collect();
    let wires: Vec<u64> = document.wires.iter().map(|wire| wire.id).collect();
    let selection = &mut state.model.schematic.session.editor.selection;
    selection.components.extend(&parts);
    selection.wires.extend(wires);
    let over = Some(PointerTarget::Component(parts[0]));
    let target = select_context_target(&mut state.canvas_parts(), over);
    state.design.interaction.context_target = Some((target, (400, 400)));
    let symbols = schematic_symbol_context(state);

    reset();
    let menu = context_menu_view(&state.canvas_facts(), &symbols, &egui::Context::default());

    assert_eq!(count(Derivation::SelectedObjects), 1);
    assert!(menu.is_some_and(|menu| menu.entries.len() > 10));
    assert!(action_availability(ContextAction::Copy, &state.canvas_facts()).0);
}
