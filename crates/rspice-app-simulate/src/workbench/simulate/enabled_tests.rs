//! Running the enabled tests: every ticked test of the tests list, one after
//! another, in the list's order.
//!
//! Each test is prepared from a copy of the project taken at the press, so a
//! later test never reads an edit made while an earlier one runs. A test that
//! cannot start is skipped: the status bar says which and why, the Console
//! and the Problems page keep the reason, and the rest run.
//!
//! When a test's preparation reads a PDK's or a model library's Verilog-A
//! source still compiling on another thread, the run waits for that compile
//! instead of holding the frame: the status bar says so, the frame loop starts
//! it once the compile ends ([`poll_waiting`]), and Stop drops it.

use super::SimulateFeature;
use crate::diagnostics::{LogSeverity, LogSource};
use crate::product::SimulationPlanId;
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use rspice_app_runs::simulation::RunHost;
use rspice_app_runs::simulation::controller::TestsDispatchReceipt;
use rspice_app_runs::workbench::waiting;

/// The project's enabled tests, in the tests list's order.
#[must_use]
pub fn enabled_tests(model: &Model) -> Vec<SimulationPlanId> {
    let setup = &model.sim_setup;
    if setup.stable_analysis_plan().is_err() {
        return Vec::new();
    }
    setup
        .plan_order()
        .into_iter()
        .filter(|id| setup.plan_enabled(*id).unwrap_or(true))
        .collect()
}

/// How a start of the enabled tests went.
enum Started {
    /// They run; what the status bar says of the tests skipped, if any was.
    Running(Option<String>),
    /// A test's preparation reached a Verilog-A source another thread is
    /// compiling, so nothing started.
    WaitsForCompile,
}

/// Run the enabled tests, or say why they cannot start.
pub(super) fn run_enabled_tests(cx: &mut Cx<'_, SimulateFeature>) {
    let tests = enabled_tests(cx.model);
    match start(cx, &tests) {
        Ok(Started::Running(skipped)) => {
            if let Some(skipped) = skipped {
                cx.wb.prompt(skipped);
            }
        }
        Ok(Started::WaitsForCompile) => {
            cx.runs.waiting.enabled_tests = Some(tests);
            cx.wb
                .prompt("The enabled tests wait for the Verilog-A compile; they run when it ends.");
        }
        Err(error) => cx.wb.prompt(error),
    }
}

/// Start the enabled tests that wait, once no source their preparation reads
/// is compiling. Called once per frame; does nothing while the compile runs.
pub fn poll_waiting(cx: &mut Cx<'_, SimulateFeature>) {
    if cx.runs.waiting.enabled_tests.is_none() || waiting::compiling() {
        return;
    }
    let Some(tests) = cx.runs.waiting.enabled_tests.take() else {
        return;
    };
    match start(cx, &tests) {
        Ok(Started::Running(skipped)) => {
            if let Some(skipped) = skipped {
                cx.wb.prompt(skipped);
            }
        }
        Ok(Started::WaitsForCompile) => cx.runs.waiting.enabled_tests = Some(tests),
        Err(error) => {
            cx.model
                .record(LogSeverity::Error, LogSource::Run, error.clone());
            cx.wb.prompt(error);
        }
    }
}

/// Start `tests` one after another.
fn start(cx: &mut Cx<'_, SimulateFeature>, tests: &[SimulationPlanId]) -> Result<Started, String> {
    if tests.is_empty() {
        return Err("No test is ticked: tick the tests to run in the tests list.".to_owned());
    }
    if cx.model.simulation.execution.has_active_execution()
        || cx.model.simulation.execution.trigger_simulation
    {
        return Err("A run is going: stop it before running the enabled tests.".to_owned());
    }
    let (mut host, controller) = super::run_host::run_host(cx);
    host.sync_active_schematic_to_workspace();
    rspice_app_runs::workbench::preflight::check_design_and_record(&mut host);
    let Some(receipt) =
        waiting::unless_compiling(|| controller.prepare_and_start_tests(&mut host, tests))
    else {
        return Ok(Started::WaitsForCompile);
    };
    Ok(Started::Running(skipped_sentence(&receipt?)))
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
