//! Run enabled tests: every ticked test of the tests list, one after
//! another, in the list's order.
//!
//! Each test goes through what Run does with one, off the UI thread and over
//! a copy of the project taken at the press: the design check, what stops the
//! run, its preparation and the engine's build of its decks. A test that
//! cannot start is skipped: the status bar says which and why, the Console
//! and the Problems page keep the reason, and the rest run, behind the run in
//! progress where one goes.
//!
//! What the tests need of the memory and the results drive is asked once,
//! for the largest of them, before the first starts.

use crate::diagnostics::{LogSeverity, LogSource};
use crate::product::SimulationPlanId;
use crate::simulation::controller::enabled_tests::{CheckedTests, TestChecks};
use crate::simulation::controller::{LocalCheckRun, TestsDispatchReceipt};
use crate::simulation::{RunHost, SimulationController};
use crate::workbench::app_state::run_preflight::HeldRun;

/// What Run checks of a test.
const CHECKS: TestChecks = TestChecks {
    local: LocalCheckRun {
        check_design: super::preflight::check_configured_design,
        collect: super::preflight::collect,
    },
    choose_analysis: |model| {
        super::preflight::first_run::choose_first_analysis(model)
            .map(|chosen| chosen.map(|(choice, _)| choice))
    },
    not_prepared: |model, error| {
        super::preflight::unprepared_issues(model, error, &|limit| limit.to_string())
    },
    not_built: super::preflight::engine_refusals::engine_refusal_issues,
};

/// Check and prepare the tests `tests`, and start those that can start once
/// all of them have been: [`poll`] goes on when they have.
pub fn start(
    state: &mut impl RunHost,
    controller: &mut SimulationController,
    tests: &[SimulationPlanId],
) {
    if tests.is_empty() {
        state.prompt_warning("No test is ticked: tick the tests to run in the tests list.");
        return;
    }
    // The open test chooses its analysis in the session, as Run chooses it;
    // the others choose theirs in the copy they run from.
    let open = state.model().active_plan_revision().map(|(plan, _)| plan);
    if open.is_some_and(|open| tests.contains(&open))
        && let Some(Ok((choice, changed))) =
            super::preflight::first_run::choose_first_analysis(state.model_mut())
    {
        if changed {
            super::preflight::invalidate(&mut state.runs_mut().preflight, controller);
            state
                .model_mut()
                .record(LogSeverity::Info, LogSource::Plan, choice.clone());
        }
        state.prompt(choice);
    }
    state.sync_active_schematic_to_workspace();
    controller.start_checking_tests(state, tests, Some(CHECKS));
    state.runs_mut().preflight.checking_tests = controller.checking_tests();
}

/// Go on with the tests asked for once each has been checked and prepared.
/// Called once per frame; does nothing while none was asked for.
pub fn poll(state: &mut impl RunHost, controller: &mut SimulationController) {
    if state.runs().preflight.checking_tests.is_none() {
        return;
    }
    let checking = controller.checking_tests();
    state.runs_mut().preflight.checking_tests = checking;
    if checking.is_none() {
        // The controller dropped them: the design was replaced under them.
        state.model_mut().report_warning(
            "Enabled tests did not start",
            "The design was replaced while they were checked. Nothing was run.",
        );
        return;
    }
    let Some(CheckedTests { looked_at, tests }) = controller.take_checked_tests() else {
        return;
    };
    state.runs_mut().preflight.checking_tests = None;
    for (model_files, design_check) in looked_at {
        state.model_mut().hold_model_files_looked_at(model_files);
        super::preflight::publish_design_check(state, design_check);
    }
    let open = state.model().active_plan_revision().map(|(plan, _)| plan);
    for test in tests.iter().filter(|test| Some(test.test) != open) {
        if let Some(choice) = &test.choice {
            let line = format!("{}: {choice}", test.name);
            state
                .model_mut()
                .record(LogSeverity::Info, LogSource::Plan, line);
        }
    }
    controller.hold_tests(tests);
    weigh_against_memory(state, controller);
}

