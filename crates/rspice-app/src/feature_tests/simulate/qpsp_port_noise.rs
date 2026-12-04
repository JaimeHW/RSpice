//! Port noise and the mixed-mode matrix of a quasi-periodic S-parameter
//! analysis, through the whole application: the analysis added from the
//! catalogue, its switches pressed on its form, Run, and the noise figure
//! read off the S-parameter sheet.

use egui::accesskit::Role;
use rspice_app_results::workbench::documents::result_document::ResultViewer;
use rspice_app_simulate::workbench::surfaces::simulate::lifecycle::insert_analysis_instance;
use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};
use rspice_app_workbench::workbench::state::Workspace;
use rspice_results::analysis_type::AnalysisType;
use rspice_simulation_contract::quasi_periodic_draft::QpssDraft;

use crate::feature_tests::engineer::Engineer;

/// `10·log10(2)`: a 50 Ω resistor in each line of a balanced pair between
/// 50 Ω ports, at the reference temperature, read differentially.
const THREE_DECIBELS: f64 = 3.010_299_956_639_812;

/// Four RF ports, `p1` and `p2` one balanced pair and `p3` and `p4` the
/// other, a 50 Ω resistor in each line between them, and a sine at each
/// QPSS tone into a load of its own.
fn balanced_pair(e: &mut Engineer) {
    e.top_sheet();
    for (index, net) in ["p1", "p2", "p3", "p4"].into_iter().enumerate() {
        let number = (index + 1).to_string();
        let pins = e.place(
            "rf port",
            "RF Port",
            (100 + 120 * index as i32, 100),
            &[("Port number", number.as_str())],
        );
        e.connect(&pins, &[net, "0"]);
    }
    for (instance, at, nets) in [
        ("r1", (100, 250), ["p1", "p3"]),
        ("r2", (250, 250), ["p2", "p4"]),
    ] {
        let pins = e.place(
            "resistor",
            "Resistor",
            at,
            &[("Name", instance), ("Resistance, \u{3a9}", "50")],
        );
        e.connect(&pins, &nets);
    }
    for (instance, at, frequency, net, load, load_at) in [
        ("v1", (600, 100), "1Meg", "t1", "r3", (600, 250)),
        (
            "v2",
            (750, 100),
            "1.4142135623730951Meg",
            "t2",
            "r4",
            (750, 250),
        ),
    ] {
        let pins = e.place(
            "sine",
            "Sinusoidal Voltage Source",
            at,
            &[
                ("Name", instance),
                ("DC offset (VO), V", "0"),
                ("Amplitude (VA), V", "1"),
                ("Frequency (FREQ), Hz", frequency),
            ],
        );
        e.connect(&pins, &[net, "0"]);
        let pins = e.place(
            "resistor",
            "Resistor",
            load_at,
            &[("Name", load), ("Resistance, \u{3a9}", "1k")],
        );
        e.connect(&pins, &[net, "0"]);
    }
}

/// The plan's QPSP as its form left it.
fn planned(
    e: &Engineer,
) -> rspice_simulation_contract::quasi_periodic_draft::QuasiPeriodicSParameterDraft {
    let plan = e
        .replay
        .app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the plan resolves");
    plan.instances()
        .iter()
        .find_map(|instance| match instance.draft() {
            AnalysisDraft::Qpsp(setup) => Some(setup.clone()),
            _ => None,
        })
        .expect("the plan holds the QPSP")
}

/// A QPSP added from the catalogue, with the QPSS it reads, and its
/// mixed-mode matrix and noise parameters turned on from its form: Run
/// reads the balanced pair's 3 dB differential noise figure off the
/// S-parameter sheet, and the sheet keeps the differential coefficients.
#[test]
fn a_qpsps_noise_figure_is_read_off_the_sheet_with_its_mixed_mode_matrix() {
    let mut engineer = Engineer::new_project("qpsp noise");
    let e = &mut engineer;
    balanced_pair(e);

    // The catalogue adds the QPSP after a QPSS of its own; the tones and the
    // offset are the circuit's, the rest is the form's.
    let id = insert_analysis_instance(
        &mut crate::workbench::features::cx(&mut e.replay.app),
        AnalysisKind::Qpsp,
    )
    .expect("the catalogue adds the QPSP");
    e.replay.app.after_contribution();
    let plan = e
        .replay
        .app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a new project owns a stable plan");
    for instance in plan
        .instances()
        .iter()
        .filter(|instance| instance.id() != id && instance.kind() != AnalysisKind::Qpss)
        .map(|instance| instance.id())
        .collect::<Vec<_>>()
    {
        plan.set_enabled(instance, false)
            .expect("an analysis disables");
    }
    let carrier = plan
        .instances()
        .iter()
        .find(|instance| instance.kind() == AnalysisKind::Qpss)
        .map(|instance| instance.id())
        .expect("the QPSP reads a QPSS");
    plan.edit(carrier, |draft| {
        *draft = AnalysisDraft::Qpss(QpssDraft {
            tones: "1Meg, 1.4142135623730951Meg".into(),
            harmonics: "1, 1".into(),
            ..QpssDraft::default()
        });
    })
    .expect("the QPSS takes its tones");
    plan.edit(id, |draft| {
        if let AnalysisDraft::Qpsp(setup) = draft {
            setup.explicit_offsets = "10k".into();
        }
    })
    .expect("the QPSP takes its offset");

    e.setup_page("Analyses");
    e.press("Mixed-mode matrix", Role::CheckBox);
    e.press("Noise correlations", Role::CheckBox);
    e.press("Noise parameters", Role::CheckBox);
    // The differential mode of each pair: the first and third mixed ports.
    e.field("Noise output port", "3");
    e.field("Reference temperature (K)", "300.15");
    e.field("Unused-channel temperature (K)", "300.15");
    let setup = planned(e);
    assert!(setup.mixed_mode && setup.noise_parameters && setup.noise.report_parameters);
    assert_eq!(
        (
            setup.noise.input_port.as_str(),
            setup.noise.output_port.as_str()
        ),
        ("1", "3")
    );

    let run = e.run();
    let qpsp = run
        .analyses
        .iter()
        .position(|analysis| analysis.analysis_type == AnalysisType::Qpsp)
        .expect("the run keeps the QPSP");
    let names = run.analyses[qpsp]
        .waveforms
        .iter()
        .filter_map(|wave| {
            wave.complex
                .as_ref()
                .map(|complex| complex.source_name.clone())
        })
        .collect::<Vec<_>>();
    assert!(
        names.iter().any(|name| name == "Sdd21") && names.iter().any(|name| name == "Cwdd1_2"),
        "the run keeps the mixed-mode matrix and its noise waves: {names:?}"
    );

    // The S-parameter sheet over the QPSP, and the noise figure measured off
    // it.
    let app = &mut e.replay.app;
    app.state.workbench.activate(Workspace::Results);
    assert!(app.state.model.simulation.select_analysis(qpsp));
    app.state.results.results.session.viewer = ResultViewer::SParameters;
    let painted = e.painted();
    assert!(
        painted.contains("PN_NF"),
        "the sheet lists the noise figure: {painted}"
    );
    let figure = e.measure("max(PN_NF)");
    assert!(
        (figure - THREE_DECIBELS).abs() < 1e-6,
        "the sheet reads {figure} dB, not 10·log10(2)"
    );
}
