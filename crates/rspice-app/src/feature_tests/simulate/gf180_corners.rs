//! Corners on the GF180MCU kit, from a new project: the kit's top file
//! added on the test's Models page, which chooses its `typical` section;
//! corners added from its sections on Corners & sweeps; one run of them,
//! which Verify lays out a point for each corner; then `statistical` chosen
//! in `typical`'s place on the Models card, and a Monte Carlo run whose
//! trials draw the kit's own spreads.

use std::path::{Path, PathBuf};

use egui::accesskit::Role;
use rspice_app_design::workbench::app::dialogs::subcircuit_symbol::PLACE;
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_runs::simulation::controller::SimulationController;
use rspice_app_state::state::{Component, ComponentType};
use rspice_simulation_contract::run_set::RunMode;

use crate::feature_tests::engineer::Engineer;

/// The folder the kit is vendored in, unmodified.
fn kit_folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root")
        .join("tests")
        .join("gf180mcu")
        .join("models")
}

/// The CMOS inverter example on the kit's 3.3 V transistors, its input held
/// at 1.4 V, where its output leans on every transistor parameter, with a
/// transient and the output measured at its end.
fn inverter_on_the_kit(engineer: &mut Engineer) {
    let state = &mut engineer.replay.app.state;
    rspice_app_state::workbench::examples::load_example(
        "CMOS Inverter",
        &mut state.model.schematic,
    );
    for component in &mut state.model.schematic.document_mut_for_test().components {
        match component.kind {
            ComponentType::Nmos => {
                component.value = "nmos_3p3".to_owned();
                component.params = "w=1u l=0.28u".to_owned();
            }
            ComponentType::Pmos => {
                component.value = "pmos_3p3".to_owned();
                component.params = "w=2u l=0.28u".to_owned();
            }
            ComponentType::VoltageSourcePulse => {
                component.value = "1.4".to_owned();
                component.params = "v2=1.4 td=0 tr=1n tf=1n pw=5n per=10n".to_owned();
            }
            _ => {}
        }
    }
    state.sync_active_schematic_to_workspace();
    engineer.transient("0.1n", "2n");
    engineer.plan_measurement("vout", ".meas tran vout find v(out) at=2n");
}

/// The rows of the Models card, as a reader hears them.
fn card_rows(engineer: &mut Engineer) -> Vec<String> {
    engineer
        .step(Vec::new())
        .iter()
        .filter(|control| control.role == Role::Row)
        .map(|control| control.label.clone())
        .collect()
}

/// The measured output at each point of the last run, by the point's label.
fn vout_by_point(engineer: &Engineer) -> Vec<(String, Option<f64>)> {
    let sheet = engineer
        .replay
        .app
        .state
        .model
        .simulation
        .verification_sheet()
        .expect("the run is judged");
    let row = sheet
        .rows
        .iter()
        .find(|row| row.measurement.eq_ignore_ascii_case("vout"))
        .expect("the sheet has the measured output");
    sheet
        .points
        .iter()
        .zip(&row.cells)
        .map(|(point, cell)| (point.label.clone(), cell.value))
        .collect()
}

/// The output each Monte Carlo trial of the last run measured.
fn vout_trials(engineer: &Engineer) -> Vec<f64> {
    let sheet = engineer
        .replay
        .app
        .state
        .model
        .simulation
        .verification_sheet()
        .expect("the run is judged");
    let row = sheet
        .rows
        .iter()
        .find(|row| row.measurement.eq_ignore_ascii_case("vout"))
        .expect("the sheet has the measured output");
    row.statistics
        .as_ref()
        .expect("the trials answered the measurement")
        .trials
        .iter()
        .filter_map(|trial| trial.value)
        .collect()
}

