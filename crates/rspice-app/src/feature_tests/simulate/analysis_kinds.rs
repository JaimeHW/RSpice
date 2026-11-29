//! What an analysis is: temperature and corners belong to the run set, not
//! to an analysis of their own, and a temperature axis on the run set runs
//! every analysis at each of its temperatures; transient noise is a block of
//! the transient.

use rspice_app_runs::simulation::controller::test_execution::{pvt, run_generated_batch};
use rspice_app_state::simulation::plan::AnalysisDraft;
use rspice_results::run::SimulationRunLifecycle;
use rspice_simulation_contract::drafts::TranSetup;

/// A stored plan that names a temperature sweep or a corner analysis does not
/// load: neither is an analysis a plan can hold.
#[test]
fn a_plan_cannot_hold_a_temperature_or_corner_analysis() {
    use rspice_app_state::simulation::plan::AnalysisKind;

    for stored in ["temp", "corner"] {
        assert!(
            serde_json::from_value::<AnalysisKind>(serde_json::json!(stored)).is_err(),
            "a plan still reads the analysis kind {stored:?}"
        );
    }
    for label in ["Temperature sweep", "Process corners"] {
        assert!(
            AnalysisKind::ALL.iter().all(|kind| kind.label() != label),
            "the catalogue still offers {label:?}"
        );
    }
}

/// The run set is where temperature is stepped: a transient on a plan whose
/// run set steps three temperatures (across two supplies) solves at every
/// one of the six points, each result attributed to its own temperature.
#[test]
fn a_temperature_axis_on_the_run_set_runs_every_point() {
    let state = pvt::run_set_divider(
        AnalysisDraft::Transient(TranSetup {
            stop: "100n".into(),
            step: "1n".into(),
            ..Default::default()
        }),
        &["-40", "27", "125"],
    );
    let run = run_generated_batch(state, SimulationRunLifecycle::Completed);

    let mut temperatures: Vec<f64> = run
        .analyses
        .iter()
        .filter_map(|analysis| {
            analysis
                .provenance
                .as_ref()
                .and_then(rspice_results::provenance::AnalysisResultProvenance::pvt_point)
                .map(rspice_results::provenance::AnalysisResultPvtPoint::temperature_celsius)
        })
        .collect();
    temperatures.sort_by(f64::total_cmp);
    assert_eq!(
        temperatures,
        [-40.0, -40.0, 27.0, 27.0, 125.0, 125.0],
        "every supply and temperature point ran once"
    );
}

/// Noise is a block of the transient, written on the transient's own card in
/// the engine's syntax, `.TRAN tstep tstop [tstart [tmax]] [UIC]
/// NOISEFMAX=f [NOISEFMIN=f] [NOISESEED=n] [NOISESCALE=x]`, where
/// `NOISEFMAX=` is what turns the noise on. A transient with the block off
/// writes none of it.
#[test]
fn a_transient_with_noise_on_writes_the_engines_noise_keywords() {
    use rspice_app_runs::simulation::controller::SimulationController;
    use rspice_simulation_contract::drafts::TranNoise;

    assert!(
        serde_json::from_value::<rspice_app_state::simulation::plan::AnalysisKind>(
            serde_json::json!("tnoise")
        )
        .is_err(),
        "transient noise is a block of the transient, not an analysis of its own"
    );
    let app = crate::workbench::RSpiceApp::test_instance();
    let directive = |draft: &TranSetup| {
        SimulationController::new()
            .analysis_draft_directive(&app.state.model, &AnalysisDraft::Transient(draft.clone()))
            .expect("the transient writes its card")
    };
    let mut draft = TranSetup {
        stop: "1u".into(),
        step: "1n".into(),
        start: "0".into(),
        max_step: "auto".into(),
        ..Default::default()
    };

    let quiet = directive(&draft);
    assert_eq!(quiet, ".tran 0.000000001 0.000001");
    let parsed = rspice_core::Netlist::parse(&format!("quiet\nR1 a 0 1k\n{quiet}\n.end\n"))
        .expect("the engine reads the card");
    assert!(parsed.options.transient_noise.is_none(), "{quiet}");

    draft.noise = TranNoise {
        enabled: true,
        fmax: "10G".into(),
        fmin: "1k".into(),
        seed: "7".into(),
        scale: "2".into(),
    };
    let noisy = directive(&draft);
    assert_eq!(
        noisy,
        ".tran 0.000000001 0.000001 NOISEFMAX=10000000000 NOISEFMIN=1000 NOISESEED=7 NOISESCALE=2"
    );
    let parsed = rspice_core::Netlist::parse(&format!("noisy\nR1 a 0 1k\n{noisy}\n.end\n"))
        .expect("the engine reads the card");
    let noise = parsed
        .options
        .transient_noise
        .expect("NOISEFMAX turns the noise on");
    assert_eq!(noise.fmax, 1.0e10);
    assert_eq!(noise.fmin, Some(1.0e3));
    assert_eq!(noise.seed, Some(7));
    assert_eq!(noise.scale, 2.0);

    // The block's own defaults leave the engine's: no floor, the inherited
    // seed and unit scale are not written.
    draft.noise = TranNoise {
        enabled: true,
        ..TranNoise::default()
    };
    draft.noise.seed = String::new();
    assert_eq!(
        directive(&draft),
        ".tran 0.000000001 0.000001 NOISEFMAX=10000000000"
    );
}
