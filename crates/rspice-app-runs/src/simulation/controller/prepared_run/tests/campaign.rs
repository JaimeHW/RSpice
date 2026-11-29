//! The enabled tests: tests frozen together and run one after another.
//!
//! Every test is frozen before any of them runs; a test that cannot start is
//! skipped, filed where its failures would have been filed, and the rest
//! run; and the shell is handed the outcomes no frame can watch: a test that
//! never became a run, and the end of the enabled tests themselves.

use super::super::fixtures::two_plan_campaign_state;
use super::*;

/// The open test, which `two_plan_campaign_state` made last, with every
/// analysis left out, so it cannot start.
fn leave_out_every_analysis(state: &mut RunTestHost) {
    let plan = state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("the open test");
    let ids = plan
        .instances()
        .iter()
        .map(|instance| instance.id())
        .collect::<Vec<_>>();
    for id in ids.into_iter().rev() {
        plan.set_enabled(id, false)
            .expect("the analysis is left out");
    }
}

/// A test that cannot start is skipped with why, and the tests after and
/// before it still run: the skip is the test's, not the whole run's.
#[test]
fn a_test_that_cannot_start_is_skipped_and_the_rest_run() {
    let (mut state, first_plan_id, second_plan_id) = two_plan_campaign_state();
    leave_out_every_analysis(&mut state);
    let mut controller = SimulationController::new();

    let receipt = controller
        .prepare_and_start_tests(&mut state, &[second_plan_id, first_plan_id])
        .expect("the tests freeze; the one that cannot start is skipped");

    assert_eq!(receipt.started, 1);
    assert_eq!(receipt.skipped.len(), 1, "{:?}", receipt.skipped);
    assert_eq!(receipt.skipped[0].0, "Second campaign plan");
    assert!(!receipt.skipped[0].1.is_empty(), "the skip says why");
    let run = state
        .model
        .simulation
        .active_run()
        .expect("the test after the skipped one runs");
    assert_eq!(
        run.prepared_receipt().unwrap().simulation_plan_id(),
        Some(first_plan_id)
    );
    let membership = run.campaign_membership().expect("one of the enabled tests");
    assert_eq!(
        (membership.member_index(), membership.member_count()),
        (2, 2),
        "it keeps its place among the tests"
    );
    let refused = state.model.diagnostics.published_member_refusals();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].1, "Second campaign plan");
    assert!(
        refused[0].2.starts_with("It was skipped: "),
        "{}",
        refused[0].2
    );
    let outcomes = state.runs.run_watch.take_campaign_outcomes();
    assert!(
        matches!(
            outcomes.as_slice(),
            [CampaignOutcome::MemberRefused { test, .. }] if test == "Second campaign plan"
        ),
        "{outcomes:?}"
    );
    assert!(
        state.model.log_buffer.entries().any(|entry| entry
            .message
            .starts_with("Second campaign plan was skipped: ")),
        "the Console keeps why"
    );

    controller.abort();
}

/// One ticked test runs as one of the enabled tests: no count is too few.
#[test]
fn one_ticked_test_runs() {
    let (mut state, first_plan_id, _) = two_plan_campaign_state();
    let mut controller = SimulationController::new();

    let receipt = controller
        .prepare_and_start_tests(&mut state, &[first_plan_id])
        .expect("one test runs");

    assert_eq!((receipt.started, receipt.skipped.len()), (1, 0));
    let membership = state
        .model
        .simulation
        .active_run()
        .and_then(|run| run.campaign_membership().cloned())
        .expect("the test runs");
    assert_eq!(
        (membership.member_index(), membership.member_count()),
        (1, 1)
    );

    controller.abort();
}

