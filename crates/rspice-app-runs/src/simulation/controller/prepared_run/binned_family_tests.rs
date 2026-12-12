//! A binned family bound by its name, from the schematic to the bin the
//! engine runs.
//!
//! The Properties picker binds `nch`, never one of its bins; these cases hold
//! that the prepared deck names `nch` with the library's every bin beside it,
//! and that the engine — not the deck — chooses the bin from the instance's L
//! and W, or refuses an instance no bin holds.

use super::*;
use crate::simulation::controller::test_host::RunTestHost;
use crate::state::ComponentType;
use rspice_design::drc::DrcResult;
use std::fs;

/// Two bins of one NMOS family, far enough apart in threshold that the
/// inverter's output tells them apart.
const FAMILY: &str = "\
.model nch.1 nmos level=1 vto=0.3 kp=200u lmin=0.1u lmax=1u wmin=0.1u wmax=100u
.model nch.2 nmos level=1 vto=1.2 kp=60u lmin=1u lmax=10u wmin=0.1u wmax=100u
";

/// The CMOS inverter example with its pull-down bound to the family `nch`
/// from a library file holding [`FAMILY`], at `length`.
fn inverter_bound_to_the_family(label: &str, length: &str) -> (RunTestHost, std::path::PathBuf) {
    inverter_naming_the_family(label, length, true)
}

/// [`inverter_bound_to_the_family`], the pull-down naming the file it binds
/// `nch` from when `names_file` holds, and otherwise naming `nch` alone, which
/// the lookup finds among the project's model files.
fn inverter_naming_the_family(
    label: &str,
    length: &str,
    names_file: bool,
) -> (RunTestHost, std::path::PathBuf) {
    let directory = std::env::temp_dir().join(format!(
        "rspice-binned-family-{label}-{}",
        std::process::id()
    ));
    fs::create_dir_all(&directory).expect("fixture directory");
    let path = directory.join("kit.lib");
    fs::write(&path, FAMILY).expect("write the family");

    let mut state = RunTestHost::default();
    for dimension in &mut state.model.sim_setup.run_set.dimensions {
        if dimension.kind()
            == rspice_simulation_contract::run_set::RunSetDimensionKind::ModelSection
        {
            dimension.enabled = false;
        }
    }
    rspice_app_state::workbench::examples::load_example(
        "CMOS Inverter",
        &mut state.model.schematic,
    );
    // Every test reads every model file of the project.
    let library = state
        .model
        .model_library_manager
        .load_library_file(&path, None)
        .expect("load the kit");
    let pull_down = state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.kind == ComponentType::Nmos)
        .expect("the inverter's NMOS");
    pull_down.value = "nch".to_owned();
    pull_down.params = if names_file {
        format!("w=1u l={length} model_library={library}")
    } else {
        format!("w=1u l={length}")
    };
    let mut drc = DrcResult::new();
    drc.completed = true;
    state.model.design_checks.drc_results = Some(drc);
    state.model.design_checks.drc_checked_version = state.model.schematic.topology_version();
    (state, directory)
}

/// The executable deck the run set dispatches.
fn prepared_deck(state: &RunTestHost) -> String {
    SimulationController::build_prepared_snapshot(state, SimulationRunIntent::SimulateRunSet)
        .expect("the bound family prepares")
        .executable_netlist()
        .to_owned()
}

/// Whether a deck line is the pull-down's card: the one MOSFET naming `nch`.
fn is_pull_down(line: &str) -> bool {
    let mut tokens = line.split_whitespace();
    tokens
        .next()
        .is_some_and(|name| name.to_ascii_uppercase().starts_with('M'))
        && tokens.any(|token| token == "nch")
}

