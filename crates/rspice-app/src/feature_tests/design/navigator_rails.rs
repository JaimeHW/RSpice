//! The Navigator's lists drawn through a whole application: parts, the ports of
//! a cell and its RF ports, and the sources of the whole design.

use super::navigator::{NavigatorPanel, interface_design, two_sheet_named_signals};
use crate::workbench::RSpiceApp;
use rspice_app_design::schematic::view::sheet_visibility::SheetScope;
use rspice_app_design::workbench::design::navigator::excitations::{rf_port_meta, rf_port_tooltip};
use rspice_app_design::workbench::design::navigator::hierarchy_tree;
use rspice_app_design::workbench::design::navigator::lists::NavigatorList;
use rspice_app_design::workbench::design::navigator::tests::*;
use rspice_app_design::workbench::design::navigator::*;
use rspice_app_state::state::CellViewRef;
use rspice_app_state::state::ComponentType;
use rspice_app_state::state::InstancePath;
use rspice_app_state::state::PortDirection;
use rspice_app_state::state::SchematicState;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::ui::tokens::Tokens;

/// The Ports list has the interface in the order the deck has it, and numbers
/// every pin with the position it occupies there.
///
/// Document order is the order the pins happened to be drawn in, which is no
/// order at all: the `.SUBCKT` line and the node order of every instance of
/// this cell come from `netlist_order`. A list numbering rows by their place in
/// the file would call a pin `#1` that the deck calls third.
#[test]
fn the_ports_are_listed_in_the_order_the_deck_has_them() {
    let app = interface_design();

    let rows = port_rows(&app.state.model, SheetScope::AllSheets);

    assert_eq!(
        rows.iter()
            .map(|row| (row.spec.name.as_str(), row.meta()))
            .collect::<Vec<_>>(),
        [
            ("ALPHA", "#1 \u{00b7} in".to_owned()),
            ("BETA", "#2 \u{00b7} in".to_owned()),
            ("GAMMA", "#3 \u{00b7} out".to_owned()),
        ]
    );
}

/// A pin whose name declares a vector states the conductors it carries.
///
/// The name is the declaration, so `DATA[7:0]` is one row standing for eight
/// wires. A list that had it as one wire would under-count the interface by
/// seven every time it was read.
#[test]
fn a_vector_pin_states_the_conductors_its_name_declares() {
    let mut app = RSpiceApp::test_instance();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(port(
            404,
            "DATA[7:0]",
            Some(1),
            PortDirection::In,
            "the sampled word",
        ));
    app.state.sync_active_schematic_to_workspace();

    let rows = port_rows(&app.state.model, SheetScope::AllSheets);

    assert_eq!(rows[0].meta(), "#1 \u{00b7} in \u{00b7} [8]");
    let tooltip = rows[0].tooltip();
    assert!(
        tooltip.contains("8 conductors") && tooltip.contains("the sampled word"),
        "the tooltip carries the whole contract: {tooltip}"
    );
}

/// A name declared twice is marked on every row that declares it, in the tone a
/// hazard is stated in rather than the tone a count is.
///
/// The interface takes the first declaration and the rest add no pin, so the
/// list is the only place the reader is told that the sheet shows two ports and
/// the deck has one.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_port_name_declared_twice_is_marked_on_both_rows() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    // Folded for case, because the netlist folds it: `SENSE` and `sense` are
    // one node, declared twice.
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(port(405, "SENSE", Some(1), PortDirection::In, ""));
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(port(406, "sense", Some(2), PortDirection::In, ""));
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(port(407, "CLEAN", Some(3), PortDirection::Out, ""));
    app.state.sync_active_schematic_to_workspace();

    let rows = port_rows(&app.state.model, SheetScope::AllSheets);
    assert_eq!(
        rows.iter()
            .map(|row| (row.spec.name.as_str(), row.duplicated))
            .collect::<Vec<_>>(),
        [("SENSE", true), ("sense", true), ("CLEAN", false)],
        "the repetition is a fact about both declarations, not about the second"
    );
    assert!(
        rows[0].tooltip().contains("declared more than once"),
        "{}",
        rows[0].tooltip()
    );

    // And the marking reaches the screen: a warning painted in the faint tone
    // every other meta column uses is not a warning.
    app.state.design.navigator.view.list = NavigatorList::Ports;
    let panel = NavigatorPanel::open(app);
    let warn = Tokens::get(&panel.ctx).color.warn;
    let tone = |meta: &str| {
        panel
            .runs
            .iter()
            .find(|(run, _, _)| run.as_str() == meta)
            .map(|(_, _, color)| *color)
    };
    assert_eq!(tone("#1 \u{00b7} in"), Some(warn));
    assert_eq!(tone("#2 \u{00b7} in"), Some(warn));
    assert_ne!(
        tone("#3 \u{00b7} out"),
        Some(warn),
        "the pin declared once states no hazard"
    );
}