/// Start the tests held once the reader has answered for the memory, or for
/// the disk space when they answered for the memory before.
pub(super) fn run_held_tests_anyway(
    state: &mut impl RunHost,
    controller: &mut SimulationController,
    for_memory: bool,
) {
    if for_memory {
        weigh_against_disk(state, controller);
    } else {
        begin(state, controller);
    }
}

/// Hold the tests for the reader's answer where the largest of them needs
/// more memory than is free, else go on to the disk.
fn weigh_against_memory(state: &mut impl RunHost, controller: &mut SimulationController) {
    let largest = controller
        .held_tests()
        .filter_map(|(name, needs)| Some((name, needs.memory?)))
        .max_by_key(|(_, warning)| warning.needed_bytes)
        .map(|(name, warning)| (name.to_owned(), warning));
    let Some((name, warning)) = largest else {
        weigh_against_disk(state, controller);
        return;
    };
    let line = format!("{name}: {}", warning.message());
    state
        .model_mut()
        .record(LogSeverity::Warning, LogSource::Run, line);
    let preflight = &mut state.runs_mut().preflight;
    preflight.held_for_memory = Some(warning);
    preflight.held_run = HeldRun::Tests;
    state.show_held_run();
}

/// Hold the tests for the reader's answer where the largest of them may
/// write more than the results drive has above the reserve, else start them.
fn weigh_against_disk(state: &mut impl RunHost, controller: &mut SimulationController) {
    let largest = controller
        .held_tests()
        .filter_map(|(name, needs)| Some((name, needs.bytes?)))
        .max_by_key(|(_, bytes)| *bytes)
        .map(|(name, bytes)| (name.to_owned(), bytes));
    let warning = largest.and_then(|(name, bytes)| {
        let warning = super::preflight::disk_warning(state.model(), bytes)?;
        Some((name, warning))
    });
    let Some((name, warning)) = warning else {
        begin(state, controller);
        return;
    };
    let line = format!("{name}: {}", warning.message());
    state
        .model_mut()
        .record(LogSeverity::Warning, LogSource::Run, line);
    let preflight = &mut state.runs_mut().preflight;
    preflight.held_for_disk = Some(warning);
    preflight.held_run = HeldRun::Tests;
    state.show_held_run();
}

/// Start the tests held, and say which were skipped and why.
fn begin(state: &mut impl RunHost, controller: &mut SimulationController) {
    let Some(receipt) = controller.start_held_tests(state) else {
        return;
    };
    if let Some(skipped) = skipped_sentence(&receipt) {
        state.prompt(skipped);
    }
    if receipt.started == 0 {
        state.show_problem_findings();
    }
}

/// What the status bar says of the tests `receipt` skipped: nothing when
/// none was.
fn skipped_sentence(receipt: &TestsDispatchReceipt) -> Option<String> {
    let reason = |reason: &str| reason.trim().trim_end_matches('.').to_owned();
    match receipt.skipped.as_slice() {
        [] => None,
        [(test, why)] if receipt.started == 0 => {
            Some(format!("{test} could not start: {}.", reason(why)))
        }
        [(test, why)] => Some(format!("{test} was skipped: {}.", reason(why))),
        // The tests of one design share what is wrong with it.
        [(_, why), rest @ ..]
            if receipt.started == 0 && rest.iter().all(|(_, other)| other == why) =>
        {
            Some(format!("No enabled test could start: {}.", reason(why)))
        }
        skipped => {
            let named = skipped
                .iter()
                .map(|(test, why)| format!("{test} ({})", reason(why)))
                .collect::<Vec<_>>()
                .join("; ");
            Some(if receipt.started == 0 {
                format!("No enabled test could start: {named}.")
            } else {
                format!("{} tests were skipped: {named}.", skipped.len())
            })
        }
    }
}