#[test]
fn the_gf180_kit_runs_a_corner_for_each_section_added_and_draws_its_own_spreads() {
    let folder = kit_folder();
    let mut e = Engineer::new_project("gf180-corners");
    let added = e
        .add_model_files(&[
            folder.join("sm141064.ngspice"),
            folder.join("design.ngspice"),
        ])
        .expect("the kit is added");
    assert_eq!(added, ["sm141064", "design"]);
    // Adding the top file chose its typical section for the test.
    let rows = card_rows(&mut e);
    assert!(
        rows.iter()
            .any(|row| row.contains("sm141064.ngspice") && row.contains("Section: typical")),
        "the kit reads typical: {rows:?}"
    );
    inverter_on_the_kit(&mut e);

    // Corners from the kit's sections: ff and ss, each a corner of its own
    // name that reads it, beside the nominal point the row steps.
    e.setup_page("Corners & sweeps");
    for section in ["ff", "ss"] {
        e.press("Add corners from sections", Role::Button);
        e.press("sm141064", Role::Button);
        e.press(section, Role::Button);
    }
    let run_set = &e.replay.app.state.model.sim_setup.run_set;
    let corners = run_set
        .corners
        .iter()
        .map(|corner| corner.name.clone())
        .collect::<Vec<_>>();
    assert_eq!(corners, ["ff", "ss"]);
    let row = run_set
        .dimensions
        .iter()
        .find(|dimension| dimension.target.model_file() == Some("sm141064"))
        .expect("the file has a row");
    for corner in &run_set.corners {
        assert_eq!(
            corner
                .value_for(&row.id)
                .map(|value| value.sections.clone()),
            Some(vec![corner.name.clone()]),
            "corner {} reads its own section",
            corner.name
        );
    }

    e.run();
    let points = vout_by_point(&e);
    let named = points
        .iter()
        .map(|(label, _)| label.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        points.len(),
        3,
        "a point for each corner and the nominal: {named:?}"
    );
    for corner in ["ff", "ss"] {
        assert!(
            named.iter().any(|label| label.contains(corner)),
            "Verify names corner {corner}: {named:?}"
        );
    }
    let values = points
        .iter()
        .map(|(label, value)| value.unwrap_or_else(|| panic!("{label} measured nothing")))
        .collect::<Vec<_>>();
    assert!(
        values
            .windows(2)
            .all(|pair| (pair[0] - pair[1]).abs() > 1e-6),
        "each corner reads its own transistors: {points:?}"
    );

    // Monte Carlo over the kit's statistical section, which defines the same
    // transistors as typical with the kit's spreads, so it is chosen in
    // typical's place: the trials draw the spreads the kit declares.
    e.replay.app.state.model.sim_setup.run_set.corners.clear();
    e.replay
        .app
        .state
        .model
        .sim_setup
        .run_set
        .dimensions
        .retain(|dimension| dimension.target.model_file().is_none());
    e.setup_page("Models");
    e.press("Edit Section: typical", Role::Button);
    e.press("statistical", Role::CheckBox);
    e.press("typical", Role::CheckBox);
    e.escape();
    let choices = &e.replay.app.state.model.sim_setup.model_file_choices;
    let kit = choices
        .iter()
        .find(|choice| choice.file == "sm141064")
        .expect("the test chooses sections of the kit");
    assert_eq!(kit.sections, ["statistical"]);
    let run_set = &mut e.replay.app.state.model.sim_setup.run_set;
    run_set.mode = RunMode::MonteCarlo;
    run_set.monte_carlo.trials = 4;
    e.run();
    let drawn = vout_trials(&e);
    assert_eq!(drawn.len(), 4, "every trial measured: {drawn:?}");
    let least = drawn.iter().copied().fold(f64::INFINITY, f64::min);
    let most = drawn.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    assert!(
        most - least > 1e-4,
        "the trials draw the kit's spreads: {drawn:?}"
    );
}

/// The kit's own transistors, made parts with Symbol for subcircuit from a
/// drawing and placed where the inverter's built-in transistors stood: each
/// is drawn as the four-terminal MOSFET, so its pins land on the same
/// wires.
fn kit_transistors_in_the_inverter(engineer: &mut Engineer) {
    let mut bindings = Vec::new();
    for subcircuit in ["nmos_3p3", "pmos_3p3"] {
        engineer.replay.app.state.models.selected_model = Some(subcircuit.to_owned());
        engineer
            .replay
            .app
            .execute_command_key(DesignCommand::SymbolForSubcircuit.key());
        engineer.step(Vec::new());
        engineer.press(PLACE, Role::Button);
        let state = &mut engineer.replay.app.state;
        assert!(
            !state.design.subcircuit_symbol.open,
            "{subcircuit} is made a part: {:?}",
            state.design.subcircuit_symbol.validation_error
        );
        let binding = state
            .model
            .schematic
            .session
            .editor
            .pending_library_cell
            .as_ref()
            .unwrap_or_else(|| panic!("{subcircuit} is on the cursor"))
            .binding
            .clone();
        state.model.schematic.cancel_tool();
        bindings.push(binding);
    }
    let [n_binding, p_binding] = <[_; 2]>::try_from(bindings).expect("two parts");
    let state = &mut engineer.replay.app.state;
    for component in &mut state.model.schematic.document_mut_for_test().components {
        let (binding, name, size) = match component.kind {
            ComponentType::Nmos => (&n_binding, "XN", "w=1u l=0.28u"),
            ComponentType::Pmos => (&p_binding, "XP", "w=2u l=0.28u"),
            ComponentType::VoltageSourcePulse => {
                component.value = "1.4".to_owned();
                component.params = "v2=1.4 td=0 tr=1n tf=1n pw=5n per=10n".to_owned();
                continue;
            }
            _ => continue,
        };
        let placed = Component::new(component.id, ComponentType::CellInstance, component.pos)
            .with_mirror_v(component.mirror_v)
            .with_library_cell(binding.clone())
            .with_name_value(name, &binding.cell);
        *component = placed;
        component.params = size.to_owned();
    }
    state.sync_active_schematic_to_workspace();
}