/// A test that cannot be started is filed as a finding about that test,
/// where its failures would have been filed had it run, and the tests run
/// again supersede it. It used to reach only the Console, so a run none of
/// whose tests started left the Problems page empty.
#[test]
fn a_test_that_cannot_start_is_filed_until_a_rerun_supersedes_it() {
    let (mut state, first_plan_id, second_plan_id) = two_plan_campaign_state();
    let next_run_id = state.model.simulation.retained.next_run_id;
    state.model.simulation.retained.next_run_id = u64::MAX;
    let mut controller = SimulationController::new();

    controller
        .prepare_and_start_tests(&mut state, &[first_plan_id, second_plan_id])
        .expect("the tests freeze; each is refused in turn");

    assert!(state.model.simulation.active_run().is_none());
    let refused = state.model.diagnostics.published_member_refusals();
    assert_eq!(refused.len(), 2, "{refused:?}");
    for (index, (scope, _, message)) in refused.iter().enumerate() {
        let member = index + 1;
        assert_eq!(*scope, format!("simulation-run/member-{member}"));
        assert!(
            message.starts_with("It could not start: ")
                && message.contains("run sequence is exhausted"),
            "{message}"
        );
    }
    assert_eq!(
        refused[1].1, "Second campaign plan",
        "the test is named by its name"
    );

    state.model.simulation.retained.next_run_id = next_run_id;
    controller
        .prepare_and_start_tests(&mut state, &[first_plan_id, second_plan_id])
        .expect("the tests run again");

    assert!(state.model.simulation.active_run().is_some());
    assert!(
        state
            .model
            .diagnostics
            .published_member_refusals()
            .is_empty(),
        "the tests run again are a new measurement"
    );

    controller.abort();
}

/// A test that never became a run is reported to the shell as skipped, and
/// the tests' end as one summary that counts each test once. The shell
/// cannot watch either reach an end, so the controller hands it both, each
/// with the Console line that says it.
#[test]
fn the_enabled_tests_report_their_skipped_tests_and_their_end_to_the_shell() {
    let (mut state, first_plan_id, second_plan_id) = two_plan_campaign_state();
    let first_plan = state
        .model
        .sim_setup
        .inactive_plans()
        .iter()
        .find(|plan| plan.id() == first_plan_id)
        .expect("the first test is stored")
        .name()
        .to_string();
    state.model.simulation.retained.next_run_id = u64::MAX;
    let mut controller = SimulationController::new();

    controller
        .prepare_and_start_tests(&mut state, &[first_plan_id, second_plan_id])
        .expect("the tests freeze; each is refused in turn");

    let outcomes = state.runs.run_watch.take_campaign_outcomes();
    assert_eq!(outcomes.len(), 3, "{outcomes:?}");
    let console_line = |log_id: u64| {
        state
            .model
            .log_buffer
            .entries()
            .find(|entry| entry.id == log_id)
            .map(|entry| entry.message.clone())
            .expect("the outcome's Console line")
    };
    for (outcome, expected_test) in outcomes
        .iter()
        .zip([first_plan.as_str(), "Second campaign plan"])
    {
        let CampaignOutcome::MemberRefused {
            test,
            reason,
            log_id,
        } = outcome
        else {
            panic!("a skipped test first: {outcome:?}");
        };
        assert_eq!(test, expected_test);
        assert!(reason.contains("run sequence is exhausted"), "{reason}");
        let line = console_line(*log_id);
        assert!(
            line.starts_with(&format!("{expected_test} could not start: ")),
            "{line}"
        );
    }
    let CampaignOutcome::Finished {
        completed,
        failed,
        skipped,
        log_id,
        ..
    } = &outcomes[2]
    else {
        panic!("the tests' end last: {:?}", outcomes[2]);
    };
    assert_eq!(
        (*completed, *failed, *skipped),
        (0, 0, 2),
        "a skipped test is neither completed nor failed"
    );
    assert_eq!(
        console_line(*log_id),
        "Enabled tests finished with errors: 0 completed, 0 failed, 2 skipped"
    );
}

/// Tests the reader stopped are not news to them. Their summary is in the
/// Console, and the shell is handed nothing to announce.
#[test]
fn stopped_enabled_tests_report_nothing_to_the_shell() {
    let (mut state, first_plan_id, second_plan_id) = two_plan_campaign_state();
    let mut controller = SimulationController::new();
    controller
        .prepare_and_start_tests(&mut state, &[first_plan_id, second_plan_id])
        .expect("the tests freeze and the first runs");

    // What a Stop does to the enabled tests: nothing after the test running,
    // and that test ends without succeeding.
    let campaign = controller
        .active_campaign
        .as_mut()
        .expect("the enabled tests run");
    campaign.pending.clear();
    campaign.cancelled = true;
    controller.complete_campaign_member(&mut state, false);

    assert!(
        state
            .model
            .log_buffer
            .entries()
            .any(|entry| entry.message == "Enabled tests stopped: 0 completed, 1 failed"),
        "the Console still sums them up"
    );
    assert!(state.runs.run_watch.take_campaign_outcomes().is_empty());

    controller.abort();
}