/// The parts of the drawing in front in natural order, each with what the
/// drawing writes beside it: a value, a source's level, the cell of a block.
/// A ground and a port are a net's and the cell's own marks and no parts of
/// the list.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_parts_are_listed_in_natural_order_with_their_values() {
    use rspice_app_state::state::{Component, Point};

    let mut app = interface_design();
    let part = |id, kind, name: &str, value: &str| {
        Component::new(id, kind, Point::new(100 * id as i32, 400)).with_name_value(name, value)
    };
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .extend([
            part(501, ComponentType::Resistor, "R10", "50"),
            part(502, ComponentType::Resistor, "R2", "1k"),
            part(503, ComponentType::VoltageSource, "VDD", "5"),
            part(504, ComponentType::Ground, "0", "0"),
            placed(505, "X1", "work", "amp"),
        ]);
    app.state.sync_active_schematic_to_workspace();
    let mut panel = NavigatorPanel::open(app);

    let rows = panel.list_rows();
    let names = rows.iter().map(|row| row.split(", ").next().unwrap_or(row));
    assert_eq!(names.collect::<Vec<_>>(), ["R2", "R10", "VDD", "X1"]);
    assert_eq!(rows[0], "R2, 1k");
    assert_eq!(rows[3], "X1, amp");
    assert!(rows[2].contains('5'), "{rows:?}");

    panel.click("R10");
    let editor = &panel.app.state.model.schematic.session.editor;
    assert_eq!(editor.selection.single_component(), Some(501));
    assert_eq!(editor.center_request, Some(Point::new(50_100, 400)));
}

// ------------------------------------------------------------------ RF ports

/// One RF port, as the palette places it: a reference and the parameter string
/// the property sheet writes.
fn rf_port(id: u64, name: &str, params: &str) -> rspice_app_state::state::Component {
    let mut component = rspice_app_state::state::Component::new(
        id,
        ComponentType::RfPort,
        rspice_app_state::state::Point::new(80, 40 + id as i32),
    );
    component.name = name.to_owned();
    component.params = params.to_owned();
    component
}

/// A design whose ports carry `params`, with the navigator active over it.
fn rf_bench(ports: Vec<rspice_app_state::state::Component>) -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .extend(ports);
    app.state.sync_active_schematic_to_workspace();
    app
}

/// The RF ports of the drawing, as the list reads them.
fn listed_rf_ports(
    app: &RSpiceApp,
) -> Vec<rspice_app_state::simulation::placed_sources::PlacedRfPort> {
    rspice_app_state::simulation::placed_sources::placed_rf_ports(
        &app.state.model.schematic,
        app.state.model.sim_setup.analysis_plan.as_ref(),
    )
}

/// A plan holding one analysis of `kind`, enabled.
fn plan_with(
    kind: rspice_app_state::simulation::plan::AnalysisKind,
) -> rspice_app_state::simulation::plan::SimulationPlan {
    let mut plan = rspice_app_state::simulation::plan::SimulationPlan::empty();
    let (instance, _) = plan.insert(kind).expect("the fixture analysis inserts");
    plan.set_enabled(instance, true)
        .expect("the fixture analysis takes its enabled flag");
    plan
}

