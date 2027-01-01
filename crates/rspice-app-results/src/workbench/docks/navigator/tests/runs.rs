//! A run's row: renamed, noted, pinned, deleted and restored, as
//! Assembler's History tab renames, notes, locks and deletes a history item.

use super::super::results_runs::{
    delete_refusal, delete_run, export_kept_trials, rename_run, restore_deleted_runs,
    restore_refusal, set_run_pinned, take_exported_trials, write_run_note,
};
use super::browser::hierarchical_run;
use crate::workbench::documents::result_document::test_host::ResultsTestHost;

/// A run a test compares others against stays, and its row says which test
/// and where to choose another; once no test names it, it can go.
#[test]
fn a_tests_reference_run_stays_until_no_test_names_it() {
    let mut host = hierarchical_run();
    let run = &host.model.simulation.retained.runs[0];
    let (dataset, run_id) = (run.dataset_id, run.run_id);
    let plan = host.model.sim_setup.stable_analysis_plan().unwrap().id();
    let refer = |host: &mut ResultsTestHost, run| {
        host.model
            .workspace
            .content
            .ensure_active_plan_data(plan)
            .regression_baseline_run = run;
    };
    refer(&mut host, Some(run_id));
    for refused in [
        delete_run(&mut host.results_parts(), dataset).unwrap_err(),
        set_run_pinned(&mut host.results_parts(), dataset, false).unwrap_err(),
    ] {
        assert!(refused.contains("is the reference of"), "{refused}");
    }
    assert!(
        !host.model.simulation.retained.runs[0]
            .retention()
            .is_pinned(),
        "the reader did not pin it"
    );
    refer(&mut host, None);
    delete_run(&mut host.results_parts(), dataset).expect("nothing holds the run");
}

#[test]
fn a_runs_row_names_notes_pins_deletes_and_restores_it() {
    let mut host = hierarchical_run();
    let run = &host.model.simulation.retained.runs[0];
    let (dataset, stamp) = (run.dataset_id, run.start_stamp());

    rename_run(&mut host.results_parts(), dataset, "  Bias sweep ").unwrap();
    assert_eq!(
        rename_run(&mut host.results_parts(), dataset, "  "),
        Err("A run needs a name.".to_owned())
    );
    write_run_note(&mut host.results_parts(), dataset, "ripple fixed ").unwrap();
    let run = &host.model.simulation.retained.runs[0];
    assert_eq!(run.name(), "Bias sweep");
    assert_eq!(
        Some(run.label.clone()),
        stamp.map(|stamp| format!("Bias sweep ({stamp})")),
        "the label goes on carrying the start"
    );
    assert_eq!(run.note, "ripple fixed");

    set_run_pinned(&mut host.results_parts(), dataset, true).unwrap();
    assert!(
        host.model.simulation.retained.runs[0]
            .retention()
            .is_pinned()
    );
    let refusal = "The run is pinned; unpin it to delete it.".to_owned();
    assert_eq!(
        delete_refusal(&host.results_parts(), dataset),
        Some(refusal.clone())
    );
    assert_eq!(delete_run(&mut host.results_parts(), dataset), Err(refusal));
    assert_eq!(
        host.model.simulation.retained.runs.len(),
        1,
        "a pinned run stays"
    );

    set_run_pinned(&mut host.results_parts(), dataset, false).unwrap();
    assert_eq!(
        restore_refusal(&host.model.simulation),
        Some("no run has been deleted since the project opened")
    );
    delete_run(&mut host.results_parts(), dataset).unwrap();
    assert!(host.model.simulation.retained.runs.is_empty());
    assert_eq!(
        restore_deleted_runs(&mut host.results_parts()),
        Ok("Restored 1 run.".to_owned())
    );
    let run = &host.model.simulation.retained.runs[0];
    assert_eq!(
        (run.dataset_id, run.name(), run.note.as_str()),
        (dataset, "Bias sweep", "ripple fixed"),
        "the run comes back as the reader left it"
    );
}

#[test]
fn a_run_cannot_be_deleted_or_restored_while_a_run_owns_the_history() {
    let mut host = hierarchical_run();
    let dataset = host.model.simulation.retained.runs[0].dataset_id;
    host.model.simulation.execution.is_running = true;
    let running = "A run is in progress; the history can change when it ends.";
    assert_eq!(
        delete_refusal(&host.results_parts(), dataset).as_deref(),
        Some(running)
    );
    assert!(delete_run(&mut host.results_parts(), dataset).is_err());
    assert_eq!(host.model.simulation.retained.runs.len(), 1);
}

/// A Monte Carlo run that kept its trials writes them, every sample in the
/// file, to the file the reader chooses; a run that kept none is refused.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_run_that_kept_its_trials_exports_them_to_the_file_chosen() {
    use crate::io::file_exchange::{
        ScriptedChoice, script_next_choice, scripted_choices_remaining,
    };

    let mut host = hierarchical_run();
    let dataset = host.model.simulation.retained.runs[0].dataset_id;
    let ctx = egui::Context::default();
    assert_eq!(
        export_kept_trials(&ctx, &host.results_parts(), dataset),
        Err("Run 1 kept no trials for resume.".to_owned())
    );

    let campaign = rspice_results::run_facts::MonteCarloCampaign {
        seed: 12345,
        method: "Random".to_owned(),
        variation: "Both".to_owned(),
        parameters: vec!["RB - - Gaussian 10 % Process".to_owned()],
        design_size: None,
        deck_digest: "deck".to_owned(),
        settings_digest: "settings".to_owned(),
        files_digest: "files".to_owned(),
    };
    let run = &mut host.model.simulation.retained.runs[0];
    run.facts.get_or_insert_with(Default::default).monte_carlo = Some(campaign.clone());
    run.restore_provenance(crate::state::SimulationRunProvenance::LegacyUnattributed)
        .expect("the fixture's results name no task");
    run.restore_lifecycle(crate::state::SimulationRunLifecycle::Completed, 1.0)
        .expect("the fixture run ends");
    let directory = std::env::temp_dir().join(format!(
        "rspice-kept-trials-export-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir(&directory).expect("the scratch directory is made");
    let path = directory.join("trials.rspice-trials");
    script_next_choice(ScriptedChoice::Chose(path.clone()));
    export_kept_trials(&ctx, &host.results_parts(), dataset).expect("the save starts");
    take_exported_trials(&ctx, &mut host.results_parts());
    assert_eq!(
        scripted_choices_remaining(),
        0,
        "the picker took the answer"
    );
    assert_eq!(
        host.workbench
            .prompt
            .as_ref()
            .map(|prompt| prompt.text.as_str()),
        Some("Exported the kept trials to trials.rspice-trials.")
    );

    let text = std::fs::read_to_string(&path).expect("the file is written");
    let file = rspice_formats::kept_trials::decode(&text).expect("and reads as kept trials");
    assert_eq!(file.campaign, campaign);
    let read = crate::io::restore_project_run(file.run).expect("its run restores");
    let samples = read.analyses[0]
        .waveforms
        .iter()
        .map(|trace| trace.data.y.samples(..).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    assert_eq!(samples.len(), 6);
    assert!(samples.iter().all(|y| y == &[0.0, 1.0]), "{samples:?}");
    std::fs::remove_dir_all(&directory).ok();
}
