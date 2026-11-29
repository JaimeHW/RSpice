//! The studio's return edges: run → Results, and run → the test that made it.
//!
//! Each case asserts the whole destination rather than the fact that
//! something happened. A hop that activates Results without carrying the run,
//! or opens a test without selecting the analysis that made the result, has
//! lost the object it was taken for — which is the defect these edges exist
//! to close.

use crate::workbench::RSpiceApp;
use crate::workbench::commands::tests::{RunOrigin, app_with_prepared_run, plan_binding};
use rspice_app_results::workbench::results::commands::ResultsCommand;
use rspice_app_state::state::SimulationPage;
use rspice_app_state::state::{AnalysisResult, AnalysisType};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::ui::widgets::NotificationAction;
use rspice_app_workbench::workbench::framework::command_registry::CommandAvailability;
use rspice_app_workbench::workbench::framework::host::Host;

#[test]
fn opening_a_run_in_results_needs_a_dataset_and_lands_on_the_selected_one() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    assert!(
        !app.command_key_enabled(ResultsCommand::OpenRunInResults.key()),
        "with no retained dataset there is nothing for the hop to open"
    );
    assert_eq!(
        app.command_availability(ResultsCommand::OpenRunInResults.key()),
        CommandAvailability::Disabled(
            "the selected run has no retained dataset to open in Results"
        ),
        "and the control has to say so rather than being silently inert"
    );

    let mut app = app_with_prepared_run(RunOrigin::ManualDeck);
    app.state.workbench.activate(Workspace::Simulate);
    assert!(app.command_key_enabled(ResultsCommand::OpenRunInResults.key()));
    app.execute_command_key(ResultsCommand::OpenRunInResults.key());
    assert_eq!(app.state.workbench.workspace, Workspace::Results);
    assert_eq!(
        app.state.model.simulation.active_run().map(|run| run.id),
        Some(1),
        "the selection the affordance made is the one the command lands on"
    );
}

/// The retained notice outlives the run it points at, so taking its offer
/// re-resolves the run rather than trusting the record.
#[test]
fn a_notice_offer_selects_its_run_and_refuses_when_the_run_is_gone() {
    let mut app = app_with_prepared_run(RunOrigin::ManualDeck);
    app.state.workbench.activate(Workspace::Simulate);
    Host::perform_notification_action(
        &mut app,
        NotificationAction::OpenRunInResults { run_sequence: 1 },
    );
    assert_eq!(app.state.workbench.workspace, Workspace::Results);
    assert_eq!(
        app.state.model.simulation.active_run().map(|run| run.id),
        Some(1)
    );

    app.state.workbench.activate(Workspace::Simulate);
    let before = app.state.model.log_buffer.revision();
    Host::perform_notification_action(
        &mut app,
        NotificationAction::OpenRunInResults { run_sequence: 47 },
    );
    assert_eq!(
        app.state.workbench.workspace,
        Workspace::Simulate,
        "a lost run must not move the reader somewhere it cannot honour"
    );
    assert!(
        app.state.prompt_text().is_some(),
        "and the refusal is stated rather than silently dropped"
    );
    assert_eq!(
        app.state.model.log_buffer.revision(),
        before,
        "on the status bar"
    );
}

/// The status bar's engine chip and the split toggle both mean "the newest
/// materialized dataset". They resolve it here rather than each guessing.
#[test]
fn the_newest_retained_run_is_what_an_unnamed_results_hop_opens() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    assert!(
        !app.open_newest_retained_run(),
        "with no materialized dataset the hop reports that it cannot land"
    );
    assert_ne!(app.state.workbench.workspace, Workspace::Results);

    let mut app = app_with_prepared_run(RunOrigin::ManualDeck);
    app.state.workbench.activate(Workspace::Simulate);
    app.state.model.simulation.view.active_run_idx = None;
    assert!(app.open_newest_retained_run());
    assert_eq!(app.state.workbench.workspace, Workspace::Results);
    assert_eq!(
        app.state.model.simulation.active_run().map(|run| run.id),
        Some(1)
    );
}

/// The test's name and the analysis selected, as the status bar says them.
fn open_test_and_analysis(app: &RSpiceApp) -> (String, String) {
    let setup = &app.state.model.sim_setup;
    let plan = setup.stable_analysis_plan().expect("a test is open");
    let analysis = app
        .state
        .simulate
        .active_analysis_instance
        .and_then(|id| plan.instance(id))
        .map(|entry| entry.display_name().to_owned())
        .unwrap_or_default();
    (setup.active_plan_name().as_str().to_owned(), analysis)
}

