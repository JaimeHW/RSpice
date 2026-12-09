//! Which copy of a model a part runs when it names the file to take it from
//! and another file the run reads first defines the same name.
//!
//! The lookup order asks the file a part names first, then the project's own
//! models, then the files in the project's order. A test reads only the
//! files it ticks: a file it leaves out serves nothing, the one a part names
//! included, so the lookup goes on in order.

use super::fixtures::runnable_state;
use super::*;
use crate::simulation::controller::test_host::RunTestHost;
use crate::state::model_library::ModelFileChoice;
use crate::state::{ComponentType, Point};
use rspice_design::drc::DrcResult;
use std::fs;

/// A foundry file whose sections each define `desd`, read at `tt`, then a
/// vendor file with no sections that defines `desd` too, and a diode `D1`
/// that names `desd` from the vendor file, on a test that ticks the vendor
/// file as `vendor_ticked` says.
fn d1_naming_the_vendor_file(label: &str, vendor_ticked: bool) -> RunTestHost {
    let directory = std::env::temp_dir().join(format!(
        "rspice-named-source-{label}-{}",
        std::process::id()
    ));
    fs::create_dir_all(&directory).expect("fixture directory");
    let foundry = directory.join("foundry180.lib");
    fs::write(
        &foundry,
        "* foundry180\n.lib tt\n.model desd D (IS=1e-15)\n.endl tt\n\
         .lib ff\n.model desd D (IS=2e-15)\n.endl ff\n",
    )
    .expect("write the foundry file");
    let vendor = directory.join("vendor_diodes.lib");
    fs::write(&vendor, "* vendor diodes\n.model desd D (IS=4e-15 N=1.1)\n")
        .expect("write the vendor file");

    let mut state = runnable_state();
    let manager = &mut state.model.model_library_manager;
    manager.clear();
    manager
        .load_library_file(&foundry, Some("tt"))
        .expect("the foundry file reads");
    let vendor = manager
        .load_library_file(&vendor, None)
        .expect("the vendor file reads");
    assert_eq!(vendor, "vendor_diodes");
    state.model.sim_setup.model_file_choices = vec![ModelFileChoice {
        file: vendor.clone(),
        enabled: vendor_ticked,
        sections: Vec::new(),
    }];

    let id = state
        .model
        .schematic
        .add_component(ComponentType::Diode, Point::new(160, 80));
    let diode = state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("the placed diode");
    diode.name = "D1".to_owned();
    diode.value = "desd".to_owned();
    diode.params = format!("model_library={vendor}");
    let mut drc = DrcResult::new();
    drc.completed = true;
    state.model.design_checks.drc_results = Some(drc);
    state.model.design_checks.drc_checked_version = state.model.schematic.topology_version();
    state
}

/// The `desd` cards of the deck the run dispatches.
fn desd_cards(state: &RunTestHost) -> Vec<String> {
    let deck =
        SimulationController::build_prepared_snapshot(state, SimulationRunIntent::SimulateRunSet)
            .expect("the run prepares")
            .executable_netlist()
            .to_owned();
    let cards = deck
        .lines()
        .filter(|line| {
            let mut tokens = line.split_whitespace();
            tokens
                .next()
                .is_some_and(|directive| directive.eq_ignore_ascii_case(".model"))
                && tokens
                    .next()
                    .is_some_and(|name| name.eq_ignore_ascii_case("desd"))
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert!(
        deck.lines()
            .any(|line| line.starts_with("D1 ")
                && line.split_whitespace().any(|token| token == "desd")),
        "{deck}"
    );
    cards
}

/// With the vendor file ticked, D1 runs the vendor's `desd`, though the
/// foundry file comes first, and the deck holds that one card of the name.
#[test]
fn a_part_runs_the_copy_of_the_file_it_names() {
    let cards = desd_cards(&d1_naming_the_vendor_file("ticked", true));
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert!(cards[0].contains("4e-15"), "{cards:?}");
}

/// With the vendor file left out of the test, the file D1 names serves
/// nothing, and D1 runs the foundry's `desd`, the first the test reads.
#[test]
fn a_part_naming_a_file_the_test_leaves_out_runs_the_first_copy_the_test_reads() {
    let cards = desd_cards(&d1_naming_the_vendor_file("left-out", false));
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert!(cards[0].contains("1e-15"), "{cards:?}");
}