/// The RF ports stand under the ports of the cell, in the same list, and a
/// drawing with neither says so.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_rf_ports_stand_under_the_ports_of_the_cell() {
    let mut app = interface_design();
    app.state.design.navigator.view.list = NavigatorList::Ports;
    let ports = app.state.model.schematic.document().components.clone();
    let port = rf_port(601, "P1", "port=1 z0=50");
    let document = app.state.model.schematic.document_mut_for_test();
    document.components.push(port);
    app.state.sync_active_schematic_to_workspace();
    let panel = NavigatorPanel::open(app);
    let rows = panel.list_rows();
    assert_eq!(rows.len(), ports.len() + 1, "{rows:?}");
    assert!(rows[ports.len()].starts_with("P1, #1"), "{rows:?}");

    let mut empty = rf_bench(Vec::new());
    empty.state.design.navigator.view.list = NavigatorList::Ports;
    let panel = NavigatorPanel::open(empty);
    assert!(
        panel.painted().contains("This drawing has no ports."),
        "{}",
        panel.painted()
    );
}

/// The list has the RF ports in the order an S-parameter matrix indexes them, and
/// every row states the number it is indexed by, the impedance it presents and
/// what it does behind that impedance.
///
/// Document order is the order the ports happened to be drawn in, which is no
/// order at all: an `.sp` run addresses a port by its `port=` number, so a list
/// in drawing order would put the row a run calls port 1 second.
#[test]
fn the_rf_ports_are_listed_the_way_an_s_parameter_run_indexes_them() {
    let app = rf_bench(vec![
        rf_port(602, "PLOAD", "port=3 z0=75"),
        rf_port(603, "PIN", "port=1 z0=50 pwr=-10"),
        rf_port(604, "POUT", "port=2 z0=5e1"),
    ]);

    let rows = listed_rf_ports(&app);

    assert_eq!(
        rows.iter()
            .map(|port| (port.reference.as_str(), rf_port_meta(port)))
            .collect::<Vec<_>>(),
        [
            (
                "PIN",
                "#1 \u{00b7} Z0 50 \u{00b7} drive \u{00b7} unused".to_owned()
            ),
            // `5e1` and `50` are one impedance, and the list prints them as one.
            (
                "POUT",
                "#2 \u{00b7} Z0 50 \u{00b7} term \u{00b7} unused".to_owned()
            ),
            (
                "PLOAD",
                "#3 \u{00b7} Z0 75 \u{00b7} term \u{00b7} unused".to_owned()
            ),
        ]
    );
}

/// The meta column names what reads the port, and says the plan reads none of
/// them in the words the studio's Excitations page uses.
///
/// The distinction is the point: a source nothing reads is a finding, and a
/// port nothing reads is a termination still loading the design. Borrowing the
/// Sources list's `no analysis uses it` here would call every port of a time-domain
/// testbench a defect.
#[test]
fn an_rf_port_row_names_the_s_parameter_run_that_reads_it() {
    let mut app = rf_bench(vec![rf_port(605, "P1", "port=1 z0=50")]);

    let unread = rf_port_meta(&listed_rf_ports(&app)[0]);
    assert!(
        unread.ends_with("unused"),
        "a plan with no `.sp` run leaves the port unused: {unread}"
    );

    // A transient reaches the port as the two-terminal element the netlist
    // already carries, which is not readership: it would make every plan read
    // every port.
    app.state.model.sim_setup.analysis_plan = Some(plan_with(
        rspice_app_state::simulation::plan::AnalysisKind::Transient,
    ));
    let loaded = rf_port_meta(&listed_rf_ports(&app)[0]);
    assert!(
        loaded.ends_with("unused"),
        "only an `.sp` run indexes a port: {loaded}"
    );

    app.state.model.sim_setup.analysis_plan = Some(plan_with(
        rspice_app_state::simulation::plan::AnalysisKind::SParameter,
    ));
    let read = rf_port_meta(&listed_rf_ports(&app)[0]);
    assert!(
        read.ends_with("S-parameter port"),
        "the row names the part the run reads it as: {read}"
    );
    let tooltip = rf_port_tooltip(&listed_rf_ports(&app)[0], false);
    assert!(
        tooltip.contains("S-parameter port") && !tooltip.contains("disabled"),
        "{tooltip}"
    );
}

