//! The Excitations page over the whole design, not one sheet.
//!
//! Split out of `page_tests.rs` when that file crossed its line budget: the
//! family arrived as one self-contained block and reads as one.

use super::page_contracts::render_with;
use crate::workbench::RSpiceApp;
use rspice_app_state::state::SimulationPage;

/// Give the fixture project one more schematic master: the library cell view,
/// and the content the projection will materialize for it.
fn add_master(app: &mut RSpiceApp, cell: &str, schematic: rspice_app_state::state::SchematicState) {
    use rspice_app_state::state::{CellViewRef, Library, View, ViewType};

    if app
        .state
        .model
        .library_manager
        .get_library("work")
        .is_none()
    {
        app.state
            .model
            .library_manager
            .add_library(Library::new("work"));
    }
    let owner = app
        .state
        .model
        .library_manager
        .get_library_mut("work")
        .expect("the fixture library exists");
    let target = owner.get_or_create_cell(cell);
    if target.get_view("schematic").is_none() {
        target.add_view(View::new("schematic", ViewType::Schematic));
    }
    app.state
        .model
        .workspace
        .insert_schematic_editor(CellViewRef::new("work", cell, "schematic").key(), schematic);
}

/// One component of the fixture design, under the name the deck carries.
fn seeded(
    id: u64,
    kind: rspice_app_state::state::ComponentType,
    name: &str,
    params: &str,
) -> rspice_app_state::state::Component {
    let mut component = rspice_app_state::state::Component::new(
        id,
        kind,
        rspice_app_state::state::Point::new(60, 60),
    );
    component.name = name.to_owned();
    component.params = params.to_owned();
    component
}

/// A root placing one supply and two instances of a master that places a sine
/// source and an RF port.
fn hierarchical_excitations(app: &mut RSpiceApp) {
    use rspice_app_state::state::{ComponentType, LibraryCellInstance, Point};

    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(seeded(801, ComponentType::VoltageSource, "VDD", "dc=5"));
    for (id, name) in [(802, "XA"), (803, "XB")] {
        let mut instance = rspice_app_state::state::Component::new(
            id,
            ComponentType::CellInstance,
            Point::new(80, 80),
        )
        .with_library_cell(LibraryCellInstance::new("work", "afe", "schematic"));
        instance.name = name.to_owned();
        app.state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(instance);
    }
    app.state.sync_active_schematic_to_workspace();

    let mut child = rspice_app_state::state::SchematicState::default();
    child.document_mut_for_test().components.push(seeded(
        811,
        ComponentType::VoltageSourceSin,
        "V1",
        "freq=1k",
    ));
    child.document_mut_for_test().components.push(seeded(
        812,
        ComponentType::RfPort,
        "P1",
        "port=1 z0=50",
    ));
    add_master(app, "afe", child);
}

/// The page that answers what drives this circuit answers about the whole
/// design.
///
/// It read the editor's buffer, so the root of every hierarchical design was
/// told it places nothing but its own supplies — while the run drove every
/// source drawn below it, and the eyebrow counted the wrong number above a
/// table that listed none of them. The Occurrence column is what tells the two
/// rows one drawn source becomes apart.
#[test]
fn the_excitations_page_states_every_occurrence_the_run_drives_a_source_at() {
    let rendered = render_with(
        SimulationPage::Excitations,
        1200.0,
        hierarchical_excitations,
    );

    assert_eq!(
        rendered
            .lines()
            .filter(|line| line.trim() == "Occurrence")
            .count(),
        1,
        "the one head over both bands names the column that qualifies a reference:\n{rendered}"
    );
    for occurrence in ["/XA", "/XB"] {
        assert_eq!(
            rendered
                .lines()
                .filter(|line| line.trim() == occurrence)
                .count(),
            2,
            "{occurrence} reaches one source and one RF port, and each is a row:\n{rendered}"
        );
    }
    assert!(
        rendered.contains("port number 1 shared"),
        "one port drawn once and reached twice claims one index of one matrix:\n{rendered}"
    );
}

/// An instance the top cell places names that cell, rather than a lone
/// `/` or an empty cell.
///
/// An empty cell in a ledger reads as a value the page failed to find, and a
/// lone `/` read as a glitch; the name says which cell the row stands in.
#[test]
fn a_root_placed_excitation_states_the_root_rather_than_an_empty_cell() {
    let rendered = render_with(
        SimulationPage::Excitations,
        1200.0,
        hierarchical_excitations,
    );
    let rows: Vec<&str> = rendered.lines().collect();
    let reference = rows
        .iter()
        .position(|line| line.trim() == "VDD")
        .expect("the root supply is listed");

    let top = rendered_top_cell();
    assert_eq!(
        rows[reference + 2].trim(),
        top,
        "reference, kind, then the occurrence:\n{rendered}"
    );
}

/// The name of the cell the fixture design's top is.
fn rendered_top_cell() -> String {
    RSpiceApp::test_instance()
        .state
        .model
        .workspace
        .content
        .simulation_root_reference()
        .cell
}

/// A source no Stimulus Library definition overrides says where its card
/// comes from, in words, and nothing in front of them.
#[test]
fn a_source_no_definition_overrides_reads_from_schematic() {
    let rendered = render_with(
        SimulationPage::Excitations,
        1200.0,
        hierarchical_excitations,
    );

    assert!(
        rendered.lines().any(|line| line.trim() == "From schematic"),
        "the supply's Definition cell:\n{rendered}"
    );
    assert!(
        !rendered.contains("\u{2014} \u{b7} from schematic"),
        "no dash stands in front of the words:\n{rendered}"
    );
}
