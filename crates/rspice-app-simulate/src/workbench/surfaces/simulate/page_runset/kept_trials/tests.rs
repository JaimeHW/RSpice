//! Import… on the Kept trials row through the real store: a kept-trials
//! file reads into the project that asked for it, and into no design that
//! replaced it while the picker was open.

use rspice_results::provenance::AnalysisResultTrial;
use rspice_results::run_facts::{MonteCarloCampaign, RunFacts};
use rspice_simulation_contract::run_set::RunMode;

use super::{import_from_file, poll};
use crate::io::file_exchange::{ScriptedChoice, script_next_choice, scripted_choices_remaining};
use crate::product::{AnalysisInstanceId, ContentDigest, ObjectRevision};
use crate::simulation::kept_trials;
use crate::state::{
    AnalysisResult, AnalysisResultProvenance, AnalysisResultPvtPoint, AnalysisResultSourceDomain,
    AnalysisType, SimulationRunLifecycle, SimulationRunProvenance, SimulationState,
};
use crate::workbench::simulate::test_host::SimulateTestHost;

/// A kept-trials file of two trials of `campaign`, as another project
/// writes it.
fn kept_file(campaign: &MonteCarloCampaign) -> String {
    let mut history = SimulationState::default();
    let run = history.start_imported_run().expect("a run");
    run.facts = Some(RunFacts {
        monte_carlo: Some(campaign.clone()),
        ..RunFacts::default()
    });
    for number in 1..=2 {
        let point = AnalysisResultPvtPoint::new("TT", Some(1.8), 27.0, None, false)
            .expect("a finite point")
            .with_trial(Some(AnalysisResultTrial {
                number,
                seed: campaign.seed,
            }));
        let provenance = AnalysisResultProvenance::new_with_source_domain(
            AnalysisResultSourceDomain::LegacyUnclassified,
            AnalysisInstanceId::new(),
            ObjectRevision::INITIAL,
            ContentDigest::from_bytes([7; 32]),
            Vec::new(),
        )
        .expect("a trial's provenance")
        .with_pvt_point(Some(point));
        let mut analysis =
            AnalysisResult::new(1, AnalysisType::Ac, "AC").with_provenance(provenance);
        analysis.success = true;
        run.keep_analysis(analysis);
    }
    run.restore_provenance(SimulationRunProvenance::LegacyPreparedUnclassified)
        .expect("trials prepared elsewhere");
    run.restore_lifecycle(SimulationRunLifecycle::Imported, 0.0)
        .expect("an imported run");
    kept_trials::export(run).expect("the run kept its trials")
}

/// Import… reads the file chosen into the run history of the project that
/// asked for it; a file that arrives after the design changed is not read
/// into the design that replaced it.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn kept_trials_import_only_into_the_design_that_asked_for_them() {
    let mut harness = SimulateTestHost::harness();
    let setup = &mut harness.model.sim_setup.run_set;
    setup.mode = RunMode::MonteCarlo;
    setup.monte_carlo.retain_trials = true;
    let campaign = setup.monte_carlo.campaign(Default::default());
    let directory = std::env::temp_dir().join(format!(
        "rspice-kept-trials-import-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir(&directory).expect("the scratch directory is made");
    let path = directory.join("trials.rspice-trials");
    std::fs::write(&path, kept_file(&campaign)).expect("the file is written");
    let ctx = egui::Context::default();

    script_next_choice(ScriptedChoice::Chose(path.clone()));
    import_from_file(&ctx, &mut harness.cx());
    harness.model.design_execution_epoch += 1;
    poll(&ctx, &mut harness.cx());
    assert!(
        harness.model.simulation.retained.runs.is_empty(),
        "a pick that outlived its design imports nothing"
    );

    script_next_choice(ScriptedChoice::Chose(path));
    import_from_file(&ctx, &mut harness.cx());
    poll(&ctx, &mut harness.cx());
    assert_eq!(
        scripted_choices_remaining(),
        0,
        "the picker took both answers"
    );
    let runs = &harness.model.simulation.retained.runs;
    assert_eq!(runs.len(), 1);
    assert_eq!(
        runs[0]
            .facts
            .as_ref()
            .and_then(|facts| facts.monte_carlo.as_ref()),
        Some(&campaign)
    );
    assert_eq!(runs[0].analyses.len(), 2);
    assert_eq!(
        harness
            .wb
            .prompt
            .as_ref()
            .map(|prompt| prompt.text.as_str()),
        Some(
            "Imported 2 kept trials from trials.rspice-trials as Run 1; the next run of this \
             campaign adopts them rather than solving them again."
        )
    );
    std::fs::remove_dir_all(&directory).ok();
}