/// Two ports claiming one number are marked on both rows, in the tone a hazard
/// is stated in rather than the tone a count is, and the tooltip names the
/// number they are fighting over.
///
/// An S-parameter run addresses a port by its number, so the ports sharing one
/// cannot both be the port that run measures. The meta column has room to paint
/// the row as a hazard but not to say what the hazard is, which is why the
/// sentence is in the tooltip.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn two_rf_ports_claiming_one_number_are_marked_on_both_rows() {
    let mut app = rf_bench(vec![
        rf_port(606, "PA", "port=1 z0=50"),
        rf_port(607, "PB", "port=1 z0=50"),
        rf_port(608, "PC", "port=2 z0=50"),
    ]);

    let rows = listed_rf_ports(&app);
    let collisions = rspice_app_state::simulation::placed_sources::duplicate_port_numbers(&rows);
    assert_eq!(collisions, vec![1]);

    let tooltip = rf_port_tooltip(&rows[0], true);
    assert!(
        tooltip.contains("Port number 1 is claimed by more than one placed port"),
        "the collision names its own number: {tooltip}"
    );
    assert!(
        !rf_port_tooltip(&rows[2], false).contains("claimed by more than one"),
        "the port claiming a number alone states no hazard"
    );

    // The marking reaches the screen in the warning tone, not the faint one. The
    // meta elides beside the port's name in this list: it is found by its opening.
    app.state.design.navigator.view.list = NavigatorList::Ports;
    let panel = NavigatorPanel::open(app);
    let warn = Tokens::get(&panel.ctx).color.warn;
    let tone = |meta: &str| {
        panel
            .runs
            .iter()
            .filter(|(run, _, _)| !run.is_empty())
            .find(|(run, _, _)| meta.starts_with(run.trim_end_matches('\u{2026}')))
            .map(|(_, _, color)| *color)
    };
    assert_eq!(tone(&rf_port_meta(&rows[0])), Some(warn));
    assert_eq!(tone(&rf_port_meta(&rows[1])), Some(warn));
    assert_ne!(
        tone(&rf_port_meta(&rows[2])),
        Some(warn),
        "the port claiming its number alone states no hazard"
    );
}

/// The tooltip carries what the row has no room for: the terminals the port
/// sits across, and the sentence that a plan holding no `.sp` run is not a
/// plan that broke the port.
#[test]
fn an_rf_port_tooltip_reads_the_port_the_row_could_only_summarise() {
    let app = rf_bench(vec![rf_port(609, "P1", "port=1 z0=50")]);
    let rows = listed_rf_ports(&app);

    let tooltip = rf_port_tooltip(&rows[0], false);
    assert!(
        tooltip.starts_with("P1 \u{00b7} term \u{00b7} Z0 50"),
        "{tooltip}"
    );
    assert!(
        tooltip.contains("No S-parameter analysis in this test reads this port"),
        "{tooltip}"
    );
}

// ------------------------------------------------ the whole design's sources

/// One independent source, as the palette places it.
fn source(
    id: u64,
    kind: ComponentType,
    name: &str,
    params: &str,
) -> rspice_app_state::state::Component {
    let mut component = rspice_app_state::state::Component::new(
        id,
        kind,
        rspice_app_state::state::Point::new(120, 40 + id as i32),
    );
    component.name = name.to_owned();
    component.params = params.to_owned();
    component
}

/// The design the list of sources exists for: the root places `VDD` and two
/// instances of one master, and that master places a source and an RF port.
///
/// Two instances rather than one, because the multiplicity is the claim — a run
/// flattens the hierarchy, so the master's `V1` is two cards in the deck and the
/// list owes the reader a row for each.
fn hierarchical_excitations() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(source(701, ComponentType::VoltageSource, "VDD", "dc=5"));
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(placed(702, "XA", "work", "afe"));
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(placed(703, "XB", "work", "afe"));
    app.state.sync_active_schematic_to_workspace();

    let mut child = SchematicState::default();
    child.document_mut_for_test().components.push(source(
        711,
        ComponentType::VoltageSourceSin,
        "V1",
        "freq=1k",
    ));
    child
        .document_mut_for_test()
        .components
        .push(rf_port(712, "P1", "port=1 z0=50"));
    add_master(&mut app.state.model, "work", "afe", child);
    app
}

