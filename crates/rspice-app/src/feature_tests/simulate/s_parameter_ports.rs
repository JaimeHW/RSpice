//! An S-parameter analysis run through the whole application, from the ports
//! the schematic places and from the ports its form names: the analysis added
//! from the catalogue, Run, and the scattering matrix the run keeps.

use egui::accesskit::Role;
use rspice_app_simulate::workbench::surfaces::simulate::lifecycle::insert_analysis_instance;
use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};
use rspice_results::analysis_type::AnalysisType;
use rspice_simulation_contract::sp_draft::SpDialogState;

use crate::feature_tests::engineer::Engineer;

/// A matched 50 Ω T-pad between `in` and `out`: 25 Ω in each arm and 37.5 Ω
/// to ground. Between 50 Ω ports it reflects nothing and passes a third of
/// the incident wave, at every frequency.
fn t_pad(e: &mut Engineer) {
    for (instance, at, resistance, nets) in [
        ("r1", (100, 250), "25", ["in", "mid"]),
        ("r2", (250, 250), "25", ["mid", "out"]),
        ("r3", (400, 250), "37.5", ["mid", "0"]),
    ] {
        let pins = e.place(
            "resistor",
            "Resistor",
            at,
            &[("Name", instance), ("Resistance, \u{3a9}", resistance)],
        );
        e.connect(&pins, &nets);
    }
}

/// An RF port on each side of the pad, numbered 1 and 2.
fn ports_on_the_pad(e: &mut Engineer) {
    for (index, net) in ["in", "out"].into_iter().enumerate() {
        let number = (index + 1).to_string();
        let pins = e.place(
            "rf port",
            "RF Port",
            (100 + 150 * index as i32, 100),
            &[("Port number", number.as_str())],
        );
        e.connect(&pins, &[net, "0"]);
    }
}

/// The plan's S-parameter analysis as its form left it.
fn planned(e: &Engineer) -> SpDialogState {
    e.replay
        .app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the plan resolves")
        .instances()
        .iter()
        .find_map(|instance| match instance.draft() {
            AnalysisDraft::SParameter(setup) => Some(setup.clone()),
            _ => None,
        })
        .expect("the plan holds the S-parameter analysis")
}

/// An S-parameter analysis added from the catalogue as the plan's only
/// enabled analysis, its form open on the Analyses page. It exports no
/// Touchstone file until the reader asks for one.
fn s_parameter_analysis(e: &mut Engineer) {
    let id = insert_analysis_instance(
        &mut crate::workbench::features::cx(&mut e.replay.app),
        AnalysisKind::SParameter,
    )
    .expect("the catalogue adds the S-parameter analysis");
    e.replay.app.after_contribution();
    let plan = e
        .replay
        .app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a new project owns a stable plan");
    for other in plan
        .instances()
        .iter()
        .filter(|instance| instance.id() != id)
        .map(|instance| instance.id())
        .collect::<Vec<_>>()
    {
        plan.set_enabled(other, false)
            .expect("an analysis disables");
    }
    e.setup_page("Analyses");
    assert!(!planned(e).touchstone_export);
}

/// Every coefficient of the two-port matrix the run kept, as magnitudes at
/// the first frequency, in the order S11, S12, S21, S22.
fn kept_matrix(run: &rspice_app_state::state::SimulationRun) -> [f64; 4] {
    let analysis = run
        .analyses
        .iter()
        .find(|analysis| analysis.analysis_type == AnalysisType::SParameter)
        .expect("the run keeps the S-parameter analysis");
    let names = analysis
        .waveforms
        .iter()
        .map(|wave| wave.name.clone())
        .collect::<Vec<_>>();
    ["S11", "S12", "S21", "S22"].map(|name| {
        let wave = analysis
            .waveforms
            .iter()
            .find(|wave| {
                wave.complex
                    .as_ref()
                    .is_some_and(|complex| complex.source_name == name)
            })
            .unwrap_or_else(|| panic!("the run keeps {name}: {names:?}"));
        let complex = wave.complex.as_ref().expect("a complex coefficient");
        let real = complex.real.sample(0).expect("a first sample");
        let imag = complex.imag.sample(0).expect("a first sample");
        real.hypot(imag)
    })
}

/// The pad's matrix: no reflection at either port, a third passed each way.
fn assert_the_pads_matrix(matrix: [f64; 4]) {
    let [s11, s12, s21, s22] = matrix;
    for (name, value, expected) in [
        ("S11", s11, 0.0),
        ("S12", s12, 1.0 / 3.0),
        ("S21", s21, 1.0 / 3.0),
        ("S22", s22, 0.0),
    ] {
        assert!(
            (value - expected).abs() < 1e-9,
            "|{name}| is {value}, not {expected}"
        );
    }
}

/// Two RF ports placed on the sheet are the ports the run measures. The
/// form lists them, read-only, by number and impedance, and Run solves the
/// whole matrix through them rather than refusing ports stated twice.
#[test]
fn an_s_parameter_run_measures_the_ports_the_schematic_places() {
    let mut engineer = Engineer::new_project("placed ports");
    let e = &mut engineer;
    e.top_sheet();
    t_pad(e);
    ports_on_the_pad(e);
    s_parameter_analysis(e);

    let painted = e.painted();
    for row in ["Port 1", "Port 2", "Z0 50"] {
        assert!(painted.contains(row), "the form lists {row}: {painted}");
    }

    let run = e.run();
    assert_the_pads_matrix(kept_matrix(&run));
}

/// A run that exports Touchstone files writes them to a folder of its own
/// beside the project, under the project's name.
#[test]
fn a_touchstone_export_lands_beside_the_project_in_its_runs_folder() {
    let folder =
        std::env::temp_dir().join(format!("rspice-touchstone-export-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).expect("the project's folder");
    let mut engineer = Engineer::new_project("exported ports");
    let e = &mut engineer;
    e.top_sheet();
    t_pad(e);
    ports_on_the_pad(e);
    s_parameter_analysis(e);
    e.press("Touchstone export", Role::CheckBox);
    assert!(planned(e).touchstone_export, "the form asks for the export");
    let state = &mut e.replay.app.state;
    assert!(
        state.save_project_to_path(&folder.join("pad.rspiceproj")),
        "{:?}",
        state.prompt_text()
    );

    let run = e.run();
    let name = format!("pad_run{:04}", run.id);
    let file = folder.join(&name).join(format!("{name}_sp01.s2p"));
    let text = std::fs::read_to_string(&file)
        .unwrap_or_else(|error| panic!("{}: {error}", file.display()));
    assert!(text.contains("[Version] 2.0"), "{text}");
    let _ = std::fs::remove_dir_all(folder);
}

/// A sheet that places no RF port is measured at the ports the form names:
/// its two default ports, at `in` and `out`.
#[test]
fn an_s_parameter_run_without_placed_ports_measures_the_ports_its_form_names() {
    let mut engineer = Engineer::new_project("form ports");
    let e = &mut engineer;
    e.top_sheet();
    t_pad(e);
    s_parameter_analysis(e);
    let nodes = planned(e)
        .ports
        .iter()
        .map(|port| port.node_pos.to_ascii_lowercase())
        .collect::<Vec<_>>();
    assert_eq!(nodes, ["in", "out"], "the form names the pad's two sides");

    let run = e.run();
    assert_the_pads_matrix(kept_matrix(&run));
}