#[test]
fn open_producing_test_selects_the_analysis_that_made_the_result() {
    let mut app = app_with_prepared_run(RunOrigin::ActivePlan);
    let (_, analysis_id) = plan_binding(&app);
    app.state.workbench.activate(Workspace::Results);
    app.state.simulate.active_analysis_instance = None;

    assert!(app.command_key_enabled(ResultsCommand::OpenProducingPlan.key()));
    app.execute_command_key(ResultsCommand::OpenProducingPlan.key());
    assert_eq!(app.state.workbench.workspace, Workspace::Simulate);
    assert_eq!(
        app.state.simulate.simulation_page,
        SimulationPage::Analyses,
        "the test opens on the page that holds its analyses"
    );
    assert_eq!(
        app.state.simulate.active_analysis_instance,
        Some(analysis_id),
        "and the analysis that made the result is selected on arrival"
    );
    let (test, analysis) = open_test_and_analysis(&app);
    assert_eq!(
        app.state.prompt_text(),
        Some(format!("Opened {test}, with {analysis} selected.").as_str()),
        "the status bar names the test"
    );
}

/// A run made by a test that is not the open one opens that test: the reader
/// asked for the test that made the run, not for the one they had open.
#[test]
fn open_producing_test_opens_the_test_that_made_the_run_when_another_is_open() {
    let mut app = app_with_prepared_run(RunOrigin::ActivePlan);
    let (producer, analysis_id) = plan_binding(&app);
    let producer_name = app
        .state
        .model
        .sim_setup
        .active_plan_name()
        .as_str()
        .to_owned();
    let other = app
        .state
        .model
        .add_test("Another test")
        .expect("a second test opens");
    assert_ne!(other, producer);
    app.state.workbench.activate(Workspace::Results);

    assert!(app.command_key_enabled(ResultsCommand::OpenProducingPlan.key()));
    app.execute_command_key(ResultsCommand::OpenProducingPlan.key());

    assert_eq!(app.state.workbench.workspace, Workspace::Simulate);
    assert_eq!(
        app.state
            .model
            .sim_setup
            .stable_analysis_plan()
            .unwrap()
            .id(),
        producer,
        "the test that made the run is open"
    );
    assert_eq!(
        app.state.simulate.active_analysis_instance,
        Some(analysis_id)
    );
    assert!(
        app.state
            .prompt_text()
            .is_some_and(|text| text.starts_with(&format!("Opened {producer_name}, with "))),
        "{:?}",
        app.state.prompt_text()
    );
}

/// A hop whose analysis is gone must not leave the previous one lit.
///
/// The analysis was written only when the hop resolved one, so the
/// analysis-gone branch landed on the test with whatever had been highlighted
/// before still highlighted — while the note beside it said nothing had been
/// selected. Removing the analysis also moves the test on from the revision
/// the run was prepared at, which the note says as well: the test is the same
/// object, and it is not the version that made these numbers.
#[test]
fn a_hop_to_a_test_that_no_longer_holds_the_analysis_clears_the_highlight() {
    let mut app = app_with_prepared_run(RunOrigin::ActivePlan);
    let (_, analysis_id) = plan_binding(&app);
    app.state.simulate.active_analysis_instance = Some(analysis_id);
    app.state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("the fixture owns a stable plan")
        .remove(analysis_id, Vec::new())
        .expect("the producing instance is removed from the plan");
    app.state.workbench.activate(Workspace::Results);
    let before = app.state.model.log_buffer.revision();

    app.execute_command_key(ResultsCommand::OpenProducingPlan.key());

    assert_eq!(app.state.workbench.workspace, Workspace::Simulate);
    assert!(
        app.state.simulate.active_analysis_instance.is_none(),
        "the hop selected nothing, so nothing may stay selected"
    );
    assert_eq!(app.state.model.log_buffer.revision(), before);
    let (test, _) = open_test_and_analysis(&app);
    assert_eq!(
        app.state.prompt_text(),
        Some(
            format!(
                "Opened {test}. The analysis that made this result is no longer in it. The \
                 test has changed since this run."
            )
            .as_str()
        ),
        "a test that has moved on since the run says so"
    );
}