/// Every source of the whole design, at every occurrence the run reaches it
/// through, whichever drawing is in front. A row of another occurrence states
/// the way to it in front of the reference, because `V1` names nothing until
/// that is read and one drawn source is two rows here.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_sources_are_those_of_every_block_the_run_reaches() {
    let mut app = hierarchical_excitations();
    app.state.design.navigator.view.list = NavigatorList::Sources;
    app.state.model.sim_setup.analysis_plan = Some(plan_with(
        rspice_app_state::simulation::plan::AnalysisKind::Transient,
    ));
    let mut panel = NavigatorPanel::open(app);

    let rows = panel.list_rows();
    assert!(
        matches!(rows.as_slice(), [vdd, a, b]
            if vdd.starts_with("VDD, ") && a.starts_with("XA / V1, ") && b.starts_with("XB / V1, ")),
        "the root's own source leads, and each block says where its source is: {rows:?}"
    );
    assert!(!panel.painted().contains("no analysis uses it"));

    let model = &mut panel.app.state.model;
    model.sim_setup.analysis_plan =
        Some(rspice_app_state::simulation::plan::SimulationPlan::empty());
    panel.pass(Vec::new());
    let warn = Tokens::get(&panel.ctx).color.warn;
    let unused = panel
        .runs
        .iter()
        .filter(|(run, _, _)| run == "no analysis uses it")
        .map(|(_, _, color)| *color)
        .collect::<Vec<_>>();
    assert_eq!(unused, [warn; 3], "a test that reads no source marks each");
}

/// The RF ports are the whole design's too. A number claimed by two
/// occurrences is the finding: the run indexes the flattened design, so one
/// port drawn once and reached twice claims one index of one matrix.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_number_two_occurrences_of_one_master_both_claim_is_marked() {
    let mut app = hierarchical_excitations();
    app.state.design.navigator.view.list = NavigatorList::Ports;
    let panel = NavigatorPanel::open(app);

    let rows = panel.list_rows();
    assert!(
        matches!(rows.as_slice(), [a, b]
            if a.starts_with("XA / P1, ") && b.starts_with("XB / P1, ")),
        "{rows:?}"
    );
    let warn = Tokens::get(&panel.ctx).color.warn;
    let meta = panel
        .runs
        .iter()
        .filter(|(run, _, _)| run.starts_with("#1"))
        .map(|(_, _, color)| *color)
        .collect::<Vec<_>>();
    assert_eq!(
        meta,
        [warn, warn],
        "both rows carry the hazard, because the collision is a fact about the pair"
    );
}

/// Open the clicked occurrence before selecting its component; component IDs
/// belong to their schematic and can repeat across documents.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_source_of_another_block_opens_it_rather_than_selecting_here() {
    let mut app = hierarchical_excitations();
    app.state.design.navigator.view.list = NavigatorList::Sources;
    let mut panel = NavigatorPanel::open(app);
    let occurrence = InstancePath::root()
        .child("XB")
        .expect("the fixture instance is nameable");

    panel.click("XB / V1");
    let state = &panel.app.state;

    assert_eq!(
        state.model.workspace.content.occurrence_path(),
        occurrence,
        "the click lands the session on the occurrence the row names"
    );
    assert_eq!(
        state.model.workspace.content.active_view,
        CellViewRef::new("work", "afe", "schematic")
    );
    assert!(
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_component(711),
        "and selects the instance there, once the session is standing on it"
    );
}