/// The deck with the pull-down's model replaced by `model`.
fn naming(deck: &str, model: &str) -> String {
    deck.lines()
        .map(|line| {
            if is_pull_down(line) {
                line.replace(" nch ", &format!(" {model} "))
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The bin the engine runs the pull-down as over `deck`.
fn pull_down_bin(deck: &str) -> String {
    let netlist = rspice_core::Netlist::parse(deck).expect("the deck parses");
    rspice_core::engine::Engine::new(rspice_core::SimulationConfig::default())
        .inspect_model_bins(&netlist)
        .expect("every instance resolves")
        .instances
        .into_iter()
        .find(|instance| instance.requested_model.eq_ignore_ascii_case("nch"))
        .expect("the pull-down's bin decision")
        .selected_model
        .to_ascii_lowercase()
}

fn output(deck: &str) -> Vec<f64> {
    let netlist = rspice_core::Netlist::parse(deck).expect("the deck parses");
    rspice_core::engine::Engine::new(rspice_core::SimulationConfig::default())
        .run_tran(&netlist, 20e-9, 0.1e-9)
        .expect("the transient runs")
        .try_voltage_waveform_named("out")
        .expect("the output node")
        .to_vec()
}

/// The deck names the family, carries every bin, and the transient runs the
/// bin whose window holds the instance's length: bit for bit what naming that
/// bin would run, and not what the other bin runs.
#[test]
fn a_family_bound_by_name_runs_the_bin_its_length_selects() {
    let (state, directory) = inverter_bound_to_the_family("selects", "2u");
    let deck = prepared_deck(&state);
    assert_eq!(
        deck.lines().filter(|line| is_pull_down(line)).count(),
        1,
        "{deck}"
    );
    assert!(deck.contains(".model nch.1"), "{deck}");
    assert!(deck.contains(".model nch.2"), "{deck}");

    let netlist = rspice_core::Netlist::parse(&deck).expect("the deck parses");
    let inspection = rspice_core::engine::Engine::new(rspice_core::SimulationConfig::default())
        .inspect_model_bins(&netlist)
        .expect("every instance resolves");
    let decision = inspection
        .instances
        .iter()
        .find(|instance| instance.requested_model.eq_ignore_ascii_case("nch"))
        .expect("the pull-down's bin decision");
    assert!(
        decision.selected_model.eq_ignore_ascii_case("nch.2"),
        "{decision:?}"
    );

    let run = output(&deck);
    assert_eq!(run, output(&naming(&deck, "nch.2")));
    assert_ne!(run, output(&naming(&deck, "nch.1")));
    fs::remove_dir_all(directory).expect("remove the fixture");
}

/// A length no bin holds is refused when the run is prepared, by the engine's
/// own bin resolution, which names the instance and the family: the binding
/// is sound, and the instance's size is what has to change.
#[test]
fn a_length_no_bin_holds_is_refused_when_the_run_is_prepared() {
    let (state, directory) = inverter_bound_to_the_family("uncovered", "25u");
    let Err(refusal) =
        SimulationController::build_prepared_snapshot(&state, SimulationRunIntent::SimulateRunSet)
    else {
        panic!("no bin holds L = 25um, and the run prepared");
    };
    assert_eq!(refusal.stage(), PreparationStage::ModelBindings);
    let message = refusal.message().to_ascii_lowercase();
    assert!(
        message.contains("mosfet 'mn' geometry is uncovered by model family 'nch'"),
        "{refusal}"
    );
    fs::remove_dir_all(directory).expect("remove the fixture");
}

/// The bin the model browser names for a size, read off the library's cards,
/// is the bin the run runs at that size, on the edge two bins share too.
#[test]
fn the_librarys_bin_for_a_size_is_the_one_the_run_runs() {
    for (length, metres) in [("0.5u", 0.5e-6), ("1u", 1e-6), ("2u", 2e-6)] {
        let (state, directory) =
            inverter_naming_the_family(&format!("edge-{length}"), length, false);
        let library = state
            .model
            .model_library_manager
            .get_library("kit")
            .expect("the kit is read");
        let named = library
            .bin_family("nch")
            .expect("the kit's family")
            .selected(Some(metres), Some(1e-6))
            .expect("a bin holds the size")
            .name
            .to_ascii_lowercase();
        assert_eq!(pull_down_bin(&prepared_deck(&state)), named, "L = {length}");
        fs::remove_dir_all(directory).expect("remove the fixture");
    }
}

/// A family a project model file holds reaches a part that names no file
/// through the lookup. The inspected design deck and File ▸ Export ▸ Netlist
/// carry the bins the run reads, so the bin the engine picks over each is the
/// run's.
#[test]
fn the_inspected_and_exported_decks_carry_the_bins_the_run_reads() {
    let (state, directory) = inverter_naming_the_family("lookup", "2u", false);
    let run = prepared_deck(&state);
    let inspected = SimulationController::prepare_design_netlist_for_inspection(&state.model)
        .expect("the design deck builds");
    let exported = SimulationController::prepare_design_netlist_for_export(&state.model)
        .expect("the design deck exports")
        .netlist;
    for (route, deck) in [
        ("run", run.as_str()),
        ("inspection", inspected.as_str()),
        ("export", exported.as_str()),
    ] {
        assert!(deck.contains(".model nch.1"), "{route}: {deck}");
        assert!(deck.contains(".model nch.2"), "{route}: {deck}");
        assert_eq!(pull_down_bin(deck), "nch.2", "{route}");
    }
    fs::remove_dir_all(directory).expect("remove the fixture");
}

/// The design's bins, read back to the inverter's sheet: the pull-down runs
/// the bin its length selects, with that bin's window, the pull-up's model
/// is not binned, and a length no bin holds is a gap naming the bin nearest
/// to it.
#[test]
fn the_design_bins_name_the_bin_each_drawn_transistor_runs() {
    use crate::workbench::model_bins::{DesignBins, InstanceBin};
    use rspice_vocabulary::hierarchy_path::InstancePath;

    let bins_of = |length: &str| {
        let (state, directory) =
            inverter_naming_the_family(&format!("design-{length}"), length, false);
        let bins = DesignBins::of(&state.model).expect("the design's bins are inspected");
        let sheet = state.model.workspace.content.active_schematic_reference();
        let component = |kind: ComponentType| {
            state
                .model
                .schematic
                .document()
                .components
                .iter()
                .find(|component| component.kind == kind)
                .expect("the inverter draws it")
                .clone()
        };
        let at_root = InstancePath::root();
        let found = |kind| {
            bins.component(&state.model, &sheet, Some(&at_root), &component(kind))
                .into_iter()
                .map(|(path, bin)| (path.clone(), bin.clone()))
                .collect::<Vec<_>>()
        };
        let found = (found(ComponentType::Nmos), found(ComponentType::Pmos));
        fs::remove_dir_all(directory).expect("remove the fixture");
        found
    };

    let (pull_down, pull_up) = bins_of("2u");
    assert!(pull_up.is_empty(), "{pull_up:?}");
    let [(path, InstanceBin::Runs(card))] = pull_down.as_slice() else {
        panic!("the pull-down runs one bin: {pull_down:?}");
    };
    assert!(path.is_root());
    assert_eq!(card.model, "nch.2", "the card as the file spells it");
    assert_eq!(card.geometry.length.min, Some(1e-6));
    assert_eq!(card.geometry.length.max, Some(10e-6));

    let (pull_down, _) = bins_of("25u");
    let [(_, InstanceBin::Outside(gap))] = pull_down.as_slice() else {
        panic!("the pull-down is outside every bin: {pull_down:?}");
    };
    assert_eq!(
        (gap.family.as_str(), gap.nearest.model.as_str()),
        ("nch", "nch.2")
    );
    assert_eq!(gap.length, Some(25e-6));
}