/// Three different facts, three different refusals: a deck's run, a run
/// that predates receipts, and a test since deleted are not one
/// "unavailable".
#[test]
fn each_reason_a_run_cannot_name_its_test_is_stated_exactly() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    assert_eq!(
        app.command_availability(ResultsCommand::OpenProducingPlan.key()),
        CommandAvailability::Disabled("no run is selected")
    );

    let mut legacy = RSpiceApp::test_instance();
    legacy.state.open_project_session();
    legacy
        .state
        .model
        .simulation
        .start_run()
        .add_analysis(AnalysisResult::new(1, AnalysisType::Transient, "legacy"));
    legacy.state.model.simulation.view.active_run_idx = Some(0);
    assert_eq!(
        legacy.command_availability(ResultsCommand::OpenProducingPlan.key()),
        CommandAvailability::Disabled("this run does not record the test that made it")
    );

    let manual = app_with_prepared_run(RunOrigin::ManualDeck);
    assert_eq!(
        manual.command_availability(ResultsCommand::OpenProducingPlan.key()),
        CommandAvailability::Disabled("this run was made by a deck, not a test")
    );

    let deleted = app_with_prepared_run(RunOrigin::DeletedTest);
    assert_eq!(
        deleted.command_availability(ResultsCommand::OpenProducingPlan.key()),
        CommandAvailability::Disabled("the test that made this run was deleted")
    );

    // A refused hop must not move anything: the status bar carries the reason.
    let mut refused = deleted;
    refused.state.workbench.activate(Workspace::Results);
    refused.execute_command_key(ResultsCommand::OpenProducingPlan.key());
    assert_eq!(refused.state.workbench.workspace, Workspace::Results);
    assert!(refused.state.prompt_text().is_some());
}

/// A retained notice keeps the offer its expired toast carried, so the
/// notification center can take the reader to the same place.
#[test]
fn a_retained_notice_keeps_the_offer_its_toast_carried() {
    use rspice_app_workbench::ui::widgets::{NotificationCategory, ToastKind, Toasts};

    let ctx = egui::Context::default();
    let mut toasts = Toasts::default();
    toasts.notify_with_action(
        &ctx,
        NotificationCategory::Job,
        ToastKind::Success,
        "Run 3 complete",
        "2 analyses saved with this run.",
        NotificationAction::OpenRunInResults { run_sequence: 3 },
    );
    toasts.info(&ctx, "unrelated");

    let activity = toasts.activity();
    assert_eq!(
        activity[1].action(),
        Some(NotificationAction::OpenRunInResults { run_sequence: 3 }),
        "the offer is retained beside the record it announced"
    );
    assert_eq!(
        activity[0].action(),
        None,
        "and a notice with nowhere to go carries no control"
    );
}

/// The task-deck hop states which of the two absences it hit.
///
/// The route to the source a run's engine was actually handed existed only on
/// rows: the Jobs manager's history and the Netlist run strip. A reader who
/// was not already looking at one of those could not reach it. As a command it
/// has to answer the same question those rows answer before offering
/// themselves — and answer it with the reason, because "no run is selected"
/// and "that run's source was released" are different problems with different
/// remedies.
#[test]
fn the_task_deck_hop_is_refused_by_the_reason_it_would_have_failed() {
    use rspice_app_state::state::{ExecutedDeck, ExecutedDeckPoint};

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    assert_eq!(
        app.command_availability(ResultsCommand::OpenTaskDeck.key()),
        CommandAvailability::Disabled("no run is selected"),
    );

    let mut app = app_with_prepared_run(RunOrigin::ActivePlan);
    assert_eq!(
        app.command_availability(ResultsCommand::OpenTaskDeck.key()),
        CommandAvailability::Disabled(rspice_app_state::state::absent_deck_reason()),
        "a run whose deck was released has something to open and cannot"
    );

    // Taking it anyway says so rather than doing nothing, because the palette
    // is not modal and the archive can be evicted under it.
    app.execute_command_key(ResultsCommand::OpenTaskDeck.key());
    assert!(
        app.state.prompt_text().is_some(),
        "a refused hop has to report the refusal"
    );
    assert_ne!(app.state.workbench.workspace, Workspace::Netlist);

    let sequence = app
        .state
        .model
        .simulation
        .active_run()
        .expect("the fixture selected a run")
        .id;
    app.state
        .model
        .simulation
        .retained
        .executed_decks
        .retain(ExecutedDeck {
            run_id: sequence,
            points: vec![ExecutedDeckPoint::new(
                "nominal",
                "task deck\nV1 1 0 1\nR1 1 0 1k\n.op\n.end\n".into(),
                Vec::new(),
            )],
        });

    assert_eq!(
        app.command_availability(ResultsCommand::OpenTaskDeck.key()),
        CommandAvailability::Available
    );
    app.execute_command_key(ResultsCommand::OpenTaskDeck.key());
    assert_eq!(app.state.workbench.workspace, Workspace::Netlist);
    assert_eq!(
        app.state
            .code
            .netlist
            .executed_deck_view
            .as_ref()
            .map(|view| view.run_id),
        Some(sequence),
        "the hop has to land on the selected run's source, not on the working deck"
    );
}