/// Show on a stimulus's user reaches a follower drawn two levels down: it
/// opens the occurrence the source is drawn in, selects the source there and
/// centres the view on it. It used to bring Design forward on the root and
/// stop.
#[test]
fn show_reaches_a_follower_drawn_two_levels_down() {
    use crate::feature_tests::replay::Replay;
    use egui::accesskit::Role;

    let mut replay = Replay::new();
    let app = &mut replay.app;
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(placed(721, "XA", "work", "mid"));
    app.state.sync_active_schematic_to_workspace();
    let mut mid = SchematicState::default();
    mid.document_mut_for_test()
        .components
        .push(placed(722, "XB", "work", "leaf"));
    add_master(&mut app.state.model, "work", "mid", mid);
    let stimulus = super::stimulus_link_drawn::definition(
        "sensor_drive",
        ComponentType::VoltageSourceSin,
        "0",
        "va=3m freq=1k",
    );
    let mut follower = source(731, ComponentType::VoltageSourceSin, "V1", "");
    stimulus
        .use_on(&mut follower)
        .expect("the source follows the stimulus");
    let mut leaf = SchematicState::default();
    leaf.document_mut_for_test().components.push(follower);
    add_master(&mut app.state.model, "work", "leaf", leaf);
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(stimulus)
        .expect("insert");
    app.state.design.selected_stimulus_definition = Some("sensor_drive".to_owned());
    app.state.workbench.activate(Workspace::Stimulus);

    replay.click("Show in schematic", Role::Button);

    let state = &replay.app.state;
    assert_eq!(
        state.model.workspace.content.occurrence_path(),
        InstancePath::root()
            .child("XA")
            .and_then(|path| path.child("XB"))
            .expect("the fixture path is nameable"),
        "Show lands on the occurrence the follower is drawn in"
    );
    assert_eq!(
        state.model.workspace.content.active_view,
        CellViewRef::new("work", "leaf", "schematic")
    );
    let editor = &state.model.schematic.session.editor;
    assert!(
        editor.selection.has_component(731),
        "and selects the follower there"
    );
    // Where a point is drawn on the canvas, in the canvas's own points.
    let drawn = |replay: &Replay, at: rspice_app_state::state::Point| {
        let editor = &replay.app.state.model.schematic.session.editor;
        (
            editor.pan.0 + f64::from(at.x) * editor.zoom,
            editor.pan.1 + f64::from(at.y) * editor.zoom,
        )
    };
    let follower = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == 731)
        .map(|component| component.pos)
        .expect("the follower");
    let shown = drawn(&replay, follower);
    // The canvas's middle, found by centring it on another point.
    let elsewhere = rspice_app_state::state::Point::new(follower.x + 200, follower.y - 120);
    replay
        .app
        .state
        .model
        .schematic
        .session
        .editor
        .center_request = Some(elsewhere);
    replay.frames(Vec::new());
    let middle = drawn(&replay, elsewhere);
    assert!(
        (shown.0 - middle.0).abs() < 0.5 && (shown.1 - middle.1).abs() < 0.5,
        "and centres the view on it: drawn at {shown:?}, the middle is {middle:?}"
    );
}

/// The row of a part drawn on another sheet brings that sheet forward and
/// selects the part there. The click used to select it on the sheet in front,
/// which the canvas dropped on its next frame, and pan to an empty spot.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_part_on_another_sheet_brings_its_sheet_forward_and_is_selected() {
    let mut panel = NavigatorPanel::open(two_sheet_named_signals());

    panel.click("VBIAS");

    let model = &mut panel.app.state.model;
    assert_eq!(
        model.sheet_name(model.active_sheet_id().expect("a sheet is active")),
        "Output stage"
    );
    model.retain_selection_on_active_sheet();
    assert!(model.schematic.session.editor.selection.has_component(302));
    assert_eq!(
        model.schematic.session.editor.center_request,
        Some(rspice_app_state::state::Point::new(20, 20))
    );
}

/// The occurrence being edited is listed once, from the live buffer.
///
/// Both readings can reach it — the projection binds it and the editor holds
/// it — and the row that has to survive is the editor's, because that is the one
/// carrying uncommitted edits and answering the object menu.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_occurrence_in_front_of_the_reader_is_listed_once_and_from_its_buffer() {
    let mut app = hierarchical_excitations();
    let occurrence = InstancePath::root()
        .child("XA")
        .expect("the fixture instance is nameable");
    hierarchy_tree::open_occurrence(
        &mut app.state.design,
        &mut app.state.model,
        &mut app.state.workbench,
        &app.state.runs,
        &occurrence,
    );

    app.state.design.navigator.view.list = NavigatorList::Sources;
    let panel = NavigatorPanel::open(app);

    let rows = panel.list_rows();
    assert!(
        matches!(rows.as_slice(), [here, root, other]
            if here.starts_with("V1, ")
                && root.starts_with("/ VDD, ")
                && other.starts_with("XB / V1, ")),
        "the drawing in front is read as it stands and carries no path, and the second \
         instance keeps the row that reaches it: {rows:?}"
    );
}