/// GF180's transistors as the kit defines them, `.subckt nmos_3p3 d g s b`
/// around its own binned cards, made parts with Symbol for subcircuit and
/// run as an inverter over the kit's corners: each corner gives the output
/// ngspice 46 gives on the same `X` lines, held at 1.4 V in, with the kit's
/// statistical switches off.
#[test]
fn the_kits_own_transistors_made_parts_run_over_its_corners_as_ngspice_does() {
    let folder = kit_folder();
    let mut e = Engineer::new_project("gf180-kit-transistors");
    e.add_model_files(&[folder.join("sm141064.ngspice")])
        .expect("the kit is added");
    for (name, value) in [
        ("sw_stat_global", "0"),
        ("sw_stat_mismatch", "0"),
        ("mc_skew", "3"),
        ("res_mc_skew", "3"),
        ("cap_mc_skew", "3"),
        ("fnoicor", "0"),
    ] {
        e.variable(name, value);
    }
    e.top_sheet();
    {
        let state = &mut e.replay.app.state;
        rspice_app_state::workbench::examples::load_example(
            "CMOS Inverter",
            &mut state.model.schematic,
        );
    }
    kit_transistors_in_the_inverter(&mut e);
    e.transient("0.1n", "2n");
    e.plan_measurement("vout", ".meas tran vout find v(out) at=2n");
    e.setup_page("Corners & sweeps");
    for section in ["ff", "ss"] {
        e.press("Add corners from sections", Role::Button);
        e.press("sm141064", Role::Button);
        e.press(section, Role::Button);
    }

    e.run();
    assert_each_corner_gives_ngspices_output(&e);
}

/// Each point of the last run gave the output ngspice 46 gives on the kit's
/// `X` lines, the inverter held at 1.4 V in with the kit's statistical
/// switches off, RELTOL 1e-6: typical 2.704524 V, ff 2.625765 V, ss
/// 2.787386 V. The BSIM4 cards themselves differ by tens of microvolts
/// here, M lines and X lines alike.
fn assert_each_corner_gives_ngspices_output(e: &Engineer) {
    let points = vout_by_point(e);
    let expected = [("ff", 2.625765), ("ss", 2.787386)];
    for (label, value) in &points {
        let value = value.unwrap_or_else(|| panic!("{label} measured nothing"));
        let reference = expected
            .iter()
            .find(|(corner, _)| label.contains(corner))
            .map_or(2.704524, |(_, reference)| *reference);
        assert!(
            (value - reference).abs() < 2e-4,
            "{label}: {value} V against ngspice's {reference} V; every point {points:?}"
        );
    }
    assert_eq!(points.len(), 3, "a point for each corner and the nominal");
}

/// GF180's transistors named on the built-in NMOS and PMOS: the model each
/// names is the kit's subcircuit, so each is written as the `X` line the
/// kit's documentation writes, drain, gate, source and bulk on the
/// subcircuit's pins, and the inverter gives ngspice's output over the
/// kit's corners, as the parts made from those subcircuits do.
#[test]
fn built_in_transistors_naming_the_kits_subcircuits_run_over_its_corners_as_ngspice_does() {
    let folder = kit_folder();
    let mut e = Engineer::new_project("gf180-built-in-transistors");
    e.add_model_files(&[folder.join("sm141064.ngspice")])
        .expect("the kit is added");
    for (name, value) in [
        ("sw_stat_global", "0"),
        ("sw_stat_mismatch", "0"),
        ("mc_skew", "3"),
        ("res_mc_skew", "3"),
        ("cap_mc_skew", "3"),
        ("fnoicor", "0"),
    ] {
        e.variable(name, value);
    }
    e.top_sheet();
    inverter_on_the_kit(&mut e);
    let deck =
        SimulationController::prepare_design_netlist_for_inspection(&e.replay.app.state.model)
            .expect("the design netlists");
    // The supply's net is `net3`.
    let transistors = deck
        .lines()
        .filter(|line| {
            ["MP ", "MN ", "XMP ", "XMN "]
                .iter()
                .any(|name| line.starts_with(name))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        transistors,
        [
            "XMP out in net3 net3 pmos_3p3 l=0.28u w=2u",
            "XMN out in 0 0 nmos_3p3 l=0.28u w=1u",
        ],
        "each transistor is an instance of the kit's subcircuit"
    );
    e.setup_page("Corners & sweeps");
    for section in ["ff", "ss"] {
        e.press("Add corners from sections", Role::Button);
        e.press("sm141064", Role::Button);
        e.press(section, Role::Button);
    }

    e.run();
    assert_each_corner_gives_ngspices_output(&e);
}