/// The producer-log hop refuses to choose which quantity the reader meant.
///
/// The two context menus that offer this reveal act on the row they were
/// opened on. The palette has no row, so it acts on the Data Browser's
/// check-marks — and the interesting case is the plural one: revealing "the"
/// producer log of five quantities is five destinations, and silently taking
/// the first would be the studio deciding what was asked for.
#[test]
fn the_producer_log_hop_refuses_rather_than_choosing_a_quantity() {
    use rspice_app_results::workbench::documents::result_document::AnalysisPresentationKey;
    use rspice_app_state::state::AnalysisResultPayload;
    use rspice_results::result_presentation::ResultArtifactPresentationKey;
    use rspice_results_ui::selection::ResultBrowserSelectionKey;

    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    assert_eq!(
        app.command_availability(ResultsCommand::RevealProducerLog.key()),
        CommandAvailability::Disabled("no run is selected"),
    );

    let mut app = app_with_prepared_run(RunOrigin::ActivePlan);
    assert_eq!(
        app.command_availability(ResultsCommand::RevealProducerLog.key()),
        CommandAvailability::Disabled("check-mark the Data browser quantity whose run log to open"),
    );

    // A typed artifact the retained analysis actually holds, so the resolved
    // path is the dataset's own rather than a string this test invented.
    let mut values = std::collections::BTreeMap::new();
    values.insert("settling_time".to_owned(), 1.0 / 3.0);
    app.state
        .model
        .simulation
        .active_run_mut()
        .expect("the fixture selected a run")
        .analyses[0]
        .result_payload = Some(AnalysisResultPayload::ScalarMeasurements { values });
    let run = app
        .state
        .model
        .simulation
        .active_run()
        .expect("the fixture selected a run");
    let analysis = AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0]);
    let artifact = ResultBrowserSelectionKey::Artifact(ResultArtifactPresentationKey::new(
        analysis,
        "payload/scalar-measurements",
    ));
    let second = ResultBrowserSelectionKey::Artifact(ResultArtifactPresentationKey::new(
        analysis,
        "payload/waveforms",
    ));

    app.state
        .results
        .results
        .session
        .checked_result_quantities
        .insert(artifact.clone());
    app.state
        .results
        .results
        .session
        .checked_result_quantities
        .insert(second);
    assert_eq!(
        app.command_availability(ResultsCommand::RevealProducerLog.key()),
        CommandAvailability::Disabled("check-mark exactly one Data browser quantity"),
        "two check-marks are two destinations, and the command must not pick one"
    );

    app.state
        .results
        .results
        .session
        .checked_result_quantities
        .clear();
    app.state
        .results
        .results
        .session
        .checked_result_quantities
        .insert(artifact.clone());
    assert_eq!(
        app.command_availability(ResultsCommand::RevealProducerLog.key()),
        CommandAvailability::Available
    );

    let producer = app
        .state
        .model
        .simulation
        .active_run()
        .expect("the fixture selected a run")
        .id;
    app.execute_command_key(ResultsCommand::RevealProducerLog.key());
    assert_eq!(
        app.state.workbench.console_page,
        rspice_app_workbench::workbench::state::workbench_session::ConsolePage::Console
    );
    assert_eq!(
        app.state.workbench.console_view.channel,
        rspice_app_workbench::workbench::state::console_views::ConsoleChannel::Run(producer),
        "the hop opens the log of the run that produced the quantity"
    );
}
